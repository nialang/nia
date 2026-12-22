// SPDX-License-Identifier: GPL-3.0-or-later
//! Queue declarations by global identity. Field types are encoded in the
//! owner's scope after all references in the current definition are known.
use super::{
    CompilerDatabase, ConstArrayLengthsQuery, Dependencies, EncodeError, Encoder, GlobalDefId,
    Input, ItemSignaturesQuery, Pattern, TypeNormalizationQuery, binder_kinds, traits::Traits,
};
use nia_package_metadata::library::template::{
    Binder, MAX_DEFINITIONS, Nominal, NominalKind, StructField, Variant,
};

#[derive(Default)]
pub(super) struct Nominals(Vec<Header>);

pub(super) struct Header {
    id: GlobalDefId,
    name: String,
    pub(super) binders: Vec<Binder>,
    members: Vec<GlobalDefId>,
}

impl Header {
    pub(super) fn member(&self, id: GlobalDefId) -> Result<u32, &'static str> {
        self.members
            .iter()
            .position(|&key| key == id)
            .map(|index| index as u32)
            .ok_or("unknown nominal member")
    }
}

enum Declaration<'a> {
    Struct(&'a nia_item_signatures::StructSignature),
    Enum(&'a nia_item_signatures::EnumSignature),
}
impl<'a> Declaration<'a> {
    fn lookup(
        items: &'a nia_item_signatures::ItemSignatures,
        id: GlobalDefId,
    ) -> Result<Self, EncodeError> {
        if let Some(sig) = items.structs.get(&id.def_id) {
            if sig.is_tuple || sig.is_extern {
                return Err("expected a named non-extern struct".into());
            }
            return Ok(Self::Struct(sig));
        }
        if let Some(sig) = items.enums.get(&id.def_id) {
            if sig.is_open {
                return Err("open enums are unsupported in templates".into());
            }
            return Ok(Self::Enum(sig));
        }
        Err("expected a named struct or closed enum".into())
    }
    fn generics(&self) -> &[nia_item_signatures::GenericParamSignature] {
        match self {
            Self::Struct(sig) => &sig.generic_params,
            Self::Enum(sig) => &sig.generic_params,
        }
    }
}

impl Nominals {
    pub(super) fn reference(
        &mut self,
        db: &CompilerDatabase,
        id: GlobalDefId,
    ) -> Result<(u32, &Header), EncodeError> {
        if let Some(slot) = self.0.iter().position(|header| header.id == id) {
            return Ok((slot as u32, &self.0[slot]));
        }
        let slot = self.0.len();
        if slot >= MAX_DEFINITIONS {
            return Err("too many template types".into());
        }
        let owner = id.module_id;
        let defs = db.source_definitions(owner)?;
        let signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let def = defs
            .defs
            .get(id.def_id)
            .ok_or("missing nominal definition")?;
        let decl = Declaration::lookup(&signatures.semantic, id)?;
        if def.visibility != nia_ids::Visibility::Public || def.parent.is_some() {
            return Err("template types must be public top-level declarations".into());
        }
        let name = db
            .source_symbol_text(def.name)
            .ok_or("missing nominal type name")?
            .to_string();
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let store = db.type_store();
        let binders = binder_kinds(
            |ty| store.get(normalized.semantic.normalize(ty)),
            decl.generics(),
        )?;
        let global = |def_id| GlobalDefId {
            module_id: owner,
            def_id,
        };
        let members = match decl {
            Declaration::Struct(sig) => sig.fields.iter().map(|f| global(f.def_id)).collect(),
            Declaration::Enum(sig) => sig.variants.iter().map(|v| global(v.def_id)).collect(),
        };
        self.0.push(Header {
            id,
            name,
            binders,
            members,
        });
        Ok((slot as u32, &self.0[slot]))
    }
}

impl Dependencies<'_> {
    pub(super) fn next_nominal(
        &mut self,
        traits: &mut Traits,
        index: usize,
    ) -> Result<Option<Nominal>, EncodeError> {
        let db = self.db;
        let store = db.type_store();
        let Some(header) = self.nominals.0.get(index) else {
            return Ok(None);
        };
        let id = header.id;
        let name = header.name.clone();
        let binders = header.binders.clone();
        let owner = id.module_id;
        let signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let decl = Declaration::lookup(&signatures.semantic, id)?;
        let clauses = match &decl {
            Declaration::Struct(sig) => &sig.where_predicates,
            Declaration::Enum(sig) => &sig.where_predicates,
        };
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let lengths = db.db.get(ConstArrayLengthsQuery(owner))?;
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        traits.register_bounds(self, kind, clauses)?;
        let mut encoder = Encoder {
            definitions: self,
            traits,
            generics: decl.generics(),
            locals: Default::default(),
            lengths: &lengths,
            kind,
        };
        let predicates = encoder.predicates(clauses)?;
        let kind = match decl {
            Declaration::Struct(sig) => {
                let mut fields = Vec::new();
                for field in &sig.fields {
                    let field_name = db
                        .source_symbol_text(field.name)
                        .ok_or("missing struct field name")?
                        .to_string();
                    let ty = encoder.encode(Input::Type(field.ty)).map_err(|e| {
                        e.context(format!("unsupported template field {name}.{field_name}"))
                    })?;
                    fields.push(StructField {
                        name: field_name,
                        ty,
                    });
                }
                NominalKind::Struct { fields }
            }
            Declaration::Enum(sig) => {
                let Some(nia_ty::TyKind::Primitive(p)) = kind(sig.backing_type) else {
                    return Err("expected primitive enum backing".into());
                };
                let backing = super::super::scalar(*p).ok_or("unsupported enum backing")?;
                let values = db.db.get(super::super::ConstEnumValuesQuery(owner))?;
                let mut variants = Vec::new();
                for v in &sig.variants {
                    let (declaration, types) = super::super::enum_variant(db, v, &values.values)
                        .ok_or("unsupported template variant or discriminant")?;
                    let types = types
                        .into_iter()
                        .map(|ty| encoder.encode(Input::Type(ty)))
                        .collect::<Result<_, _>>()?;
                    variants.push(Variant { declaration, types });
                }
                NominalKind::Enum { backing, variants }
            }
        };
        Ok(Some(Nominal {
            name,
            binders,
            predicates,
            kind,
        }))
    }
}

