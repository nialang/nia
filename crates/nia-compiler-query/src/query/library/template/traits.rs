// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve trait declarations in their owning modules before encoding calls.
use super::{
    CompilerDatabase, GenericParamSignatureKind, GlobalDefId, InternedTyId, ItemSignaturesQuery,
    QueryResult, SymbolId, TyKind, TypeNormalizationQuery,
};
use nia_ids::{ReceiverKind, TraitId, Visibility};
use nia_item_signatures::TraitSignature;
use nia_package_metadata::library::template::{
    Implementation, MAX_DEFINITIONS, MemberType, Method, MethodBody, Receiver, Trait,
};

#[derive(Default)]
pub(super) struct Traits {
    ids: Vec<GlobalDefId>,
    methods: Vec<Vec<GlobalDefId>>,
    pub(super) declarations: Vec<Trait>,
    native_functions: std::collections::HashMap<GlobalDefId, super::NativeFunctionCall>,
}

impl Traits {
    pub(super) fn native_functions(
        &self,
    ) -> &std::collections::HashMap<GlobalDefId, super::NativeFunctionCall> {
        &self.native_functions
    }

    pub(super) fn with_native_functions(
        native_functions: std::collections::HashMap<GlobalDefId, super::NativeFunctionCall>,
    ) -> Self {
        Self {
            native_functions,
            ..Self::default()
        }
    }

