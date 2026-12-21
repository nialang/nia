// SPDX-License-Identifier: GPL-3.0-or-later
//! Nominal identity belongs to a declaration slot, never to a field list.
use super::super::{EnumPayload, EnumVariant, Scalar};
use super::{
    Argument, Binder, Constraints, Op, Scope, Shape, Substitution, Term, identifier, pop,
    reserved_binding_name,
};
use nia_target::TargetConfig;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nominal {
    pub name: String,
    pub binders: Vec<Binder>,
    pub predicates: Vec<super::Predicate>,
    pub kind: NominalKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NominalKind {
    Struct {
        fields: Vec<StructField>,
    },
    Enum {
        backing: Scalar,
        variants: Vec<Variant>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub declaration: EnumVariant,
    pub types: Vec<Vec<Op>>,
}

impl Nominal {
    pub(super) fn types(&self) -> impl Iterator<Item = &[Op]> {
        let (fields, variants): (&[StructField], &[Variant]) = match &self.kind {
            NominalKind::Struct { fields } => (fields, &[]),
            NominalKind::Enum { variants, .. } => (&[], variants),
        };
        fields.iter().map(|f| f.ty.as_slice()).chain(
            variants
                .iter()
                .flat_map(|v| v.types.iter().map(Vec::as_slice)),
        )
    }
    fn fields(&self) -> Result<&[StructField], String> {
        match &self.kind {
            NominalKind::Struct { fields } => Ok(fields),
            _ => Err("expected a template struct".into()),
        }
    }
    pub(super) fn variants(&self) -> Result<&[Variant], String> {
        match &self.kind {
            NominalKind::Enum { variants, .. } => Ok(variants),
            _ => Err("expected a template enum".into()),
        }
    }
}

impl Variant {
    pub(super) fn render(&self, fields: &[String]) -> Result<String, String> {
        let decl = &self.declaration;
        let names = decl.payload.field_names()?;
        if fields.len() != names.len() {
            return Err("invalid enum payload arity".into());
        }
        Ok(match &decl.payload {
            EnumPayload::Unit => decl.name.clone(),
            EnumPayload::Tuple { .. } => format!("{}({})", decl.name, fields.join(", ")),
            EnumPayload::Named { .. } => {
                let fields = names
                    .iter()
                    .zip(fields)
                    .map(|(n, t)| format!("{n}: {t}"))
                    .collect::<Vec<_>>();
                format!("{} {{ {} }}", decl.name, fields.join(", "))
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructField {
    pub name: String,
    pub ty: Vec<Op>,
}

#[derive(Clone, Copy)]
pub(super) struct Context<'a> {
    pub(super) target: TargetConfig,
    pub(super) nominals: &'a [Nominal],
}

impl<'a> Context<'a> {
    #[cfg(test)]
    pub(super) fn host() -> Self {
        Self {
            target: TargetConfig::host().unwrap(),
            nominals: &[],
        }
    }

    pub(super) fn declaration(self, slot: u32) -> Result<&'a Nominal, String> {
        self.nominals
            .get(slot as usize)
            .ok_or_else(|| "unknown template type".into())
    }

    pub(super) fn nominal_type(
        self,
        slot: u32,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let decl = self.declaration(slot)?;
        let mut arguments = Vec::new();
        for binder in decl.binders.iter().rev() {
            arguments.push(Argument::checked(*binder, pop(stack, depth)?)?);
        }
        arguments.reverse();
        Ok(Term::Type(Shape::Nominal {
            slot,
            name: decl.name.clone(),
            arguments,
        }))
    }

    pub(super) fn declarations(self, traits: &[super::Trait]) -> Result<String, String> {
        let mut code = String::new();
        let mut names = BTreeSet::new();
        for decl in self.nominals {
            if !identifier(&decl.name)
                || reserved_binding_name(&decl.name)
                || !names.insert(&decl.name)
                || decl.binders.len() > 64
                || decl.predicates.len() > 64
            {
                return Err(format!("invalid template type {}", decl.name));
            }
            let scope = Scope::new(&decl.binders, self);
            let constraints = Constraints::decode(&scope, &decl.predicates, traits)?;
            let decode = |ops: &[Op]| -> Result<String, String> {
                Ok(scope
                    .decode(ops, &[], &constraints, &[])?
                    .into_type()?
                    .spelling())
            };
            let name = format!("{}{}", decl.name, scope.generics());
            let clause = constraints.clause();
            let mut members = BTreeSet::new();
            match &decl.kind {
                NominalKind::Struct { fields } => {
                    if fields.len() > 64 {
                        return Err("too many struct fields".into());
                    }
                    let fields = fields
                        .iter()
                        .map(|field| {
                            if !identifier(&field.name) || !members.insert(&field.name) {
                                return Err(format!("invalid or duplicate field in {}", decl.name));
                            }
                            Ok(format!("{}: {}", field.name, decode(&field.ty)?))
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    writeln!(
                        code,
                        "pub struct {name}{clause} {{ {} }}",
                        fields.join(", ")
                    )
                    .unwrap();
                }
                NominalKind::Enum { backing, variants } => {
                    if !(1..=256).contains(&variants.len()) {
                        return Err("invalid template variant count".into());
                    }
                    let mut tags = BTreeSet::new();
                    writeln!(code, "pub enum {name}: {}{clause} {{", backing.spelling()).unwrap();
                    for variant in variants {
                        let v = &variant.declaration;
                        v.tag.validate_for(*backing, self.target)?;
                        if !identifier(&v.name)
                            || !members.insert(&v.name)
                            || !tags.insert(v.tag)
                            || variant.types.len() > 64
                        {
                            return Err("invalid or duplicate template variant".into());
                        }
                        let fields = variant
                            .types
                            .iter()
                            .map(|ty| decode(ty))
                            .collect::<Result<Vec<_>, _>>()?;
                        writeln!(code, "{} = {},", variant.render(&fields)?, v.tag.spelling())
                            .unwrap();
                    }
                    code.push_str("}\n");
                }
            }
        }
        Ok(code)
    }
}

impl Shape {
    pub(super) fn nominal_arguments(&self, owner: u32) -> Result<&[Argument], String> {
        match self {
            Self::Nominal {
                slot, arguments, ..
            } if *slot == owner => Ok(arguments),
            _ => Err("wrong template type owner".into()),
        }
    }
}

impl Scope<'_> {
    pub(super) fn enum_variant(
        &self,
        slot: u32,
        index: u32,
        constraints: &Constraints<'_>,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let variant = self
            .context
            .declaration(slot)?
            .variants()?
            .get(index as usize)
            .ok_or("unknown template variant")?;
        let mut values = Vec::new();
        for _ in &variant.types {
            values.push(pop(stack, depth)?.into_value()?);
        }
        let ty = pop(stack, depth)?.into_type()?;
        let substitution = Substitution {
            owner: None,
            arguments: ty.nominal_arguments(slot)?,
        };
        let mut fields = Vec::new();
        for (formal, (actual, text)) in variant.types.iter().zip(values.into_iter().rev()) {
            if actual != substitution.instantiate_type(self, formal, constraints)? {
                return Err("wrong enum payload type".into());
            }
            fields.push(text);
        }
        let text = format!("{}::{}", ty.spelling(), variant.render(&fields)?);
        Ok(Term::Value(ty, text))
    }

    pub(super) fn struct_field(
        &self,
        slot: u32,
        index: u32,
        constraints: &Constraints<'_>,
        operand: Term,
    ) -> Result<Term, String> {
        operand.field_base().project(|ty, lhs| {
            let field = self
                .context
                .declaration(slot)?
                .fields()?
                .get(index as usize)
                .ok_or("unknown template struct field")?;
            let substitution = Substitution {
                owner: None,
                arguments: ty.nominal_arguments(slot)?,
            };
            let result = substitution.instantiate_type(self, &field.ty, constraints)?;
            Ok((result, format!("({lhs}).{}", field.name)))
        })
    }

    pub(super) fn struct_literal(
        &self,
        slot: u32,
        order: &[u32],
        constraints: &Constraints<'_>,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let decl = self.context.declaration(slot)?;
        if order.len() != decl.fields()?.len() {
            return Err("wrong template initializer count".into());
        }
        let mut seen = BTreeSet::new();
        let mut values = Vec::new();
        for _ in order {
            values.push(pop(stack, depth)?.into_value()?);
        }
        let ty = pop(stack, depth)?.into_type()?;
        let substitution = Substitution {
            owner: None,
            arguments: ty.nominal_arguments(slot)?,
        };
        let mut fields = Vec::new();
        for (&index, (actual, text)) in order.iter().zip(values.into_iter().rev()) {
            let field = decl
                .fields()?
                .get(index as usize)
                .ok_or("unknown template struct field")?;
            if !seen.insert(index) {
                return Err("duplicate template initializer".into());
            }
            if actual != substitution.instantiate_type(self, &field.ty, constraints)? {
                return Err(format!(
                    "wrong initializer type for {}.{}",
                    decl.name, field.name
                ));
            }
            fields.push(format!("{}: {text}", field.name));
        }
        let text = format!("{} {{ {} }}", ty.spelling(), fields.join(", "));
        Ok(Term::Value(ty, text))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_DEFINITIONS, Scalar, Template, bindings};
    use super::*;

    fn fields(decl: &mut Nominal) -> &mut Vec<StructField> {
        let NominalKind::Struct { fields } = &mut decl.kind else {
            panic!()
        };
        fields
    }

    fn fixture() -> (Template, Nominal) {
        let param = Op::Param { index: 0 };
        let length = Op::Constant { index: 1 };
        let result = vec![param.clone(), length.clone(), Op::Array];
        let root = Template {
            name: Some("items".into()),
            binders: vec![Binder::Type, Binder::Usize],
            predicates: vec![],
            parameters: vec![vec![length, param, Op::NominalType { slot: 0 }]],
            result,
            body: vec![
                Op::Argument { index: 0 },
                Op::StructField { slot: 0, index: 0 },
            ],
        };
        let decl = Nominal {
            name: "Packet".into(),
            predicates: vec![],
            binders: vec![Binder::Usize, Binder::Type],
            kind: NominalKind::Struct {
                fields: vec![StructField {
                    name: "values".into(),
                    ty: vec![Op::Param { index: 1 }, Op::Constant { index: 0 }, Op::Array],
                }],
            },
        };
        (root, decl)
    }

    fn render(root: &Template, nominals: &[Nominal]) -> Result<String, String> {
        bindings(
            std::slice::from_ref(root),
            &[],
            nominals,
            TargetConfig::host().unwrap(),
        )
    }

    #[test]
    fn field_owner_slot_and_argument_kinds_are_mandatory() {
        let (mut root, decl) = fixture();
        let table = std::slice::from_ref(&decl);
        let code = render(&root, table).unwrap();
        assert!(
            code.contains("pub struct Packet[nia_query_g0: usize, nia_query_g1] { values: [nia_query_g1; nia_query_g0] }"),
            "{code}"
        );
        assert!(
            code.contains("Packet[nia_query_g1, nia_query_g0]) [nia_query_g0; nia_query_g1] { (nia_query_arg0).values }"),
            "{code}"
        );
        assert!(render(&root, &[]).is_err());
        root.parameters[0].swap(0, 1);
        assert!(render(&root, table).is_err());
        root.parameters[0].swap(0, 1);
        root.body[1] = Op::StructField {
            slot: 0,
            index: u32::MAX,
        };
        assert!(render(&root, table).is_err());
        let mut other = decl.clone();
        other.name = "Other".into();
        let mut ty = root.parameters[0].clone();
        ty[2] = Op::NominalType { slot: 1 };
        root.parameters.push(ty);
        root.body[1] = Op::StructField { slot: 1, index: 0 };
        assert!(
            render(&root, &[decl, other])
                .unwrap_err()
                .contains("wrong template type owner")
        );
    }

    #[test]
    fn struct_graph_rejects_unreachable_cycles_and_non_type_field_programs() {
        let (root, decl) = fixture();
        let mut other = decl.clone();
        other.name = "Other".into();
        assert!(
            render(&root, &[decl.clone(), other])
                .unwrap_err()
                .contains("unreachable")
        );
        for invalid in [
            vec![Op::NominalType { slot: u32::MAX }],
            vec![
                Op::Constant { index: 0 },
                Op::Param { index: 1 },
                Op::NominalType { slot: 0 },
            ],
            vec![Op::StructField { slot: 0, index: 0 }],
            vec![Op::StructLiteral {
                slot: 0,
                fields: vec![0],
            }],
            vec![Op::Argument { index: 0 }],
            vec![Op::Param { index: 0 }],
        ] {
            let mut broken = decl.clone();
            fields(&mut broken).push(StructField {
                name: "extra".into(),
                ty: invalid,
            });
            assert!(render(&root, &[broken]).is_err());
        }
        let mut duplicate = decl.clone();
        fields(&mut duplicate).push(decl.fields().unwrap()[0].clone());
        assert!(render(&root, &[duplicate]).is_err());
        assert!(render(&root, &vec![decl; MAX_DEFINITIONS + 1]).is_err());
    }

    #[test]
    fn constructors_require_every_field_with_its_instantiated_type() {
        let (mut root, decl) = fixture();
        let table = std::slice::from_ref(&decl);
        std::mem::swap(&mut root.result, &mut root.parameters[0]);
        root.body = root.result.clone();
        root.body.extend([
            Op::Argument { index: 0 },
            Op::StructLiteral {
                slot: 0,
                fields: vec![0],
            },
        ]);
        assert!(
            render(&root, table)
                .unwrap()
                .contains("Packet[nia_query_g1, nia_query_g0] { values: nia_query_arg0 }")
        );
        for fields in [vec![], vec![u32::MAX], vec![0, 0]] {
            let mut invalid = root.clone();
            invalid.body[4] = Op::StructLiteral { slot: 0, fields };
            assert!(render(&invalid, table).is_err());
        }
        let mut duplicate = decl.clone();
        fields(&mut duplicate).push(StructField {
            name: "other".into(),
            ty: decl.fields().unwrap()[0].ty.clone(),
        });
        let mut invalid = root.clone();
        invalid.body[4] = Op::StructLiteral {
            slot: 0,
            fields: vec![0, 0],
        };
        invalid.body.insert(3, Op::Argument { index: 0 });
        assert!(
            render(&invalid, &[duplicate])
                .unwrap_err()
                .contains("duplicate template initializer")
        );
        root.parameters[0] = vec![Op::Primitive { ty: Scalar::I32 }];
        assert!(
            render(&root, table)
                .unwrap_err()
                .contains("wrong initializer type")
        );
        root.body.remove(3);
        assert!(render(&root, table).is_err());
    }

    #[test]
    fn detached_struct_and_trait_cannot_make_each_other_reachable() {
        use super::super::{Bound, Predicate, Trait, TraitRef};
        let (mut root, mut decl) = fixture();
        decl.predicates.push(Predicate {
            subject: vec![Op::Param { index: 1 }],
            bounds: vec![Bound {
                target: TraitRef::Declared { slot: 0 },
                arguments: vec![],
                bindings: vec![],
            }],
        });
        let mut marker = Trait {
            name: "Marker".into(),
            binders: vec![],
            predicates: vec![],
            associated: vec![],
            associated_values: vec![],
            methods: vec![],
            supertraits: vec![],
            defaults: vec![],
            implementations: vec![],
        };
        marker.predicates.push(Predicate {
            subject: vec![
                Op::Literal { value: 2 },
                Op::Primitive { ty: Scalar::I32 },
                Op::NominalType { slot: 0 },
            ],
            bounds: vec![Bound {
                target: TraitRef::Builtin {
                    tag: nia_ids::BuiltinTrait::Sized.stable_tag(),
                },
                arguments: vec![],
                bindings: vec![],
            }],
        });
        let check = |root: &Template| {
            bindings(
                std::slice::from_ref(root),
                std::slice::from_ref(&marker),
                std::slice::from_ref(&decl),
                TargetConfig::host().unwrap(),
            )
        };
        let code = check(&root).unwrap();
        assert!(code.contains("where nia_query_g1: Marker"), "{code}");
        root.parameters[0] = root.result.clone();
        root.body.truncate(1);
        assert!(check(&root).unwrap_err().contains("unreachable"));
    }
}
