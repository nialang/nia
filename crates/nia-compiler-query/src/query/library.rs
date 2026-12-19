// SPDX-License-Identifier: GPL-3.0-or-later
//! Translate selected entry declarations while the type store is live.
use super::{
    CompilerDatabase, ItemSignaturesQuery, TypeNormalizationQuery,
    checks::{
        ConstArrayLengthsQuery, ConstEnumValuesQuery, ConstModuleQuery, ConstValuesQuery,
        LayoutsQuery,
    },
};
use nia_package_metadata::library::{
    CallbackAbi, EnumPayload, EnumTag, EnumVariant, Export, ExportEffects, Interface, LayoutField,
    LayoutNode, LayoutVariant, MAX_VALUE_PARTS, Scalar, Selection, Value, ValuePart,
};
mod template;
use nia_ids::GlobalDefId;
use nia_query::QueryResult;
use nia_symbol::{SymbolId, stable_hash};
use nia_ty::{ArrayLenTy, FunctionPointerAbi, PrimitiveTy, TyKind};
use std::collections::{HashMap, HashSet};

struct LayoutContext<'a> {
    normalized: &'a nia_type_normalize::TypeNormalization,
    store: &'a nia_ty::TypeStore,
    layouts: &'a nia_layout::Layouts,
    signatures: &'a nia_item_signatures::ItemSignatures,
    enum_values: &'a HashMap<nia_ids::DefId, nia_const_check::ConstValue>,
    module: nia_ids::ModuleId,
    symbol_text: &'a dyn Fn(nia_symbol::SymbolId) -> Option<String>,
}