    pub(super) fn slot(&self, id: GlobalDefId) -> Result<u32, &'static str> {
        self.ids
            .iter()
            .position(|&key| key == id)
            .map(|i| i as u32)
            .ok_or("missing explicit trait bound")
    }
    pub(super) fn method(
        &self,
        id: GlobalDefId,
        method: GlobalDefId,
    ) -> Result<(u32, u32), &'static str> {
        let slot = self.slot(id)?;
        let index = self.methods[slot as usize]
            .iter()
            .position(|&key| key == method)
            .ok_or("unknown trait method")?;
        Ok((slot, index as u32))
    }

    pub(super) fn associated_value(
        &self,
        id: GlobalDefId,
        name: SymbolId,
    ) -> Result<(u32, u32), &'static str> {
        let slot = self.slot(id)?;
        let index = self.declarations[slot as usize]
            .associated_values
            .iter()
            .position(|value| {
                SymbolId::from_stable_hash(nia_symbol::stable_hash(&value.name)) == name
            })
            .ok_or("unknown trait associated value")?;
        Ok((slot, index as u32))
    }
    pub(super) fn register(
        &mut self,
        functions: &mut super::Functions,
        db: &CompilerDatabase,
        id: GlobalDefId,
    ) -> QueryResult<Result<(), String>> {
        if self.ids.contains(&id) {
            return Ok(Ok(()));
        }
        if self.ids.len() >= MAX_DEFINITIONS {
            return Ok(Err("too many template traits".into()));
        }
        let owner = id.module_id;
        let defs = db.source_definitions(owner)?;
        let signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let (Some(def), Some(sig)) = (
            defs.defs.get(id.def_id),
            signatures.semantic.traits.get(&id.def_id),
        ) else {
            return Ok(Err("missing template trait definition".into()));
        };
        if def.visibility != Visibility::Public || def.parent.is_some() {
            return Ok(Err(
                "template traits must be public top-level declarations".into()
            ));
        }
        let Some(name) = db.source_symbol_text(def.name) else {
            return Ok(Err("missing trait name".into()));
        };
        let store = db.type_store();
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        let mut declaration = match declaration(db, id, name.to_string(), sig, kind) {
            Ok(value) => value,
            Err(reason) => {
                return Ok(Err(format!(
                    "unsupported template trait `{name}`: {reason}"
                )));
            }
        };
        // Register identity before visiting bodies and implementation bounds.
        let slot = self.ids.len();
        self.ids.push(id);
        self.methods.push(
            sig.methods
                .iter()
                .map(|m| GlobalDefId {
                    module_id: owner,
                    def_id: m.def_id,
                })
                .collect(),
        );
        self.declarations.push(declaration.clone());
        let native_functions = self.native_functions.clone();
        for supertrait in &sig.supertraits {
            let Some(TyKind::Nominal { def_id, .. }) = kind(supertrait.ty) else {
                return Ok(Err(format!("unsupported supertrait of {name}")));
            };
            if let Err(reason) = self.register(functions, db, *def_id)? {
                return Ok(Err(reason));
            }
        }
        for bound in sig.where_predicates.iter().flat_map(|p| &p.bounds) {
            if let Some(TyKind::Nominal { def_id, .. }) = kind(bound.trait_ty)
                && let Err(reason) = self.register(functions, db, *def_id)?
            {
                return Ok(Err(reason));
            }
        }
        for method in &sig.methods {
            for bound in method
                .signature
                .where_predicates
                .iter()
                .flat_map(|p| &p.bounds)
            {
                if let Some(TyKind::Nominal { def_id, .. }) = kind(bound.trait_ty)
                    && let Err(reason) = self.register(functions, db, *def_id)?
                {
                    return Ok(Err(reason));
                }
            }
        }
        let lengths = db.db.get(super::ConstArrayLengthsQuery(owner))?;
        let encoded_supertraits =
            (|| -> Result<Vec<nia_package_metadata::library::template::Bound>, String> {
                let mut encoded = Vec::new();
                let mut encoder = super::Encoder {
                    definitions: functions,
                    traits: self,
                    generics: &sig.generic_params,
                    params: Vec::new(),
                    lengths: &lengths,
                    kind,
                    native_functions: &native_functions,
                };
                for supertrait in &sig.supertraits {
                    let Some(TyKind::Nominal {
                        def_id,
                        args,
                        const_args,
                    }) = kind(supertrait.ty)
                    else {
                        return Err(format!("unsupported supertrait of {name}"));
                    };
                    let target = self.slot(*def_id)?;
                    let associated_names = self.declarations[target as usize].associated.clone();
                    let mut bindings = Vec::new();
                    for binding in &supertrait.associated_type_bindings {
                        let Some(member) = associated_names.iter().find(|member| {
                            SymbolId::from_stable_hash(nia_symbol::stable_hash(member))
                                == binding.name
                        }) else {
                            return Err("unknown supertrait associated type".into());
                        };
                        bindings.push(nia_package_metadata::library::template::Binding {
                            name: member.clone(),
                            ty: encoder
                                .encode(super::Input::Type(binding.ty))
                                .map_err(str::to_owned)?,
                        });
                    }
                    encoded.push(nia_package_metadata::library::template::Bound {
                        target: nia_package_metadata::library::template::TraitRef::Declared {
                            slot: target,
                        },
                        arguments: encoder.trait_arguments(
                            &self.declarations[target as usize].binders,
                            args,
                            const_args,
                        )?,
                        bindings,
                    });
                }
                Ok(encoded)
            })();
        declaration.supertraits = match encoded_supertraits {
            Ok(value) => value,
            Err(reason) => return Ok(Err(reason)),
        };
        let predicates = {
            let mut encoder = super::Encoder {
                definitions: functions,
                traits: self,
                generics: &sig.generic_params,
                params: Vec::new(),
                lengths: &lengths,
                kind,
                native_functions: &native_functions,
            };
            match encoder.predicates(&sig.where_predicates) {
                Ok(value) => value,
                Err(reason) => return Ok(Err(reason.into())),
            }
        };
        declaration.predicates = predicates;
        let checked = if sig.methods.iter().any(|m| m.has_default) {
            Some(db.db.get(super::BodyCheckQuery(owner))?)
        } else {
            None
        };
        for (index, method) in sig.methods.iter().enumerate() {
            let Some(method_name) = db.source_symbol_text(method.name) else {
                return Ok(Err("missing method name".into()));
            };
            let f = &method.signature;
            let generics = [sig.generic_params.as_slice(), f.generic_params.as_slice()].concat();
            let mut encoder = super::Encoder {
                definitions: functions,
                traits: self,
                generics: &generics,
                params: Vec::new(),
                lengths: &lengths,
                kind,
                native_functions: &native_functions,
            };
            let signature = match encode_method(&mut encoder, f, method_name.to_string()) {
                Ok(value) => value,
                Err(reason) => return Ok(Err(format!("unsupported method of `{name}`: {reason}"))),
            };
            if method.has_default {
                let key = GlobalDefId {
                    module_id: owner,
                    def_id: method.def_id,
                };
                let Some(body) = checked
                    .as_ref()
                    .and_then(|checked| checked.semantic.ir.function_bodies.get(&key))
                else {
                    return Ok(Err(format!("missing checked default method for `{name}`")));
                };
                match encoder.body(f, body) {
                    Ok(body) => declaration.defaults.push(MethodBody {
                        method: index as u32,
                        predicates: signature.predicates.clone(),
                        body,
                    }),
                    Err(reason) => {
                        return Ok(Err(format!(
                            "unsupported default method of `{name}`: {reason}"
                        )));
                    }
                }
            }
            declaration.methods.push(signature);
        }
        self.declarations[slot] = declaration;
        let candidates = db
            .db
            .get(super::super::super::ExtensionTraitImplsForTraitQuery(
                TraitId::Source(id),
            ))?;
        for candidate in &candidates.trait_impls {
            let module = candidate.module_id;
            let items = db.db.get(ItemSignaturesQuery(module))?;
            let Some(implementation) = items
                .semantic
                .trait_impls
                .iter()
                .find(|i| i.impl_id == candidate.impl_id)
            else {
                return Ok(Err(format!("missing implementation of `{name}`")));
            };
            let normalized = db.db.get(TypeNormalizationQuery(module))?;
            let kind = |ty| store.get(normalized.semantic.normalize(ty));
            for bound in candidate.where_predicates.iter().flat_map(|p| &p.bounds) {
                if let Some(TyKind::Nominal { def_id, .. }) = kind(bound.trait_ty)
                    && let Err(reason) = self.register(functions, db, *def_id)?
                {
                    return Ok(Err(reason));
                }
            }
            let checked = db.db.get(super::BodyCheckQuery(module))?;
            let const_module = db.db.get(super::ConstModuleQuery(module))?;
            let const_values = db.db.get(super::ConstValuesQuery(module))?;
            let lengths = db.db.get(super::ConstArrayLengthsQuery(module))?;
            let mut encoder = super::Encoder {
                definitions: functions,
                traits: self,
                generics: &candidate.generic_params,
                params: Vec::new(),
                lengths: &lengths,
                kind,
                native_functions: &native_functions,
            };
            match encode_impl(
                &mut encoder,
                sig,
                candidate,
                implementation,
                &self.declarations[slot],
                ImplementationFacts {
                    items: &items.semantic,
                    bodies: &checked.semantic.ir.function_bodies,
                    const_values: &const_values,
                    const_module: &const_module,
                },
            ) {
                Ok(record) => self.declarations[slot].implementations.push(record),
                Err(reason) => {
                    return Ok(Err(format!(
                        "unsupported implementation of `{name}`: {reason}"
                    )));
                }
            }
        }

        Ok(Ok(()))
    }
}

