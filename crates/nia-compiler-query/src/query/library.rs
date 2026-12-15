// SPDX-License-Identifier: GPL-3.0-or-later
//! Translate selected entry declarations while the type store is live.
use super::{
    CompilerDatabase, ItemSignaturesQuery, TypeNormalizationQuery,
    checks::{ConstArrayLengthsQuery, ConstModuleQuery, ConstValuesQuery, LayoutsQuery},
};
use nia_package_metadata::library::{
    CallbackAbi, Export, ExportEffects, Interface, LayoutField, LayoutNode, MAX_VALUE_PARTS,
    Scalar, Selection, Value, ValuePart,
};
mod template;
use nia_ids::GlobalDefId;
use nia_query::QueryResult;
use nia_symbol::{SymbolId, stable_hash};
use nia_ty::{ArrayLenTy, FunctionPointerAbi, PrimitiveTy, TyKind};

fn layout_node(
    ty: nia_ids::InternedTyId,
    normalized: &nia_type_normalize::TypeNormalization,
    store: &nia_ty::TypeStore,
    layouts: &nia_layout::Layouts,
    signatures: &nia_item_signatures::ItemSignatures,
    module: nia_ids::ModuleId,
    symbol_text: &dyn Fn(nia_symbol::SymbolId) -> Option<String>,
) -> Option<LayoutNode> {
    let normalized_ty = normalized.normalized.get(&ty).copied().unwrap_or(ty);
    let layout = layouts.types.get(&normalized_ty)?.clone();
    let mut fields = Vec::new();
    match store.get(normalized_ty)? {
        TyKind::Tuple(elements) => {
            for (index, element) in elements.iter().enumerate() {
                let child = layout_node(
                    *element,
                    normalized,
                    store,
                    layouts,
                    signatures,
                    module,
                    symbol_text,
                )?;
                let offset = elements
                    .iter()
                    .take(index)
                    .try_fold(0u64, |offset, prior| {
                        let layout = layout_node(
                            *prior,
                            normalized,
                            store,
                            layouts,
                            signatures,
                            module,
                            symbol_text,
                        )?;
                        let align = layout.align;
                        let aligned = offset.checked_add((align - offset % align) % align)?;
                        aligned.checked_add(layout.size)
                    })?;
                fields.push(LayoutField {
                    name: index.to_string(),
                    offset,
                    layout: child,
                });
            }
        }
        TyKind::Nominal {
            def_id,
            args,
            const_args,
        } if def_id.module_id == module && args.is_empty() && const_args.is_empty() => {
            let detailed =
                layouts.nominal_struct_layout_with_const_args(*def_id, args, const_args)?;
            let signature = signatures.structs.get(&def_id.def_id)?;
            for field in &detailed.fields {
                let declaration = signature
                    .fields
                    .iter()
                    .find(|candidate| candidate.def_id == field.def_id)?;
                let name = symbol_text(declaration.name)?;
                let child = layout_node(
                    declaration.ty,
                    normalized,
                    store,
                    layouts,
                    signatures,
                    module,
                    symbol_text,
                )?;
                fields.push(LayoutField {
                    name,
                    offset: field.offset,
                    layout: child,
                });
            }
        }
        _ => {}
    }
    Some(LayoutNode {
        size: layout.size,
        align: layout.align,
        fields,
        tag: None,
        payload_offset: None,
        variants: Vec::new(),
    })
}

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
        let layouts = self.db.get(LayoutsQuery(module))?;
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
                    Some(TyKind::Opaque) => ValuePart::Opaque,
                    Some(TyKind::Pointer { is_readonly, elem }) => {
                        pending.push(*elem);
                        ValuePart::Pointer {
                            is_mutable: !is_readonly,
                        }
                    }
                    Some(TyKind::VolatilePointer { is_readonly, elem }) => {
                        pending.push(*elem);
                        ValuePart::VolatilePointer {
                            is_mutable: !is_readonly,
                        }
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
                    Some(TyKind::ErrorUnion { error, value }) => {
                        pending.push(*value);
                        pending.push(*error);
                        ValuePart::ErrorUnion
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
                        abi: callback_abi,
                    }) if params.len() <= 64 => {
                        pending.push(*return_type);
                        pending.extend(params.iter().rev().copied());
                        ValuePart::Callback {
                            parameters: params.len() as u32,
                            abi: match callback_abi {
                                FunctionPointerAbi::Nia => CallbackAbi::Nia,
                                FunctionPointerAbi::C => CallbackAbi::C,
                            },
                        }
                    }
                    _ => return Ok(None),
                };
                parts.push(part);
            }
            let value = Value::try_from(parts).ok();
            Ok(value.map(|value| {
                layout_node(
                    ty,
                    &normalized.semantic,
                    &store,
                    &layouts.semantic,
                    &signatures.semantic,
                    module,
                    &|symbol| self.source_symbol_text(symbol).map(|text| text.to_string()),
                )
                .map_or(value.clone(), |layout| value.with_layout(layout))
            }))
        };
        let mut exports = Vec::new();
        let mut export_definitions = Vec::new();
        for name in &selection.exports {
            let symbol = SymbolId::from_stable_hash(stable_hash(name));
            let Some(id) = defs.module_scope.values.get(&symbol) else {
                return Ok(Err(format!("missing library function `{name}`")));
            };
            let Some((def, signature)) = defs
                .defs
                .get(id)
                .zip(signatures.semantic.functions.get(&id))
            else {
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
                effects: ExportEffects::default(),
            });
            export_definitions.push(GlobalDefId {
                module_id: module,
                def_id: id,
            });
        }
        if exports.iter().any(|export| {
            export
                .parameters
                .iter()
                .any(Value::may_carry_address_provenance)
        }) {
            let preparation = self.codegen_preparation()?;
            let mut functions = Vec::new();
            for module in &preparation.modules {
                functions.extend(module.body_ir.function_bodies.iter().map(|(def_id, body)| {
                    nia_escape_check::ClosureCheckFunction {
                        def_id: *def_id,
                        body,
                    }
                }));
            }
            let roots = export_definitions
                .iter()
                .zip(&exports)
                .filter(|(_, export)| {
                    export
                        .parameters
                        .iter()
                        .any(Value::may_carry_address_provenance)
                })
                .map(|(id, _)| {
                    functions
                        .iter()
                        .find(|function| function.def_id == *id)
                        .copied()
                        .ok_or_else(|| format!("library export {id:?} has no checked body"))
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(nia_ice::Ice::new)?;
            let effects = nia_escape_check::check_closure_safety_with_support(
                &roots,
                &functions,
                &preparation.type_store,
            )?;
            if let Some(diagnostic) = effects.diagnostics.first() {
                return Ok(Err(format!(
                    "library callback/lifetime effect analysis failed: {}",
                    diagnostic.diagnostic.summary
                )));
            }
            for (export, definition) in exports.iter_mut().zip(export_definitions) {
                if !export
                    .parameters
                    .iter()
                    .any(Value::may_carry_address_provenance)
                {
                    continue;
                }
                let summary = effects.summaries.get(&definition).ok_or_else(|| {
                    nia_ice::Ice::new(format!(
                        "library export {} has no escape effect summary",
                        export.name
                    ))
                })?;
                let parameters = &export.parameters;
                let export_parameter_effects = |indices: &std::collections::BTreeSet<usize>| {
                    indices
                        .iter()
                        .filter(|&&index| {
                            parameters
                                .get(index)
                                .is_some_and(Value::may_carry_address_provenance)
                        })
                        .map(|&index| index as u32)
                        .collect::<Vec<_>>()
                };
                export.effects.returned_value_parameters =
                    export_parameter_effects(&summary.returned_value_parameters);
                export.effects.returned_error_parameters =
                    export_parameter_effects(&summary.returned_error_parameters);
                export.effects.retained_parameters =
                    export_parameter_effects(&summary.escaping_parameters);
                export.effects.returned_value_captured_address_parameters =
                    export_parameter_effects(&summary.returned_value_captured_address_parameters);
                export.effects.returned_error_captured_address_parameters =
                    export_parameter_effects(&summary.returned_error_captured_address_parameters);
                export.effects.retained_captured_address_parameters =
                    export_parameter_effects(&summary.escaping_captured_address_parameters);
            }
        }
        let supply = match template::collect(self, module, &selection.templates)? {
            Ok(templates) => templates,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(Ok(Interface {
            publisher: selection.publisher.clone(),
            name: selection.name.clone(),
            series: selection.series.clone(),
            exports,
            templates: supply.templates,
            traits: supply.traits,
        }))
    }
}
