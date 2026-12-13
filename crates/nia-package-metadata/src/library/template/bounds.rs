// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable where clauses. All emitted names come from builtin descriptors.
use super::{Arithmetic, Op, Shape, Template};
use nia_ids::BuiltinTrait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Predicate {
    pub subject: Vec<Op>,
    pub bounds: Vec<Bound>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    pub trait_tag: u32,
    pub arguments: Vec<Vec<Op>>,
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub name: String,
    pub ty: Vec<Op>,
}

struct Constraint {
    subject: Shape,
    trait_id: BuiltinTrait,
    arguments: Vec<Shape>,
    output: Option<Shape>,
}

#[derive(Default)]
pub(super) struct Constraints {
    entries: Vec<Constraint>,
    pub(super) clauses: Vec<String>,
}

impl Constraints {
    pub(super) fn decode(template: &Template) -> Result<Self, String> {
        let mut result = Self::default();
        for predicate in &template.predicates {
            if predicate.bounds.is_empty() || predicate.bounds.len() > 64 - result.entries.len() {
                return Err("invalid number of template bounds".into());
            }
            let subject = template.shape(&predicate.subject)?;
            let mut bounds = Vec::new();
            for bound in &predicate.bounds {
                let trait_id = BuiltinTrait::from_stable_tag(bound.trait_tag)
                    .ok_or("invalid template trait")?;
                if bound.arguments.len() != trait_id.generic_count()
                    || bound.bindings.len() > trait_id.associated_types().len()
                {
                    return Err("invalid template trait arity".into());
                }
                let arguments = bound
                    .arguments
                    .iter()
                    .map(|ops| template.shape(ops))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut parts = arguments.iter().map(Shape::spelling).collect::<Vec<_>>();
                let mut output = None;
                for (i, binding) in bound.bindings.iter().enumerate() {
                    let name = trait_id
                        .associated_types()
                        .iter()
                        .find(|item| item.name() == binding.name)
                        .ok_or("invalid template associated type")?
                        .name();
                    if bound.bindings[..i].iter().any(|b| b.name == name) {
                        return Err("duplicate template associated type".into());
                    }
                    let ty = template.shape(&binding.ty)?;
                    parts.push(format!("{name} = {}", ty.spelling()));
                    if name == BuiltinTrait::OUTPUT_ASSOC_TYPE {
                        output = Some(ty);
                    }
                }
                let mut text = trait_id.name().to_owned();
                if !parts.is_empty() {
                    text.push_str(&format!("[{}]", parts.join(", ")));
                }
                bounds.push(text);
                result.entries.push(Constraint {
                    subject: subject.clone(),
                    trait_id,
                    arguments,
                    output,
                });
            }
            result
                .clauses
                .push(format!("{}: {}", subject.spelling(), bounds.join(" + ")));
        }
        Ok(result)
    }

    pub(super) fn arithmetic(
        &self,
        op: Arithmetic,
        lhs: &Shape,
        rhs: &Shape,
    ) -> Result<Shape, String> {
        let trait_id = match op {
            Arithmetic::Add => BuiltinTrait::Add,
            Arithmetic::Sub => BuiltinTrait::Sub,
            Arithmetic::Mul => BuiltinTrait::Mul,
            Arithmetic::Div => BuiltinTrait::Div,
            Arithmetic::Rem => BuiltinTrait::Rem,
        };
        let mut matches = self.entries.iter().filter(|c| {
            c.trait_id == trait_id && &c.subject == lhs && c.arguments == std::slice::from_ref(rhs)
        });
        let result = matches
            .next()
            .and_then(|c| c.output.as_ref())
            .ok_or("missing template operator bound or Output")?;
        if matches.next().is_some() {
            return Err("ambiguous template operator bound".into());
        }
        Ok(result.clone())
    }
}