fn declaration<'a>(
    db: &CompilerDatabase,
    id: GlobalDefId,
    name: String,
    sig: &TraitSignature,
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
) -> Result<Trait, &'static str> {
    if sig.builtin.is_some() {
        return Err("expected a source trait");
    }
    let binders = super::binder_kinds(&kind, &sig.generic_params)?;
    let text = |s: SymbolId| {
        db.source_symbol_text(s)
            .map(|s| s.to_string())
            .ok_or("missing member name")
    };
    let associated = sig
        .associated_types
        .iter()
        .map(|a| text(a.name))
        .collect::<Result<Vec<_>, _>>()?;
    let ty = |t| {
        Ok(match kind(t) {
            Some(TyKind::SelfParam) => MemberType::SelfType,
            Some(TyKind::Primitive(p)) => MemberType::Primitive {
                ty: super::super::scalar(*p).ok_or("unsupported method primitive")?,
            },
            Some(TyKind::GenericParam(sym)) => MemberType::Parameter {
                index: sig
                    .generic_params
                    .iter()
                    .position(|p| {
                        p.name == *sym && matches!(p.kind, GenericParamSignatureKind::Type)
                    })
                    .ok_or("unknown trait parameter")? as u32,
            },
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
            }) if *trait_id == TraitId::Source(id)
                && matches!(kind(*self_ty), Some(TyKind::SelfParam)) =>
            {
                let arguments = super::trait_inputs(&kind, &binders, trait_args, trait_const_args)?;
                for (input, param) in arguments.iter().zip(&sig.generic_params) {
                    let name = match input {
                        super::Input::Type(ty) => match kind(*ty) {
                            Some(TyKind::GenericParam(name)) => *name,
                            _ => return Err("expected trait type parameter"),
                        },
                        super::Input::Const(nia_ty::ConstGenericValue::GenericParam(name)) => *name,
                        _ => return Err("expected trait constant parameter"),
                    };
                    if name != param.name {
                        return Err("expected identity trait projection");
                    }
                }
                MemberType::Associated {
                    index: sig
                        .associated_types
                        .iter()
                        .position(|a| a.name == *name)
                        .ok_or("unknown associated type")? as u32,
                }
            }
            _ => return Err("unsupported trait member type"),
        })
    };
    Ok(Trait {
        name,
        predicates: Vec::new(),
        associated,
        associated_values: sig
            .associated_values
            .iter()
            .map(|value| {
                Ok(nia_package_metadata::library::template::AssociatedValue {
                    name: text(value.name)?,
                    ty: ty(value.ty)?,
                })
            })
            .collect::<Result<_, &'static str>>()?,
        binders,
        methods: Vec::new(),
        supertraits: Vec::new(),
        defaults: Vec::new(),
        implementations: Vec::new(),
    })
}