fn contains_trait_object(
    root: nia_ids::InternedTyId,
    normalized: &nia_type_normalize::TypeNormalization,
    store: &nia_ty::TypeStore,
    signatures: &nia_item_signatures::ItemSignatures,
    module: nia_ids::ModuleId,
) -> bool {
    let mut pending = vec![root];
    let mut visited = HashSet::new();
    while let Some(ty) = pending.pop() {
        if !visited.insert(ty) || visited.len() > MAX_VALUE_PARTS {
            continue;
        }
        let ty = normalized.normalize(ty);
        match store.get(ty) {
            Some(TyKind::TraitObject { .. } | TyKind::TraitObjectPointee { .. }) => return true,
            Some(TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. })
            | Some(TyKind::Array { elem, .. } | TyKind::Optional { elem }) => pending.push(*elem),
            Some(TyKind::Tuple(fields)) => pending.extend(fields.iter().copied()),
            Some(TyKind::ErrorUnion { error, value }) => {
                pending.push(*error);
                pending.push(*value);
            }
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                ..
            }) => {
                pending.push(*return_type);
                pending.extend(params.iter().copied());
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) if def_id.module_id == module && args.is_empty() && const_args.is_empty() => {
                if let Some(record) = signatures.structs.get(&def_id.def_id) {
                    pending.extend(record.fields.iter().map(|field| field.ty));
                } else if let Some(enumeration) = signatures.enums.get(&def_id.def_id) {
                    for variant in &enumeration.variants {
                        match &variant.payload {
                            nia_item_signatures::EnumVariantPayloadSignature::Unit => {}
                            nia_item_signatures::EnumVariantPayloadSignature::Tuple(fields) => {
                                pending.extend(fields.iter().copied());
                            }
                            nia_item_signatures::EnumVariantPayloadSignature::Named(fields) => {
                                pending.extend(fields.iter().map(|field| field.ty));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn layout_node(ty: nia_ids::InternedTyId, context: &LayoutContext<'_>) -> Option<LayoutNode> {
    let LayoutContext {
        normalized,
        store,
        layouts,
        signatures,
        enum_values,
        module,
        symbol_text,
    } = context;
    let normalized_ty = normalized.normalized.get(&ty).copied().unwrap_or(ty);
    let layout = layouts.types.get(&normalized_ty)?.clone();
    let empty = |layout: nia_layout::TypeLayout| LayoutNode {
        size: layout.size,
        align: layout.align,
        fields: Vec::new(),
        tag: None,
        payload_offset: None,
        variants: Vec::new(),
    };
    let mut result = empty(layout);
    match store.get(normalized_ty)? {
        TyKind::Tuple(elements) => {
            for (index, element) in elements.iter().enumerate() {
                let child = layout_node(*element, context)?;
                let offset = elements
                    .iter()
                    .take(index)
                    .try_fold(0u64, |offset, prior| {
                        let prior = layout_node(*prior, context)?;
                        let aligned = offset
                            .checked_add((prior.align - offset % prior.align) % prior.align)?;
                        aligned.checked_add(prior.size)
                    })?;
                result.fields.push(LayoutField {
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
        } if def_id.module_id == *module && args.is_empty() && const_args.is_empty() => {
            if let Some(signature) = signatures.structs.get(&def_id.def_id) {
                let detailed =
                    layouts.nominal_struct_layout_with_const_args(*def_id, args, const_args)?;
                for field in &detailed.fields {
                    let declaration = signature
                        .fields
                        .iter()
                        .find(|candidate| candidate.def_id == field.def_id)?;
                    result.fields.push(LayoutField {
                        name: symbol_text(declaration.name)?,
                        offset: field.offset,
                        layout: layout_node(declaration.ty, context)?,
                    });
                }
            } else {
                let signature = signatures.enums.get(&def_id.def_id)?;
                let enum_layout = layouts.nominal_enum_layout(*def_id)?;
                if enum_layout.variants.len() != signature.variants.len() {
                    return None;
                }
                let tag = empty(enum_layout.tag.clone());
                let mut variants = Vec::with_capacity(signature.variants.len());
                for (declaration, placed) in signature.variants.iter().zip(&enum_layout.variants) {
                    if declaration.def_id != placed.def_id {
                        return None;
                    }
                    let Some(nia_const_check::ConstValue::Int(value)) =
                        enum_values.get(&declaration.def_id)
                    else {
                        return None;
                    };
                    let (types, names): (Vec<_>, Vec<_>) = match &declaration.payload {
                        nia_item_signatures::EnumVariantPayloadSignature::Unit => {
                            (Vec::new(), Vec::new())
                        }
                        nia_item_signatures::EnumVariantPayloadSignature::Tuple(types) => (
                            types.clone(),
                            (0..types.len()).map(|index| index.to_string()).collect(),
                        ),
                        nia_item_signatures::EnumVariantPayloadSignature::Named(fields) => (
                            fields.iter().map(|field| field.ty).collect(),
                            fields
                                .iter()
                                .map(|field| symbol_text(field.name))
                                .collect::<Option<Vec<_>>>()?,
                        ),
                    };
                    if types.len() != placed.fields.len() || names.len() != placed.fields.len() {
                        return None;
                    }
                    let fields = types
                        .into_iter()
                        .zip(names)
                        .zip(&placed.fields)
                        .map(|((ty, name), field)| {
                            Some(LayoutField {
                                name,
                                offset: field.offset,
                                layout: layout_node(ty, context)?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?;
                    variants.push(LayoutVariant {
                        name: symbol_text(declaration.name)?,
                        tag: enum_tag(*value)?,
                        payload: empty(placed.payload.clone()),
                        fields,
                    });
                }
                result.size = enum_layout.layout.size;
                result.align = enum_layout.layout.align;
                result.fields.clear();
                result.tag = Some(Box::new(tag));
                result.payload_offset = enum_layout.payload_offset;
                result.variants = variants;
            }
        }
        _ => {}
    }
    Some(result)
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

fn enum_tag(value: nia_ty::IntConst) -> Option<EnumTag> {
    let (negative, magnitude) = if value.is_signed() {
        let value = value.as_i128()?;
        if value < 0 {
            (true, value.unsigned_abs())
        } else {
            (false, value as u128)
        }
    } else {
        (false, value.bits())
    };
    Some(EnumTag {
        negative,
        high: (magnitude >> 64) as u64,
        low: magnitude as u64,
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
        let enum_values = self.db.get(ConstEnumValuesQuery(module))?;
        let store = self.type_store();
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        let symbol_text = |symbol| self.source_symbol_text(symbol).map(|text| text.to_string());
        let layout_context = LayoutContext {
            normalized: &normalized.semantic,
            store: &store,
            layouts: &layouts.semantic,
            signatures: &signatures.semantic,
            enum_values: &enum_values.values,
            module,
            symbol_text: &symbol_text,
        };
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
                        let Some(def) = defs.defs.get(id) else {
                            return Ok(None);
                        };
                        if def.visibility != nia_ids::Visibility::Public {
                            return Ok(None);
                        }
                        let Some(name) = self.source_symbol_text(def.name) else {
                            return Ok(None);
                        };
                        if let Some(record) = signatures.semantic.structs.get(&id) {
                            if record.is_tuple
                                || record.is_extern
                                || !record.generic_params.is_empty()
                                || !record.where_predicates.is_empty()
                                || record.fields.len() > 64
                            {
                                return Ok(None);
                            }
                            let Some(fields) = record
                                .fields
                                .iter()
                                .map(|field| {
                                    self.source_symbol_text(field.name).map(|s| s.to_string())
                                })
                                .collect::<Option<Vec<_>>>()
                            else {
                                return Ok(None);
                            };
                            pending.extend(record.fields.iter().rev().map(|field| field.ty));
                            ValuePart::Record {
                                name: name.to_string(),
                                fields,
                            }
                        } else if let Some(enum_signature) = signatures.semantic.enums.get(&id) {
                            if enum_signature.is_open
                                || !enum_signature.generic_params.is_empty()
                                || !enum_signature.where_predicates.is_empty()
                                || !(1..=256).contains(&enum_signature.variants.len())
                            {
                                return Ok(None);
                            }
                            let Some(TyKind::Primitive(backing_primitive)) =
                                kind(enum_signature.backing_type)
                            else {
                                return Ok(None);
                            };
                            if !backing_primitive.is_integer() {
                                return Ok(None);
                            }
                            let Some(backing) = scalar(*backing_primitive) else {
                                return Ok(None);
                            };
                            let mut variants = Vec::with_capacity(enum_signature.variants.len());
                            let mut payload_types = Vec::new();
                            for variant in &enum_signature.variants {
                                let Some(nia_const_check::ConstValue::Int(value)) =
                                    enum_values.values.get(&variant.def_id)
                                else {
                                    return Ok(None);
                                };
                                let Some(tag) = enum_tag(*value) else {
                                    return Ok(None);
                                };
                                let payload = match &variant.payload {
                                    nia_item_signatures::EnumVariantPayloadSignature::Unit => {
                                        EnumPayload::Unit
                                    }
                                    nia_item_signatures::EnumVariantPayloadSignature::Tuple(
                                        fields,
                                    ) if (1..=64).contains(&fields.len()) => {
                                        payload_types.extend(fields.iter().copied());
                                        EnumPayload::Tuple {
                                            fields: fields.len() as u32,
                                        }
                                    }
                                    nia_item_signatures::EnumVariantPayloadSignature::Named(
                                        fields,
                                    ) if (1..=64).contains(&fields.len()) => {
                                        let Some(names) = fields
                                            .iter()
                                            .map(|field| {
                                                self.source_symbol_text(field.name)
                                                    .map(|name| name.to_string())
                                            })
                                            .collect::<Option<Vec<_>>>()
                                        else {
                                            return Ok(None);
                                        };
                                        payload_types.extend(fields.iter().map(|field| field.ty));
                                        EnumPayload::Named { fields: names }
                                    }
                                    _ => return Ok(None),
                                };
                                let Some(variant_name) = self.source_symbol_text(variant.name)
                                else {
                                    return Ok(None);
                                };
                                variants.push(EnumVariant {
                                    name: variant_name.to_string(),
                                    tag,
                                    payload,
                                });
                            }
                            pending.extend(payload_types.into_iter().rev());
                            ValuePart::Enum {
                                name: name.to_string(),
                                backing,
                                variants,
                            }
                        } else {
                            return Ok(None);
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
            let Some(value) = Value::try_from(parts).ok() else {
                return Ok(None);
            };
            let Some(layout) = layout_node(ty, &layout_context) else {
                return Ok(None);
            };
            let Ok(value) = value.with_layout(layout) else {
                return Ok(None);
            };
            Ok(Some(value))
        };
        let definition = |name: &str| {
            let symbol = SymbolId::from_stable_hash(stable_hash(name));
            let missing = || format!("missing library function `{name}`");
            let id = defs.module_scope.values.get(&symbol).ok_or_else(missing)?;
            let (def, signature) = defs
                .defs
                .get(id)
                .zip(signatures.semantic.functions.get(&id))
                .ok_or_else(missing)?;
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
            Ok((id, signature))
        };
        if let Err(error) = selection.validate_lifecycle() {
            return Ok(Err(error));
        }
        if let Some(hooks) = &selection.lifecycle {
            for (name, result) in [(&hooks.init, "bool"), (&hooks.shutdown, "()")] {
                let (_, signature) = match definition(name) {
                    Ok(definition) => definition,
                    Err(error) => return Ok(Err(format!("library lifecycle: {error}"))),
                };
                let valid = if name == &hooks.init {
                    matches!(
                        kind(signature.return_type),
                        Some(TyKind::Primitive(PrimitiveTy::Bool))
                    )
                } else {
                    matches!(kind(signature.return_type),Some(TyKind::Tuple(fields)) if fields.is_empty())
                };
                if !signature.params.is_empty() || !valid {
                    return Ok(Err(format!(
                        "library lifecycle requires `pub fun {name}() {result}`"
                    )));
                }
            }
        }
        let mut exports = Vec::new();
        let mut export_definitions = Vec::new();
        for name in &selection.exports {
            let (id, signature) = match definition(name) {
                Ok(definition) => definition,
                Err(error) => return Ok(Err(error)),
            };
            let mut parameters = Vec::new();
            for (index, param) in signature.params.iter().enumerate() {
                if contains_trait_object(
                    param.ty,
                    &normalized.semantic,
                    &store,
                    &signatures.semantic,
                    module,
                ) {
                    return Ok(Err(format!(
                        "library export `{name}` parameter {} contains a trait object, which has no stable native table contract",
                        index + 1
                    )));
                }
                let Some(parameter) = value(param.ty)? else {
                    return Ok(Err(format!(
                        "unsupported library type in `{name}` parameter {}",
                        index + 1
                    )));
                };
                parameters.push(parameter);
            }
            if contains_trait_object(
                signature.return_type,
                &normalized.semantic,
                &store,
                &signatures.semantic,
                module,
            ) {
                return Ok(Err(format!(
                    "library export `{name}` result contains a trait object, which has no stable native table contract"
                )));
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
