// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve trait declarations in their owning modules before encoding calls.
use super::{
    CompilerDatabase, GenericParamSignatureKind, GlobalDefId, InternedTyId, ItemSignaturesQuery,
    QueryResult, SymbolId, TyKind, TypeNormalizationQuery,
};
use nia_ids::{ReceiverKind, TraitId, Visibility};
use nia_item_signatures::TraitSignature;
use nia_package_metadata::library::template::{
    Implementation, MAX_DEFINITIONS, Method, MethodType, Receiver, Trait,
};

#[derive(Default)]
pub(super) struct Traits {
    ids: Vec<GlobalDefId>,
    methods: Vec<Vec<GlobalDefId>>,
    pub(super) declarations: Vec<Trait>,
}

impl Traits {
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
            match encode_impl(functions, sig, candidate, implementation, kind) {
                Ok(record) => declaration.implementations.push(record),
                Err(reason) => {
                    return Ok(Err(format!(
                        "unsupported implementation of `{name}`: {reason}"
                    )));
                }
            }
        }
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
        self.declarations.push(declaration);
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
    if !sig.supertraits.is_empty()
        || !sig.where_predicates.is_empty()
        || !sig.associated_values.is_empty()
        || sig.builtin.is_some()
        || sig
            .generic_params
            .iter()
            .any(|p| !matches!(p.kind, GenericParamSignatureKind::Type))
    {
        return Err(
            "expected type parameters without supertraits, predicates or associated constants",
        );
    }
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
            Some(TyKind::SelfParam) => MethodType::SelfType,
            Some(TyKind::Primitive(p)) => MethodType::Primitive {
                ty: super::super::scalar(*p).ok_or("unsupported method primitive")?,
            },
            Some(TyKind::GenericParam(sym)) => MethodType::Parameter {
                index: sig
                    .generics
                    .iter()
                    .position(|s| s == sym)
                    .ok_or("unknown trait parameter")? as u32,
            },
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
            }) if *trait_id == TraitId::Source(id)
                && matches!(kind(*self_ty), Some(TyKind::SelfParam))
                && trait_const_args.is_empty()
                && trait_args.len() == sig.generics.len()
                && trait_args
                    .iter()
                    .zip(&sig.generics)
                    .all(|(&arg, s)| matches!(kind(arg),Some(TyKind::GenericParam(g)) if g==s)) =>
            {
                MethodType::Associated {
                    index: sig
                        .associated_types
                        .iter()
                        .position(|a| a.name == *name)
                        .ok_or("unknown associated type")? as u32,
                }
            }
            _ => return Err("unsupported method type"),
        })
    };
    let mut methods = Vec::new();
    for method in &sig.methods {
        let f = &method.signature;
        if method.has_default
            || f.is_const
            || f.is_extern
            || f.is_variadic
            || !f.attributes.is_empty()
            || !f.generic_params.is_empty()
            || !f.where_predicates.is_empty()
        {
            return Err(
                "expected required runtime methods without generic parameters or attributes",
            );
        }
        let receiver = match f.params.first().and_then(|p| p.receiver) {
            Some(ReceiverKind::Value) => Receiver::Value,
            Some(ReceiverKind::RefReadOnly) => Receiver::ReadOnly,
            Some(ReceiverKind::Ref) => {
                return Err("mutable trait receivers require writable places");
            }
            None => Receiver::None,
        };
        methods.push(Method {
            name: text(method.name)?,
            receiver,
            parameters: f
                .params
                .iter()
                .filter(|p| p.receiver.is_none())
                .map(|p| ty(p.ty))
                .collect::<Result<_, _>>()?,
            result: ty(f.return_type)?,
        });
    }
    Ok(Trait {
        name,
        arity: sig.generics.len() as u32,
        associated,
        methods,
        implementations: Vec::new(),
    })
}
fn encode_impl<'a>(
    functions: &mut super::Functions,
    sig: &TraitSignature,
    candidate: &nia_item_signatures::ProgramTraitImplSignature,
    implementation: &nia_item_signatures::TraitImplSignature,
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
) -> Result<Implementation, &'static str> {
    if !candidate.generic_params.is_empty()
        || !candidate.where_predicates.is_empty()
        || !candidate.trait_const_args.is_empty()
        || candidate.builtin.is_some()
    {
        return Err("expected a closed runtime implementation");
    }
    let scalar = |ty| match kind(ty) {
        Some(TyKind::Primitive(p)) => super::super::scalar(*p).ok_or("unsupported primitive"),
        _ => Err("expected a scalar implementation"),
    };
    let subject = scalar(candidate.target_ty)?;
    let arguments = candidate
        .trait_args
        .iter()
        .map(|&ty| scalar(ty))
        .collect::<Result<Vec<_>, _>>()?;
    let mut associated = Vec::new();
    for a in &sig.associated_types {
        let binding = candidate
            .associated_types
            .iter()
            .find(|item| item.name == a.name)
            .ok_or("missing associated type")?;
        associated.push(scalar(binding.ty)?);
    }
    let mut bodies = Vec::new();
    for m in &sig.methods {
        let method = implementation
            .methods
            .iter()
            .find(|item| item.name == m.name)
            .ok_or("missing method body")?;
        let key = GlobalDefId {
            module_id: candidate.module_id,
            def_id: method.def_id,
        };
        functions.method_targets.insert(key, candidate.target_ty);
        bodies.push(functions.reference(key)?);
    }
    Ok(Implementation {
        subject,
        arguments,
        associated,
        bodies,
    })
}