fn encode_method<'a>(
    encoder: &mut super::Encoder<'_, impl Fn(InternedTyId) -> Option<&'a TyKind>>,
    f: &super::FunctionSignature,
    name: String,
) -> Result<Method, &'static str> {
    if f.is_const || f.is_extern || f.is_variadic || !f.attributes.is_empty() {
        return Err("expected runtime methods without attributes");
    }
    let receiver = match f.params.first().and_then(|p| p.receiver) {
        Some(ReceiverKind::Value) => Receiver::Value,
        Some(ReceiverKind::RefReadOnly) => Receiver::ReadOnly,
        Some(ReceiverKind::Ref) => return Err("mutable trait receivers require writable places"),
        None => Receiver::None,
    };
    Ok(Method {
        name,
        receiver,
        binders: super::binder_kinds(&encoder.kind, &f.generic_params)?,
        predicates: encoder.predicates(&f.where_predicates)?,
        parameters: f
            .params
            .iter()
            .filter(|p| p.receiver.is_none())
            .map(|p| encoder.encode(super::Input::Type(p.ty)))
            .collect::<Result<_, _>>()?,
        result: encoder.encode(super::Input::Type(f.return_type))?,
    })
}

struct ImplementationFacts<'a> {
    items: &'a nia_item_signatures::ItemSignatures,
    bodies: &'a std::collections::HashMap<GlobalDefId, std::sync::Arc<nia_body_ir::TypedBody>>,
    const_values: &'a nia_const_check::ConstValues,
    const_module: &'a nia_const_check::ConstModuleLowering,
}