impl<'ty, F: Fn(nia_ids::InternedTyId) -> Option<&'ty nia_ty::TyKind>> Encoder<'_, '_, F> {
    pub(super) fn enum_match<'a>(
        &mut self,
        value: &'a nia_body_ir::TypedMatch,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<nia_package_metadata::library::template::Op, EncodeError> {
        use nia_body_ir::{TypedMatchArmBody, TypedNominalPatternConstructor, TypedPatternKind};
        use nia_package_metadata::library::{MAX_VALUE_PARTS, template::Op};
        let Some(nia_ty::TyKind::Nominal { def_id, .. }) = (self.kind)(value.target.ty) else {
            return Err("expected an enum match target".into());
        };
        let (slot, header) = self
            .definitions
            .nominals
            .reference(self.definitions.db, *def_id)?;
        if value.arms.len() > MAX_VALUE_PARTS {
            return Err("too many template match arms".into());
        }
        stack.push(Input::Expr(&value.target));
        stack.push(Input::Emit(Op::Match { slot }));
        for arm in &value.arms {
            let [pattern] = arm.patterns.as_slice() else {
                return Err("expected one pattern per template match arm".into());
            };
            let (variant, fields) = match &pattern.kind {
                TypedPatternKind::Wildcard => (None, &[][..]),
                TypedPatternKind::Nominal {
                    constructor: TypedNominalPatternConstructor::EnumVariant { variant, .. },
                    fields,
                } => (Some(header.member(*variant)?), fields.as_slice()),
                _ => return Err("expected a variant or wildcard pattern".into()),
            };
            let mut bindings = Vec::new();
            let mut locals = Vec::new();
            for field in fields {
                match &field.kind {
                    TypedPatternKind::Bind { local_id, .. } => {
                        bindings.push(true);
                        locals.push(*local_id);
                    }
                    TypedPatternKind::Wildcard => bindings.push(false),
                    _ => {
                        return Err(
                            "expected a binding or wildcard in template variant payload".into()
                        );
                    }
                }
            }
            // The encoder visits right to left. Install bindings before the
            // arm body and pop them when its prefix is emitted.
            let pattern = match variant {
                Some(index) => Pattern::Variant { index, bindings },
                None => Pattern::Wildcard {},
            };
            stack.push(Input::Prefix {
                op: Op::Arm { pattern },
                base: self.locals.ids.len(),
            });
            match &arm.body {
                TypedMatchArmBody::Expr(expr) => stack.push(Input::Expr(expr)),
                TypedMatchArmBody::Block(block) => {
                    stack.push(Input::Body(block, super::flow::BodyKind::Block))
                }
                TypedMatchArmBody::Stmt(stmt) => {
                    stack.push(Input::Emit(Op::Block));
                    super::flow::exit(&stmt.kind, stack)?;
                    stack.push(Input::Emit(Op::EndBlock));
                }
            }
            stack.push(Input::Enter(locals));
        }
        Ok(Op::EndMatch)
    }
}
