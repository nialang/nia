// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable where clauses. Resolve all names from validated declarations.
use super::{Argument, Arithmetic, Binder, Op, Scope, Shape, Substitution, Trait, TraitRef};
use nia_ids::BuiltinTrait;
use serde::{Deserialize, Serialize};

const MAX_BOUNDS: usize = 64;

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
    pub(super) arguments: Vec<Argument>,
    pub(super) bindings: Vec<(String, Shape)>,
}

#[derive(Default)]
pub(super) struct Constraints<'a> {
    pub(super) traits: &'a [Trait],
    pub(super) entries: Vec<Constraint>,
    pub(super) clauses: Vec<String>,
}

impl Scope<'_> {
    pub(super) fn trait_arguments(
        &self,
        binders: &[Binder],
        arguments: &[Vec<Op>],
        substitution: Option<&Substitution<'_>>,
    ) -> Result<Vec<Argument>, String> {
        if binders.len() > 64 || binders.len() != arguments.len() {
            return Err("invalid template trait arity".into());
        }
        binders
            .iter()
            .zip(arguments)
            .map(|(&binder, ops)| {
                let expanded;
                let ops = if let Some(substitution) = substitution {
                    expanded = substitution.expand(ops)?;
                    &expanded
                } else {
                    ops
                };
                Argument::checked(binder, self.decode(ops, &[], &Constraints::default(), &[])?)
            })
            .collect()
    }
}

struct TraitContract<'a> {
    name: &'a str,
    binders: std::borrow::Cow<'a, [Binder]>,
    associated: Vec<&'a str>,
}