fn encode_impl<'a>(
    encoder: &mut super::Encoder<'_, impl Fn(InternedTyId) -> Option<&'a TyKind>>,
    sig: &TraitSignature,
    candidate: &nia_item_signatures::ProgramTraitImplSignature,
    implementation: &nia_item_signatures::TraitImplSignature,
    declaration: &Trait,
    facts: ImplementationFacts<'_>,
) -> Result<Implementation, String> {
    let ImplementationFacts {
        items,
        bodies,
        const_values,
        const_module,
    } = facts;
    if candidate.builtin.is_some() {
        return Err("unsupported builtin implementation".into());
    }
    let subject = encoder.encode(super::Input::Type(candidate.target_ty))?;
    let arguments = encoder.trait_arguments(
        &declaration.binders,
        &candidate.trait_args,
        &candidate.trait_const_args,
    )?;
    let mut associated = Vec::new();
    for a in &sig.associated_types {
        let binding = candidate
            .associated_types
            .iter()
            .find(|item| item.name == a.name)
            .ok_or("missing associated type")?;
        associated.push(encoder.encode(super::Input::Type(binding.ty))?);
    }
    let mut associated_values = Vec::new();
    for (value, member) in sig
        .associated_values
        .iter()
        .zip(&declaration.associated_values)
    {
        let context = |reason: &str| format!("associated constant `{}`: {reason}", member.name);
        let implementation_value = candidate
            .associated_values
            .iter()
            .find(|item| item.name == value.name)
            .ok_or_else(|| context("missing associated constant implementation"))?;
        let global = GlobalDefId {
            module_id: candidate.module_id,
            def_id: implementation_value.def_id,
        };
        let key = nia_const_check::ConstKey::Global(global);
        if let Some(typed_value) = const_values.typed_values.get(&key) {
            associated_values.push(
                encoder
                    .associated_const_value(typed_value)
                    .map_err(context)?,
            );
            continue;
        }
        let initializer = const_module
            .module
            .deferred_global_initializers()
            .get(&global)
            .ok_or_else(|| context("missing evaluated or deferred associated constant"))?;
        let expected_ty = items
            .consts
            .get(&implementation_value.def_id)
            .and_then(|signature| signature.explicit_type)
            .ok_or_else(|| {
                context("generic associated constant template needs an explicit type")
            })?;
        associated_values.push(
            encoder
                .associated_const_initializer(initializer, expected_ty)
                .map_err(context)?,
        );
    }
    let predicates = encoder.predicates(&candidate.where_predicates)?;
    let mut methods = Vec::new();
    for (index, m) in sig.methods.iter().enumerate() {
        let Some(method) = implementation
            .methods
            .iter()
            .find(|item| item.name == m.name)
        else {
            if m.has_default {
                continue;
            }
            return Err("missing required method".into());
        };
        let key = GlobalDefId {
            module_id: candidate.module_id,
            def_id: method.def_id,
        };
        let f = items
            .functions
            .get(&key.def_id)
            .ok_or("missing method signature")?;
        if f.is_const || f.is_variadic || f.is_extern || !f.attributes.is_empty() {
            return Err("unsupported implementation method signature".into());
        }
        let body = bodies.get(&key).ok_or("missing checked method")?;
        let contract = declaration
            .methods
            .get(index)
            .ok_or("missing trait method declaration")?;
        if super::binder_kinds(&encoder.kind, &f.generic_params)? != contract.binders {
            return Err("implementation method binder mismatch".into());
        }
        // The contract uses trait slots. The checked body uses implementation
        // slots, followed by the method's own binders in declaration order.
        let generics = [
            candidate.generic_params.as_slice(),
            f.generic_params.as_slice(),
        ]
        .concat();
        let mut method_encoder = super::Encoder {
            definitions: encoder.definitions,
            traits: encoder.traits,
            generics: &generics,
            params: Vec::new(),
            lengths: encoder.lengths,
            kind: &encoder.kind,
            native_functions: encoder.native_functions,
        };
        methods.push(MethodBody {
            method: index as u32,
            predicates: contract.predicates.clone(),
            body: method_encoder.body(f, body)?,
        });
    }
    Ok(Implementation {
        binders: encoder.binders()?,
        predicates,
        subject,
        arguments,
        associated,
        associated_values,
        bodies: methods,
    })
}
