// SPDX-License-Identifier: GPL-3.0-or-later
//! Translate selected entry declarations while the type store is live.
use super::{CompilerDatabase, ItemSignaturesQuery, TypeNormalizationQuery};
use nia_package_metadata::library::{Export, Scalar, Value};
use nia_query::QueryResult;
use nia_symbol::{SymbolId, stable_hash};
use nia_ty::{PrimitiveTy, TyKind};

fn scalar(kind: Option<&TyKind>) -> Option<Scalar> {
    let TyKind::Primitive(primitive) = kind? else {
        return None;
    };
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
    pub fn library_exports(&self, names: &[String]) -> QueryResult<Result<Vec<Export>, String>> {
        let module = self.module_graph()?.entry();
        let defs = self.source_definitions(module)?;
        let signatures = self.db.get(ItemSignaturesQuery(module))?;
        let normalized = self.db.get(TypeNormalizationQuery(module))?;
        let store = self.type_store();
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        let value = |ty| match kind(ty) {
            Some(TyKind::Tuple(fields)) => fields
                .iter()
                .map(|&field| scalar(kind(field)))
                .collect::<Option<Vec<_>>>()
                .map(Value::Tuple),
            other => scalar(other).map(Value::Scalar),
        };
        Ok(names
            .iter()
            .map(|name| {
                let symbol = SymbolId::from_stable_hash(stable_hash(name));
                let (def, signature) = defs
                    .module_scope
                    .values
                    .get(&symbol)
                    .and_then(|id| {
                        defs.defs
                            .get(id)
                            .zip(signatures.semantic.functions.get(&id))
                    })
                    .ok_or_else(|| format!("missing library function `{name}`"))?;
                if def.visibility != nia_ids::Visibility::Public {
                    return Err(format!("library function `{name}` must be public"));
                }
                if !signature.generic_params.is_empty()
                    || !signature.has_body
                    || signature.is_extern
                    || signature.is_variadic
                    || signature.tracks_caller()
                {
                    return Err(format!(
                        "library function `{name}` requires a closed, untracked Nia definition"
                    ));
                }
                Ok(Export {
                    name: name.clone(),
                    parameters: signature
                        .params
                        .iter()
                        .enumerate()
                        .map(|(index, param)| {
                            value(param.ty).ok_or_else(|| {
                                format!(
                                    "unsupported library type in `{name}` parameter {}",
                                    index + 1
                                )
                            })
                        })
                        .collect::<Result<_, _>>()?,
                    result: value(signature.return_type)
                        .ok_or_else(|| format!("unsupported library type in `{name}` result"))?,
                })
            })
            .collect())
    }
}
