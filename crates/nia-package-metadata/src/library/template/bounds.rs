// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable where clauses. Resolve all names from validated declarations.
use super::{Arithmetic, Op, Scope, Shape, Trait, TraitRef};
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
    pub target: TraitRef,
    pub arguments: Vec<Vec<Op>>,
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub name: String,
    pub ty: Vec<Op>,
}

pub(super) struct Constraint {
    pub(super) subject: Shape,
    pub(super) target: TraitRef,
    pub(super) arguments: Vec<Shape>,
    pub(super) bindings: Vec<(String, Shape)>,
}

#[derive(Default)]
pub(super) struct Constraints<'a> {
    pub(super) traits: &'a [Trait],
    pub(super) entries: Vec<Constraint>,
    pub(super) clauses: Vec<String>,
}

impl<'a> Constraints<'a> {
    pub(super) fn clause(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!(" where {}", self.clauses.join(", "))
        }
    }
    pub(super) fn decode(
        template: &Scope<'_>,
        predicates: &[Predicate],
        traits: &'a [Trait],
    ) -> Result<Self, String> {
        let mut result = Self {
            traits,
            ..Self::default()
        };
        for predicate in predicates {
            if predicate.bounds.is_empty() || predicate.bounds.len() > 64 - result.entries.len() {
                return Err("invalid number of template bounds".into());
            }
            let subject = template.shape(&predicate.subject)?;
            let mut bounds = Vec::new();
            for bound in &predicate.bounds {
                let (name, arity, associated) = match bound.target {
                    TraitRef::Builtin { tag } => {
                        let id =
                            BuiltinTrait::from_stable_tag(tag).ok_or("invalid template trait")?;
                        (
                            id.name(),
                            id.generic_count(),
                            id.associated_types()
                                .iter()
                                .map(|a| a.name())
                                .collect::<Vec<_>>(),
                        )
                    }
                    TraitRef::Declared { slot } => {
                        let decl = traits
                            .get(slot as usize)
                            .ok_or("missing template trait declaration")?;
                        (
                            decl.name.as_str(),
                            decl.arity as usize,
                            decl.associated.iter().map(String::as_str).collect(),
                        )
                    }
                };
                if bound.arguments.len() != arity || bound.bindings.len() > associated.len() {
                    return Err("invalid template trait arity".into());
                }
                let arguments = bound
                    .arguments
                    .iter()
                    .map(|ops| template.shape(ops))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut parts = arguments.iter().map(Shape::spelling).collect::<Vec<_>>();
                let mut bindings = Vec::new();
                for (i, binding) in bound.bindings.iter().enumerate() {
                    let name = *associated
                        .iter()
                        .find(|&&n| n == binding.name)
                        .ok_or("invalid template associated type")?;
                    if bound.bindings[..i].iter().any(|b| b.name == name) {
                        return Err("duplicate template associated type".into());
                    }
                    let ty = template.shape(&binding.ty)?;
                    parts.push(format!("{name} = {}", ty.spelling()));
                    bindings.push((name.to_owned(), ty));
                }
                let mut text = name.to_owned();
                if !parts.is_empty() {
                    text.push_str(&format!("[{}]", parts.join(", ")));
                }
                bounds.push(text);
                result.entries.push(Constraint {
                    subject: subject.clone(),
                    target: bound.target,
                    arguments,
                    bindings,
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
            c.target
                == (TraitRef::Builtin {
                    tag: trait_id.stable_tag(),
                })
                && &c.subject == lhs
                && c.arguments == std::slice::from_ref(rhs)
        });
        let result = matches
            .next()
            .and_then(|c| c.associated(BuiltinTrait::OUTPUT_ASSOC_TYPE))
            .ok_or("missing template operator bound or Output")?;
        if matches.next().is_some() {
            return Err("ambiguous template operator bound".into());
        }
        Ok(result.clone())
    }
}
impl Constraint {
    pub(super) fn associated(&self, name: &str) -> Option<&Shape> {
        self.bindings
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, ty)| ty)
    }
}
