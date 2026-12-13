// SPDX-License-Identifier: GPL-3.0-or-later
//! Translate selected entry declarations while the type store is live.
use super::{
    CompilerDatabase, ItemSignaturesQuery, TypeNormalizationQuery, checks::ConstArrayLengthsQuery,
};
use nia_package_metadata::library::{
    Export, Interface, MAX_VALUE_PARTS, Scalar, Selection, Value, ValuePart,
};
mod template;
use nia_query::QueryResult;
use nia_symbol::{SymbolId, stable_hash};
use nia_ty::{ArrayLenTy, FunctionPointerAbi, PrimitiveTy, TyKind};

fn scalar(primitive: PrimitiveTy) -> Option<Scalar> {
    Some(match primitive {
        PrimitiveTy::Bool => Scalar::Bool,
        PrimitiveTy::Char => Scalar::Char,
        PrimitiveTy::I8 => Scalar::I8,
        PrimitiveTy::I16 => Scalar::I16,
        PrimitiveTy::I32 => Scalar::I32,
        PrimitiveTy::I64 => Scalar::I64,
        PrimitiveTy::I128 => Scalar::I128,
        PrimitiveTy::Isize => Scalar::Isize,
        PrimitiveTy::U8 => Scalar::U8,
        PrimitiveTy::U16 => Scalar::U16,
        PrimitiveTy::U32 => Scalar::U32,
        PrimitiveTy::U64 => Scalar::U64,
        PrimitiveTy::U128 => Scalar::U128,
        PrimitiveTy::Usize => Scalar::Usize,
        PrimitiveTy::F32 => Scalar::F32,
        PrimitiveTy::F64 => Scalar::F64,
        PrimitiveTy::Never => return None,
    })
}