impl TraitRef {
    fn contract(self, traits: &[Trait]) -> Result<TraitContract<'_>, String> {
        Ok(match self {
            Self::Builtin { tag } => {
                let id = BuiltinTrait::from_stable_tag(tag).ok_or("invalid template trait")?;
                TraitContract {
                    name: id.name(),
                    binders: std::borrow::Cow::Owned(vec![Binder::Type; id.generic_count()]),
                    associated: id.associated_types().iter().map(|a| a.name()).collect(),
                }
            }
            Self::Declared { slot } => {
                let decl = traits
                    .get(slot as usize)
                    .ok_or("missing template trait declaration")?;
                TraitContract {
                    name: &decl.name,
                    binders: std::borrow::Cow::Borrowed(&decl.binders),
                    associated: decl.associated.iter().map(String::as_str).collect(),
                }
            }
        })
    }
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
        Self::decode_with(template, predicates, traits, None)
    }

    pub(super) fn method(
        scope: &Scope<'_>,
        predicates: &[Predicate],
        traits: &'a [Trait],
        substitution: &super::Substitution<'_>,
    ) -> Result<Self, String> {
        Self::decode_with(scope, predicates, traits, Some(substitution))
    }

    fn decode_with(
        scope: &Scope<'_>,
        predicates: &[Predicate],
        traits: &'a [Trait],
        substitution: Option<&Substitution<'_>>,
    ) -> Result<Self, String> {
        let shape = |ops: &[Op]| match substitution {
            Some(substitution) => scope.shape(&substitution.expand(ops)?),
            None => scope.shape(ops),
        };
        let mut result = Self {
            traits,
            ..Self::default()
        };
        for predicate in predicates {
            if predicate.bounds.is_empty()
                || predicate.bounds.len() > MAX_BOUNDS - result.entries.len()
            {
                return Err("invalid number of template bounds".into());
            }
            let subject = shape(&predicate.subject)?;
            let mut bounds = Vec::new();
            for bound in &predicate.bounds {
                let TraitContract {
                    name,
                    binders,
                    associated,
                } = bound.target.contract(traits)?;
                if bound.bindings.len() > associated.len() {
                    return Err("invalid template trait arity".into());
                }
                let arguments = scope.trait_arguments(&binders, &bound.arguments, substitution)?;
                let mut parts = arguments.iter().map(Argument::spelling).collect::<Vec<_>>();
                let mut bindings = Vec::new();
                for (i, binding) in bound.bindings.iter().enumerate() {
                    let name = *associated
                        .iter()
                        .find(|&&n| n == binding.name)
                        .ok_or("invalid template associated type")?;
                    if bound.bindings[..i].iter().any(|b| b.name == name) {
                        return Err("duplicate template associated type".into());
                    }
                    let ty = shape(&binding.ty)?;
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
        // Count traversals, including repeated paths through a diamond.
        // Limiting the merged result alone leaves expansion unbounded.
        let mut remaining = MAX_BOUNDS - result.entries.len();
        let direct = result.entries.clone();
        for entry in direct {
            result.expand(&entry, &mut Vec::new(), scope, &mut remaining)?;
        }
        Ok(result)
    }

    pub(super) fn arithmetic(
        &self,
        op: Arithmetic,
        lhs: &Shape,
        rhs: &Shape,
    ) -> Result<Shape, String> {
        if lhs == rhs
            && matches!(lhs, Shape::Primitive(ty) if !matches!(ty, super::Scalar::Bool | super::Scalar::Char))
        {
            return Ok(lhs.clone());
        }
        let trait_id = match op {
            Arithmetic::Add => BuiltinTrait::Add,
            Arithmetic::Sub => BuiltinTrait::Sub,
            Arithmetic::Mul => BuiltinTrait::Mul,
            Arithmetic::Div => BuiltinTrait::Div,
            Arithmetic::Rem => BuiltinTrait::Rem,
        };
        self.operator(trait_id, lhs, Some(rhs))?
            .associated(BuiltinTrait::OUTPUT_ASSOC_TYPE)
            .cloned()
            .ok_or_else(|| "missing template operator Output".into())
    }

    pub(super) fn operator(
        &self,
        trait_id: BuiltinTrait,
        lhs: &Shape,
        rhs: Option<&Shape>,
    ) -> Result<&Constraint, String> {
        let target = TraitRef::Builtin {
            tag: trait_id.stable_tag(),
        };
        let mut matches = self.entries.iter().filter(|entry| {
            entry.target == target
                && &entry.subject == lhs
                && match entry.arguments.as_slice() {
                    [] => rhs.is_none(),
                    [Argument::Type(ty)] => Some(ty) == rhs,
                    _ => false,
                }
        });
        let result = matches.next().ok_or("missing template operator bound")?;
        if matches.next().is_some() {
            return Err("ambiguous template operator bound".into());
        }
        Ok(result)
    }

    /// All projected members use the same validated declaring witness.
    pub(super) fn projected_bound(
        &self,
        slot: u32,
        arguments: u32,
        stack: &mut Vec<(super::Term, usize)>,
        depth: &mut usize,
    ) -> Result<(&Trait, &Constraint), String> {
        let declaration = self
            .traits
            .get(slot as usize)
            .ok_or("unknown projection trait")?;
        if arguments as usize != declaration.binders.len() || arguments > 64 {
            return Err("projection trait arity mismatch".into());
        }
        let mut actual = Vec::new();
        for &binder in declaration.binders.iter().rev() {
            actual.push(Argument::checked(binder, super::pop(stack, depth)?)?);
        }
        actual.reverse();
        let subject = super::pop(stack, depth)?.into_type()?;
        let mut matching = self.entries.iter().filter(|entry| {
            entry.target == (TraitRef::Declared { slot })
                && entry.subject == subject
                && entry.arguments == actual
        });
        let bound = matching.next().ok_or("missing template projection bound")?;
        if matching.next().is_some() {
            return Err("ambiguous template projection bound".into());
        }
        Ok((declaration, bound))
    }

    pub(super) fn projection(
        &self,
        slot: u32,
        associated: u32,
        arguments: u32,
        stack: &mut Vec<(super::Term, usize)>,
        depth: &mut usize,
    ) -> Result<super::Term, String> {
        let (decl, bound) = self.projected_bound(slot, arguments, stack, depth)?;
        Ok(super::Term::Type(bound.member_type(
            decl,
            super::MemberType::Associated { index: associated },
        )?))
    }

    fn expand(
        &mut self,
        entry: &Constraint,
        active: &mut Vec<u32>,
        scope: &Scope<'_>,
        remaining: &mut usize,
    ) -> Result<(), String> {
        let TraitRef::Declared { slot } = entry.target else {
            return Ok(());
        };
        if active.len() > 32 || active.contains(&slot) {
            return Err("cyclic or deep template supertrait graph".into());
        }
        let decl = self
            .traits
            .get(slot as usize)
            .ok_or("missing template trait")?;
        if entry.arguments.len() != decl.binders.len() {
            return Err("supertrait argument arity mismatch".into());
        }
        *remaining = remaining
            .checked_sub(decl.supertraits.len())
            .ok_or("invalid number of template bounds")?;
        active.push(slot);
        for bound in &decl.supertraits {
            let contract = bound.target.contract(self.traits)?;
            let next_args = scope.trait_arguments(
                &contract.binders,
                &bound.arguments,
                Some(&Substitution {
                    owner: Some(entry),
                    arguments: &[],
                }),
            )?;
            let mut next_bindings = Vec::new();
            for binding in &bound.bindings {
                let ty = entry.instantiate(scope, &binding.ty)?;
                next_bindings.push((binding.name.clone(), ty));
            }
            for (name, ty) in &entry.bindings {
                if contract.associated.contains(&name.as_str())
                    && !next_bindings.iter().any(|(n, _)| n == name)
                {
                    next_bindings.push((name.clone(), ty.clone()));
                }
            }
            let next = Constraint {
                subject: entry.subject.clone(),
                target: bound.target,
                arguments: next_args,
                bindings: next_bindings,
            };
            self.insert(next.clone())?;
            self.expand(&next, active, scope, remaining)?;
        }
        active.pop();
        Ok(())
    }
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
    fn instantiate(&self, scope: &Scope<'_>, ops: &[Op]) -> Result<Shape, String> {
        scope.shape(
            &super::Substitution {
                owner: Some(self),
                arguments: &[],
            }
            .expand(ops)?,
        )
    }

    pub(super) fn associated(&self, name: &str) -> Option<&Shape> {
        self.bindings
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, ty)| ty)
    }
}
