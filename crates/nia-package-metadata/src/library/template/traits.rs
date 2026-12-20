// SPDX-License-Identifier: GPL-3.0-or-later
//! Interface-local trait slots. Dispatch stays open until client specialization.
#[cfg(test)]
mod tests;
use super::{
    Binder, Bound, Constraints, MAX_DEFINITIONS, Op, Predicate, Scalar, Scope, Shape, Template,
    Term, identifier, pop, reserved_binding_name,
};
use nia_target::TargetConfig;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TraitRef {
    Builtin { tag: u32 },
    Declared { slot: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trait {
    pub name: String,
    pub arity: u32,
    pub predicates: Vec<Predicate>,
    pub associated: Vec<String>,
    pub associated_values: Vec<AssociatedValue>,
    pub methods: Vec<Method>,
    pub supertraits: Vec<Bound>,
    pub defaults: Vec<MethodBody>,
    pub implementations: Vec<Implementation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssociatedValue {
    pub name: String,
    pub ty: MemberType,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Implementation {
    pub binders: Vec<Binder>,
    pub predicates: Vec<Predicate>,
    pub subject: Vec<Op>,
    pub arguments: Vec<Vec<Op>>,
    pub associated: Vec<Vec<Op>>,
    pub associated_values: Vec<Vec<Op>>,
    pub bodies: Vec<MethodBody>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodBody {
    pub method: u32,
    pub predicates: Vec<Predicate>,
    pub body: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Method {
    pub name: String,
    pub receiver: Receiver,
    pub predicates: Vec<Predicate>,
    pub binders: Vec<Binder>,
    pub parameters: Vec<Vec<Op>>,
    pub result: Vec<Op>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Receiver {
    Value,
    ReadOnly,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemberType {
    SelfType,
    Primitive { ty: Scalar },
    Parameter { index: u32 },
    Associated { index: u32 },
}

pub(super) fn declarations(
    traits: &[Trait],
    definitions: &[Template],
    target: TargetConfig,
) -> Result<String, String> {
    if traits.len() > MAX_DEFINITIONS {
        return Err("too many trait declarations".into());
    }
    let mut code = String::new();
    let mut names = BTreeSet::new();
    for (slot, decl) in traits.iter().enumerate() {
        if !identifier(&decl.name)
            || reserved_binding_name(&decl.name)
            || !names.insert(&decl.name)
            || nia_ids::BuiltinTrait::from_name(&decl.name).is_some()
            || decl.arity > 64
            || decl.associated.len() > 64
            || decl.associated_values.len() > 64
            || decl.methods.len() > 64
        {
            return Err(format!(
                "invalid or conflicting trait declaration {}",
                decl.name
            ));
        }
        let generics = if decl.arity == 0 {
            String::new()
        } else {
            format!(
                "[{}]",
                (0..decl.arity)
                    .map(|i| format!("G{i}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let path = format!("{}{generics}", decl.name);
        let binders = vec![Binder::Type; decl.arity as usize];
        let scope = Scope {
            target,
            binders: &binders,
            self_ty: Some(Shape::SelfType),
            receiver: false,
        };
        let super_predicate = Predicate {
            subject: vec![Op::SelfType],
            bounds: decl.supertraits.clone(),
        };
        let (super_clause, inherited) = if decl.supertraits.is_empty() {
            (String::new(), Constraints::default())
        } else {
            let inherited =
                Constraints::decode(&scope, std::slice::from_ref(&super_predicate), traits)?;
            let clause = inherited
                .clauses
                .iter()
                .map(|clause| {
                    clause
                        .strip_prefix("Self: ")
                        .ok_or("invalid supertrait subject")
                })
                .collect::<Result<Vec<_>, _>>()?
                .join(" + ");
            (clause, inherited)
        };
        let trait_constraints = Constraints::decode(&scope, &decl.predicates, traits)?;
        let where_clause = trait_constraints.clause();
        if super_clause.is_empty() {
            writeln!(code, "pub trait {path}{where_clause} {{").unwrap();
        } else {
            writeln!(code, "pub trait {path}: {super_clause}{where_clause} {{").unwrap();
        }
        let mut members = BTreeSet::new();
        for name in &decl.associated {
            if !identifier(name) || !members.insert(name) {
                return Err("invalid trait associated type".into());
            }
            writeln!(code, "type {name};").unwrap();
        }
        for method in &decl.methods {
            if !identifier(&method.name)
                || !members.insert(&method.name)
                || method.parameters.len() > 64
                || method.binders.len() > 64
            {
                return Err("invalid trait method".into());
            }
        }
        let mut constraints = Constraints {
            traits,
            ..Constraints::default()
        };
        let arguments = (0..decl.arity).map(Shape::Param).collect::<Vec<_>>();
        let associated = decl
            .associated
            .iter()
            .enumerate()
            .map(|(associated_index, name)| Shape::Projection {
                slot: slot as u32,
                associated_index: associated_index as u32,
                subject: Box::new(Shape::SelfType),
                trait_name: decl.name.clone(),
                arguments: arguments.clone(),
                associated: name.clone(),
            })
            .collect::<Vec<_>>();
        let own_bound = super::bounds::Constraint {
            subject: Shape::SelfType,
            target: TraitRef::Declared { slot: slot as u32 },
            arguments: arguments.clone(),
            bindings: decl
                .associated
                .iter()
                .cloned()
                .zip(associated.iter().cloned())
                .collect(),
        };
        constraints.entries.push(own_bound.clone());
        constraints.entries.extend(inherited.entries);
        constraints.entries.extend(trait_constraints.entries);
        for value in &decl.associated_values {
            if !identifier(&value.name) || !members.insert(&value.name) {
                return Err("invalid trait associated value".into());
            }
            let ty = own_bound.member_type(decl, value.ty)?;
            writeln!(code, "const {}: {};", value.name, ty.spelling()).unwrap();
        }
        Methods {
            target,
            decl,
            definitions,
            binders: &binders,
            constraints,
            own_bound,
        }
        .render(&decl.defaults, true, &mut code)?;
        code.push_str("}\n");
        let mut headers = BTreeSet::new();
        for implementation in &decl.implementations {
            let header = implementation.binding(
                slot as u32,
                decl,
                traits,
                definitions,
                target,
                &mut code,
            )?;
            if !headers.insert(header) {
                return Err("duplicate template implementation".into());
            }
        }
    }
    Ok(code)
}

impl super::bounds::Constraint {
    /// Resolve declaration-relative binders once. A substituted type can
    /// itself refer to the caller's binders with the same indices.
    pub(super) fn member_type(&self, decl: &Trait, ty: MemberType) -> Result<Shape, String> {
        Ok(match ty {
            MemberType::SelfType => self.subject.clone(),
            MemberType::Primitive { ty } => Shape::Primitive(ty),
            MemberType::Parameter { index } => self
                .arguments
                .get(index as usize)
                .ok_or("invalid trait parameter")?
                .clone(),
            MemberType::Associated { index } => {
                let name = decl
                    .associated
                    .get(index as usize)
                    .ok_or("invalid associated type")?;
                let TraitRef::Declared { slot } = self.target else {
                    return Err("expected a declared trait".into());
                };
                self.associated(name)
                    .cloned()
                    .unwrap_or_else(|| Shape::Projection {
                        slot,
                        associated_index: index,
                        subject: Box::new(self.subject.clone()),
                        trait_name: decl.name.clone(),
                        arguments: self.arguments.clone(),
                        associated: name.clone(),
                    })
            }
        })
    }
}

impl Constraints<'_> {
    pub(super) fn const_projection(
        &self,
        slot: u32,
        associated: u32,
        arguments: u32,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let (decl, bound) = self.projected_bound(slot, arguments, stack, depth)?;
        let value = decl
            .associated_values
            .get(associated as usize)
            .ok_or("unknown associated value")?;
        let ty = bound.member_type(decl, value.ty)?;
        let projection = super::Length::AssociatedConst {
            slot,
            associated,
            subject: Box::new(bound.subject.clone()),
            trait_name: decl.name.clone(),
            arguments: bound.arguments.clone(),
            name: value.name.clone(),
        };
        Ok(if ty == Shape::USIZE {
            Term::Const(projection)
        } else {
            Term::Value(ty, projection.spelling())
        })
    }

    pub(super) fn dispatch(
        &self,
        scope: &Scope<'_>,
        slot: u32,
        method: u32,
        [types, constants, values]: [u32; 3],
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let decl = self.traits.get(slot as usize).ok_or("unknown trait slot")?;
        let method = decl
            .methods
            .get(method as usize)
            .ok_or("unknown trait method")?;
        if values as usize != method.parameters.len() || values > 64 {
            return Err("trait method arity mismatch".into());
        }
        let mut args = Vec::new();
        for _ in 0..values {
            args.push(pop(stack, depth)?.into_value()?);
        }
        let receiver = if method.receiver == Receiver::None {
            None
        } else {
            Some(pop(stack, depth)?.into_value()?)
        };
        let (arguments, generics) =
            super::calls::generic_arguments(&method.binders, types, constants, stack, depth)?;
        let (_, bound) = self.projected_bound(slot, decl.arity, stack, depth)?;
        let subject = &bound.subject;
        let substitution = super::Substitution {
            owner: Some(bound),
            arguments: &arguments,
        };
        let resolve = |ty: &[Op]| substitution.method_type(scope, ty, self);
        let mut values = Vec::new();
        for ((actual, text), formal) in args.into_iter().rev().zip(&method.parameters) {
            if actual != resolve(formal)? {
                return Err("trait method parameter mismatch".into());
            }
            values.push(text);
        }
        let prefix = match receiver {
            Some((ty, text)) if &ty == subject => format!("({text})."),
            None => format!("[{}]::", subject.spelling()),
            _ => return Err("invalid trait method receiver".into()),
        };
        Ok(Term::Value(
            resolve(&method.result)?,
            format!("{prefix}{}{generics}({})", method.name, values.join(", ")),
        ))
    }
}

impl Trait {
    pub(super) fn bodies(&self) -> impl Iterator<Item = &[Op]> {
        self.defaults
            .iter()
            .chain(self.implementations.iter().flat_map(|i| &i.bodies))
            .map(|entry| entry.body.as_slice())
    }
}

struct Methods<'a> {
    target: TargetConfig,
    decl: &'a Trait,
    definitions: &'a [Template],
    binders: &'a [Binder],
    constraints: Constraints<'a>,
    own_bound: super::bounds::Constraint,
}

impl Methods<'_> {
    fn render(
        &self,
        bodies: &[MethodBody],
        declaration: bool,
        code: &mut String,
    ) -> Result<(), String> {
        let mut slots: Vec<Option<&MethodBody>> = vec![None; self.decl.methods.len()];
        for entry in bodies {
            let slot = slots
                .get_mut(entry.method as usize)
                .ok_or("unknown trait method body")?;
            if slot.replace(entry).is_some() {
                return Err("duplicate method body".into());
            }
        }
        for (index, (method, body)) in self.decl.methods.iter().zip(slots).enumerate() {
            if !declaration && body.is_none() {
                if self
                    .decl
                    .defaults
                    .iter()
                    .any(|m| m.method as usize == index)
                {
                    continue;
                }
                return Err("missing required method".into());
            }
            let mut params = Vec::new();
            let mut types = Vec::new();
            let start = self.binders.len();
            let binders = [self.binders, method.binders.as_slice()].concat();
            if binders.len() > 64 {
                return Err("too many trait method binders".into());
            }
            let arguments = method
                .binders
                .iter()
                .enumerate()
                .map(|(i, binder)| {
                    let index = (start + i) as u32;
                    match binder {
                        Binder::Type => Term::Type(Shape::Param(index)),
                        Binder::Usize => Term::Const(super::Length::Param(index)),
                    }
                })
                .collect::<Vec<_>>();
            let substitution = super::Substitution {
                owner: Some(&self.own_bound),
                arguments: &arguments,
            };
            let scope = Scope {
                target: self.target,
                binders: &binders,
                self_ty: Some(self.own_bound.subject.clone()),
                receiver: method.receiver != Receiver::None,
            };
            if scope.receiver {
                params.push(if method.receiver == Receiver::Value {
                    "self".to_owned()
                } else {
                    "&self".to_owned()
                });
                types.push(self.own_bound.subject.clone());
            }
            if let Some(body) = body
                && !predicates_match(&method.predicates, &body.predicates)
            {
                return Err(format!(
                    "wrong where predicates for trait method {}",
                    method.name
                ));
            }
            let method_constraints = Constraints::method(
                &scope,
                &method.predicates,
                self.constraints.traits,
                &substitution,
            )?;
            let mut body_constraints = Constraints {
                traits: self.constraints.traits,
                entries: self.constraints.entries.clone(),
                clauses: self.constraints.clauses.clone(),
            };
            body_constraints
                .entries
                .extend(method_constraints.entries.iter().cloned());
            for ops in &method.parameters {
                let ty = substitution.method_type(&scope, ops, &body_constraints)?;
                params.push(format!("arg{}: {}", types.len(), ty.spelling()));
                types.push(ty);
            }
            let result = substitution.method_type(&scope, &method.result, &body_constraints)?;
            write!(
                code,
                "fun {}{}({}) {}{}",
                method.name,
                scope.generics_from(start),
                params.join(", "),
                result.spelling(),
                method_constraints.clause()
            )
            .unwrap();
            if let Some(body) = body {
                let (actual, text) = scope
                    .decode(&body.body, &types, &body_constraints, self.definitions)?
                    .into_value()?;
                if actual != result {
                    return Err(format!("wrong result for trait method {}", method.name));
                }
                writeln!(code, " {{ {text} }}").unwrap();
            } else {
                code.push_str(";\n")
            }
        }
        Ok(())
    }
}

fn predicates_match(required: &[Predicate], actual: &[Predicate]) -> bool {
    if required.len() != actual.len() {
        return false;
    }
    let mut matched = vec![false; actual.len()];
    for required in required {
        let Some(index) = actual.iter().enumerate().find_map(|(index, actual)| {
            (!matched[index] && predicate_matches(required, actual)).then_some(index)
        }) else {
            return false;
        };
        matched[index] = true;
    }
    true
}

fn predicate_matches(required: &Predicate, actual: &Predicate) -> bool {
    if required.subject != actual.subject || required.bounds.len() != actual.bounds.len() {
        return false;
    }
    let mut matched = vec![false; actual.bounds.len()];
    for required in &required.bounds {
        let Some(index) = actual
            .bounds
            .iter()
            .enumerate()
            .find_map(|(index, actual)| {
                (!matched[index] && bound_matches(required, actual)).then_some(index)
            })
        else {
            return false;
        };
        matched[index] = true;
    }
    true
}

fn bound_matches(required: &Bound, actual: &Bound) -> bool {
    if required.target != actual.target
        || required.arguments != actual.arguments
        || required.bindings.len() != actual.bindings.len()
    {
        return false;
    }
    let mut matched = vec![false; actual.bindings.len()];
    for required in &required.bindings {
        let Some(index) = actual
            .bindings
            .iter()
            .enumerate()
            .find_map(|(index, actual)| {
                (!matched[index] && required.name == actual.name && required.ty == actual.ty)
                    .then_some(index)
            })
        else {
            return false;
        };
        matched[index] = true;
    }
    true
}

impl Implementation {
    fn binding(
        &self,
        slot: u32,
        decl: &Trait,
        traits: &[Trait],
        definitions: &[Template],
        target: TargetConfig,
        code: &mut String,
    ) -> Result<String, String> {
        if self.binders.len() > 64
            || self.arguments.len() != decl.arity as usize
            || self.associated.len() != decl.associated.len()
            || self.associated_values.len() != decl.associated_values.len()
        {
            return Err("trait implementation arity mismatch".into());
        }
        let scope = Scope::new(&self.binders, target);
        let subject = scope.shape(&self.subject)?;
        let arguments = self
            .arguments
            .iter()
            .map(|ops| scope.shape(ops))
            .collect::<Result<Vec<_>, _>>()?;
        let associated = self
            .associated
            .iter()
            .map(|ops| scope.shape(ops))
            .collect::<Result<Vec<_>, _>>()?;
        let mut constraints = Constraints::decode(&scope, &self.predicates, traits)?;
        let args = if arguments.is_empty() {
            String::new()
        } else {
            format!(
                "[{}]",
                arguments
                    .iter()
                    .map(Shape::spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let header = format!(
            "extend{} {} : {}{args}{}",
            scope.generics(),
            subject.spelling(),
            decl.name,
            constraints.clause()
        );
        writeln!(code, "{header} {{").unwrap();
        for (name, ty) in decl.associated.iter().zip(&associated) {
            writeln!(code, "type {name} = {};", ty.spelling()).unwrap();
        }
        let own_bound = super::bounds::Constraint {
            subject: subject.clone(),
            target: TraitRef::Declared { slot },
            arguments: arguments.clone(),
            bindings: decl
                .associated
                .iter()
                .cloned()
                .zip(associated.iter().cloned())
                .collect(),
        };
        // A deferred initializer may use the implementation's declared
        // predicates. The witness being defined cannot prove itself.
        for (value, body) in decl.associated_values.iter().zip(&self.associated_values) {
            let ty = own_bound.member_type(decl, value.ty)?;
            let (actual, expression) =
                scope
                    .const_initializer(body, &constraints)
                    .map_err(|reason| {
                        format!("invalid associated constant {}: {reason}", value.name)
                    })?;
            if actual != ty {
                return Err(format!("wrong type for associated value {}", value.name));
            }
            writeln!(
                code,
                "const {}: {} = {expression};",
                value.name,
                ty.spelling()
            )
            .unwrap();
        }
        if let Some(existing) = constraints.entries.iter().find(|entry| {
            entry.subject == own_bound.subject
                && entry.target == own_bound.target
                && entry.arguments == own_bound.arguments
        }) {
            if existing.bindings != own_bound.bindings {
                return Err("conflicting implementation associated type bindings".into());
            }
        } else {
            constraints.entries.push(own_bound.clone());
        }
        Methods {
            target,
            decl,
            definitions,
            binders: &self.binders,
            constraints,
            own_bound,
        }
        .render(&self.bodies, false, code)?;
        code.push_str("}\n");
        Ok(header)
    }
}

impl Scope<'_> {
    fn const_initializer(
        &self,
        body: &[Op],
        constraints: &Constraints<'_>,
    ) -> Result<(Shape, String), String> {
        if matches!(
            body,
            [Op::Bool { .. } | Op::Char { .. } | Op::Integer { .. } | Op::Float { .. }]
        ) {
            return self.decode(body, &[], constraints, &[])?.into_value();
        }
        if body.iter().any(|op| {
            !matches!(
                op,
                Op::Param { .. }
                    | Op::Primitive { .. }
                    | Op::SelfType
                    | Op::Projection { .. }
                    | Op::Array
                    | Op::TupleType { .. }
                    | Op::Constant { .. }
                    | Op::Literal { .. }
                    | Op::Layout { .. }
                    | Op::ConstProjection { .. }
                    | Op::Binary { .. }
            )
        }) {
            return Err("runtime operation in associated constant".into());
        }
        let Term::Const(value) = self.decode(body, &[], constraints, &[])? else {
            return Err("expected a usize constant expression".into());
        };
        Ok((Shape::USIZE, value.spelling()))
    }
}
