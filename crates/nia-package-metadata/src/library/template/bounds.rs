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

#[derive(Clone)]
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
        let direct = result.entries.clone();
        for entry in direct {
            let mut active = Vec::new();
            result.expand(
                entry.target,
                entry.subject,
                entry.arguments,
                entry.bindings,
                &mut active,
                0,
            )?;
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

    pub(super) fn projection(
        &self,
        slot: u32,
        associated: u32,
        arguments: u32,
        stack: &mut Vec<(super::Term, usize)>,
        depth: &mut usize,
    ) -> Result<super::Term, String> {
        let declaration = self
            .traits
            .get(slot as usize)
            .ok_or("unknown associated type trait")?;
        let name = declaration
            .associated
            .get(associated as usize)
            .ok_or("unknown associated type")?
            .clone();
        if arguments as usize != declaration.arity as usize {
            return Err("associated type trait arity mismatch".into());
        }
        let mut actual_arguments = Vec::with_capacity(arguments as usize);
        for _ in 0..arguments {
            actual_arguments.push(super::pop(stack, depth)?.into_type()?);
        }
        actual_arguments.reverse();
        let subject = super::pop(stack, depth)?.into_type()?;
        let mut matching = self.entries.iter().filter(|entry| {
            entry.target == (TraitRef::Declared { slot })
                && entry.subject == subject
                && entry.arguments == actual_arguments
        });
        let bound = matching.next().ok_or("missing template projection bound")?;
        if matching.next().is_some() {
            return Err("ambiguous template projection bound".into());
        }
        let ty = bound
            .associated(&name)
            .cloned()
            .unwrap_or_else(|| super::Shape::Projection {
                slot,
                associated_index: associated,
                subject: Box::new(subject),
                trait_name: declaration.name.clone(),
                arguments: actual_arguments,
                associated: name,
            });
        Ok(super::Term::Type(ty))
    }

    fn expand(
        &mut self,
        target: TraitRef,
        subject: Shape,
        arguments: Vec<Shape>,
        bindings: Vec<(String, Shape)>,
        active: &mut Vec<u32>,
        depth: usize,
    ) -> Result<(), String> {
        let TraitRef::Declared { slot } = target else {
            return Ok(());
        };
        if depth > 32 || active.contains(&slot) {
            return Err("cyclic or deep template supertrait graph".into());
        }
        let decl = self
            .traits
            .get(slot as usize)
            .ok_or("missing template trait")?;
        if arguments.len() != decl.arity as usize {
            return Err("supertrait argument arity mismatch".into());
        }
        active.push(slot);
        for bound in &decl.supertraits {
            let next_args = bound
                .arguments
                .iter()
                .map(|ops| instantiate(ops, &arguments, &subject, decl.arity))
                .collect::<Result<Vec<_>, _>>()?;
            let mut next_bindings = Vec::new();
            for binding in &bound.bindings {
                let ty = instantiate(&binding.ty, &arguments, &subject, decl.arity)?;
                next_bindings.push((binding.name.clone(), ty));
            }
            let names = match bound.target {
                TraitRef::Builtin { tag } => nia_ids::BuiltinTrait::from_stable_tag(tag)
                    .ok_or("invalid supertrait")?
                    .associated_types()
                    .iter()
                    .map(|a| a.name().to_owned())
                    .collect::<Vec<_>>(),
                TraitRef::Declared { slot } => self
                    .traits
                    .get(slot as usize)
                    .ok_or("missing supertrait")?
                    .associated
                    .clone(),
            };
            for (name, ty) in &bindings {
                if names.contains(name) && !next_bindings.iter().any(|(n, _)| n == name) {
                    next_bindings.push((name.clone(), ty.clone()));
                }
            }
            self.insert(Constraint {
                subject: subject.clone(),
                target: bound.target,
                arguments: next_args.clone(),
                bindings: next_bindings.clone(),
            })?;
            self.expand(
                bound.target,
                subject.clone(),
                next_args,
                next_bindings,
                active,
                depth + 1,
            )?;
        }
        active.pop();
        Ok(())
    }
}

fn instantiate(
    ops: &[Op],
    arguments: &[Shape],
    subject: &Shape,
    arity: u32,
) -> Result<Shape, String> {
    let binders = vec![super::Binder::Type; arity as usize];
    let scope = Scope {
        binders: &binders,
        self_ty: Some(Shape::SelfType),
        receiver: false,
    };
    let original = scope.shape(ops)?;
    fn subst(shape: &Shape, arguments: &[Shape], subject: &Shape) -> Result<Shape, String> {
        Ok(match shape {
            Shape::Param(i) => arguments
                .get(*i as usize)
                .ok_or("invalid supertrait binder")?
                .clone(),
            Shape::SelfType => subject.clone(),
            Shape::Primitive(p) => Shape::Primitive(*p),
            Shape::Projection {
                slot,
                associated_index,
                subject: projection_subject,
                trait_name,
                arguments: projection_arguments,
                associated,
            } => Shape::Projection {
                slot: *slot,
                associated_index: *associated_index,
                subject: Box::new(subst(projection_subject, arguments, subject)?),
                trait_name: trait_name.clone(),
                arguments: projection_arguments
                    .iter()
                    .map(|argument| subst(argument, arguments, subject))
                    .collect::<Result<_, _>>()?,
                associated: associated.clone(),
            },
            Shape::Tuple(fields) => Shape::Tuple(
                fields
                    .iter()
                    .map(|t| subst(t, arguments, subject))
                    .collect::<Result<_, _>>()?,
            ),
            Shape::Array(elem, len) => {
                Shape::Array(Box::new(subst(elem, arguments, subject)?), len.clone())
            }
        })
    }
    subst(&original, arguments, subject)
}
impl Constraints<'_> {
    fn insert(&mut self, mut value: Constraint) -> Result<(), String> {
        if let Some(existing) = self.entries.iter_mut().find(|entry| {
            entry.subject == value.subject
                && entry.target == value.target
                && entry.arguments == value.arguments
        }) {
            for (name, ty) in value.bindings.drain(..) {
                if let Some((_, previous)) = existing.bindings.iter().find(|(old, _)| *old == name)
                {
                    if *previous != ty {
                        return Err(format!("conflicting associated type binding {name}"));
                    }
                } else {
                    existing.bindings.push((name, ty));
                }
            }
        } else {
            self.entries.push(value);
        }
        Ok(())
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