impl CompilerDatabase {
    /// Keep user-facing boundary errors distinct from failed queries.
    pub fn library_interface(
        &self,
        selection: &Selection,
    ) -> QueryResult<Result<Interface, String>> {
        let module = self.module_graph()?.entry();
        let defs = self.source_definitions(module)?;
        let signatures = self.db.get(ItemSignaturesQuery(module))?;
        let normalized = self.db.get(TypeNormalizationQuery(module))?;
        let store = self.type_store();
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        let value = |ty| -> QueryResult<Option<Value>> {
            let mut pending = vec![ty];
            let mut parts = Vec::new();
            while let Some(ty) = pending.pop() {
                if parts.len() >= MAX_VALUE_PARTS {
                    return Ok(None);
                }
                let part = match kind(ty) {
                    Some(TyKind::Primitive(ty)) => {
                        let Some(ty) = scalar(*ty) else {
                            return Ok(None);
                        };
                        ValuePart::Scalar { ty }
                    }
                    Some(TyKind::Vector { elem, lanes }) => {
                        let Some(elem) = scalar(*elem) else {
                            return Ok(None);
                        };
                        ValuePart::Vector {
                            elem,
                            lanes: *lanes,
                        }
                    }
                    Some(TyKind::Tuple(fields)) if fields.len() <= 64 => {
                        pending.extend(fields.iter().rev().copied());
                        ValuePart::Tuple {
                            fields: fields.len() as u32,
                        }
                    }
                    Some(TyKind::Nominal {
                        def_id,
                        args,
                        const_args,
                    }) if def_id.module_id == module
                        && args.is_empty()
                        && const_args.is_empty() =>
                    {
                        let id = def_id.def_id;
                        let Some((def, record)) =
                            defs.defs.get(id).zip(signatures.semantic.structs.get(&id))
                        else {
                            return Ok(None);
                        };
                        if def.visibility != nia_ids::Visibility::Public
                            || record.is_tuple
                            || record.is_extern
                            || !record.generic_params.is_empty()
                            || !record.where_predicates.is_empty()
                            || record.fields.len() > 64
                        {
                            return Ok(None);
                        }
                        let Some(name) = self.source_symbol_text(def.name) else {
                            return Ok(None);
                        };
                        let Some(fields) = record
                            .fields
                            .iter()
                            .map(|field| self.source_symbol_text(field.name).map(|s| s.to_string()))
                            .collect::<Option<Vec<_>>>()
                        else {
                            return Ok(None);
                        };
                        pending.extend(record.fields.iter().rev().map(|field| field.ty));
                        ValuePart::Record {
                            name: name.to_string(),
                            fields,
                        }
                    }
                    Some(TyKind::Optional { elem }) => {
                        pending.push(*elem);
                        ValuePart::Optional
                    }
                    Some(TyKind::Array { elem, len }) => {
                        let length = match len {
                            ArrayLenTy::ConstValue(n) => *n,
                            ArrayLenTy::ConstExpr(id) => {
                                let lengths = self.db.get(ConstArrayLengthsQuery(id.module_id))?;
                                let Some(n) = lengths.values.get(id) else {
                                    return Ok(None);
                                };
                                *n
                            }
                            _ => return Ok(None),
                        };
                        pending.push(*elem);
                        ValuePart::Array { length }
                    }
                    Some(TyKind::FunctionPointer {
                        params,
                        return_type,
                        is_variadic: false,
                        abi: FunctionPointerAbi::Nia,
                    }) if params.len() <= 64 => {
                        pending.push(*return_type);
                        pending.extend(params.iter().rev().copied());
                        ValuePart::Callback {
                            parameters: params.len() as u32,
                        }
                    }
                    _ => return Ok(None),
                };
                parts.push(part);
            }
            Ok(Value::try_from(parts).ok())
        };
        let mut exports = Vec::new();
        for name in &selection.exports {
            let symbol = SymbolId::from_stable_hash(stable_hash(name));
            let Some((def, signature)) = defs.module_scope.values.get(&symbol).and_then(|id| {
                defs.defs
                    .get(id)
                    .zip(signatures.semantic.functions.get(&id))
            }) else {
                return Ok(Err(format!("missing library function `{name}`")));
            };
            if def.visibility != nia_ids::Visibility::Public {
                return Ok(Err(format!("library function `{name}` must be public")));
            }
            if !signature.generic_params.is_empty()
                || !signature.has_body
                || signature.is_extern
                || signature.is_variadic
                || signature.tracks_caller()
            {
                return Ok(Err(format!(
                    "library function `{name}` requires a closed, untracked Nia definition"
                )));
            }
            let mut parameters = Vec::new();
            for (index, param) in signature.params.iter().enumerate() {
                let Some(parameter) = value(param.ty)? else {
                    return Ok(Err(format!(
                        "unsupported library type in `{name}` parameter {}",
                        index + 1
                    )));
                };
                parameters.push(parameter);
            }
            let Some(result) = value(signature.return_type)? else {
                return Ok(Err(format!("unsupported library type in `{name}` result")));
            };
            exports.push(Export {
                name: name.clone(),
                parameters,
                result,
            });
        }
        let mut templates = Vec::new();
        if !selection.templates.is_empty() {
            let mut roots = selection.templates.iter().collect::<Vec<_>>();
            roots.sort_unstable();
            let mut queue = template::Definitions::default();
            for name in roots {
                let symbol = SymbolId::from_stable_hash(stable_hash(name));
                let Some(id) = defs.module_scope.values.get(&symbol) else {
                    return Ok(Err(format!("missing template `{name}`")));
                };
                if !defs
                    .defs
                    .get(id)
                    .is_some_and(|def| def.visibility == nia_ids::Visibility::Public)
                {
                    return Ok(Err(format!("template `{name}` must be public")));
                }
                if let Err(reason) = queue.export(
                    nia_ids::GlobalDefId {
                        module_id: module,
                        def_id: id,
                    },
                    name,
                ) {
                    return Ok(Err(reason));
                }
            }
            let checked = self.db.get(super::BodyCheckQuery(module))?;
            let lengths = self.db.get(ConstArrayLengthsQuery(module))?;
            while let Some((key, name)) = queue.next(templates.len()) {
                if key.module_id != module
                    || !defs.defs.get(key.def_id).is_some_and(|d| {
                        d.kind == nia_defs::DefKind::Function && d.parent.is_none()
                    })
                {
                    return Ok(Err(
                        "template calls require a top-level definition in the publishing module"
                            .into(),
                    ));
                }
                let Some(sig) = signatures.semantic.functions.get(&key.def_id) else {
                    return Ok(Err("missing template function signature".into()));
                };
                let Some(body) = checked.semantic.ir.function_bodies.get(&key) else {
                    return Ok(Err("missing checked template function body".into()));
                };
                match template::extract(name.as_deref(), sig, body, kind, &lengths, &mut queue) {
                    Ok(t) => templates.push(t),
                    Err(reason) => {
                        return Ok(Err(format!(
                            "unsupported template `{}`: {reason}",
                            name.as_deref().unwrap_or("private helper")
                        )));
                    }
                }
            }
        }
        Ok(Ok(Interface {
            publisher: selection.publisher.clone(),
            name: selection.name.clone(),
            series: selection.series.clone(),
            exports,
            templates,
        }))
    }
}
