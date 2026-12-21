// SPDX-License-Identifier: GPL-3.0-or-later
//! Queue declarations by global identity. Field types are encoded in the
//! owner's scope after all references in the current definition are known.
use super::{
    CompilerDatabase, ConstArrayLengthsQuery, Dependencies, EncodeError, Encoder, GlobalDefId,
    Input, ItemSignaturesQuery, TypeNormalizationQuery, binder_kinds, traits::Traits,
};
use nia_package_metadata::library::template::{Binder, MAX_DEFINITIONS, Struct, StructField};

#[derive(Default)]
pub(super) struct Structs(Vec<Header>);

pub(super) struct Header {
    id: GlobalDefId,
    name: String,
    pub(super) binders: Vec<Binder>,
    pub(super) fields: Vec<GlobalDefId>,
}

impl Structs {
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
            return Err("too many template structs".into());
        }
        let owner = id.module_id;
        let defs = db.source_definitions(owner)?;
        let signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let def = defs
            .defs
            .get(id.def_id)
            .ok_or("missing struct definition")?;
        let sig = signatures
            .semantic
            .structs
            .get(&id.def_id)
            .ok_or("expected a named template struct")?;
        if def.visibility != nia_ids::Visibility::Public || def.parent.is_some() {
            return Err("template structs must be public top-level declarations".into());
        }
        if sig.is_tuple || sig.is_extern {
            return Err("expected a named non-extern struct".into());
        }
        let name = db
            .source_symbol_text(def.name)
            .ok_or("missing template struct name")?
            .to_string();
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let store = db.type_store();
        let binders = binder_kinds(
            |ty| store.get(normalized.semantic.normalize(ty)),
            &sig.generic_params,
        )?;
        let fields = sig
            .fields
            .iter()
            .map(|f| GlobalDefId {
                module_id: owner,
                def_id: f.def_id,
            })
            .collect();
        self.0.push(Header {
            id,
            name,
            binders,
            fields,
        });
        Ok((slot as u32, &self.0[slot]))
    }
}

impl Dependencies<'_> {
    pub(super) fn next_struct(
        &mut self,
        traits: &mut Traits,
        index: usize,
    ) -> Result<Option<Struct>, EncodeError> {
        let db = self.db;
        let store = db.type_store();
        let Some(header) = self.structs.0.get(index) else {
            return Ok(None);
        };
        let id = header.id;
        let name = header.name.clone();
        let binders = header.binders.clone();
        let owner = id.module_id;
        let signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let sig = signatures
            .semantic
            .structs
            .get(&id.def_id)
            .ok_or("missing struct signature")?;
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let lengths = db.db.get(ConstArrayLengthsQuery(owner))?;
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        traits.register_bounds(self, kind, &sig.where_predicates)?;
        let mut encoder = Encoder {
            definitions: self,
            traits,
            generics: &sig.generic_params,
            params: Vec::new(),
            lengths: &lengths,
            kind,
        };
        let predicates = encoder.predicates(&sig.where_predicates)?;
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
        Ok(Some(Struct {
            name,
            binders,
            predicates,
            fields,
        }))
    }
}
