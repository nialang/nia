// SPDX-License-Identifier: GPL-3.0-or-later
//! Interface-local trait slots. Dispatch stays open until client specialization.
#[cfg(test)]
mod tests;
use super::{
    Binder, Bound, Constraints, MAX_DEFINITIONS, Op, Predicate, Scalar, Scope, Shape, Template,
    Term, identifier, pop, reserved_binding_name,
};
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
    pub methods: Vec<Method>,
    pub supertraits: Vec<Bound>,
    pub defaults: Vec<MethodBody>,
    pub implementations: Vec<Implementation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Implementation {
    pub binders: Vec<Binder>,
    pub predicates: Vec<Predicate>,
    pub subject: Vec<Op>,
    pub arguments: Vec<Vec<Op>>,
    pub associated: Vec<Vec<Op>>,
    pub bodies: Vec<MethodBody>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodBody {
    pub method: u32,
    pub body: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Method {
    pub name: String,
    pub receiver: Receiver,
    pub parameters: Vec<MethodType>,
    pub result: MethodType,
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
pub enum MethodType {
    SelfType,
    Primitive { ty: Scalar },
    Parameter { index: u32 },
    Associated { index: u32 },
}

pub(super) fn declarations(traits: &[Trait], definitions: &[Template]) -> Result<String, String> {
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
            .map(|name| Shape::Projection {
                slot: slot as u32,
                associated_index: decl
                    .associated
                    .iter()
                    .position(|member| member == name)
                    .unwrap() as u32,
                subject: Box::new(Shape::SelfType),
                trait_name: decl.name.clone(),
                arguments: arguments.clone(),
                associated: name.clone(),
            })
            .collect::<Vec<_>>();
        constraints.entries.push(super::bounds::Constraint {
            subject: Shape::SelfType,
            target: TraitRef::Declared { slot: slot as u32 },
            arguments: arguments.clone(),
            bindings: decl
                .associated
                .iter()
                .cloned()
                .zip(associated.iter().cloned())
                .collect(),
        });
        constraints.entries.extend(inherited.entries);
        constraints.entries.extend(trait_constraints.entries);
        Methods {
            decl,
            definitions,
            binders: &binders,
            constraints,
            subject: Shape::SelfType,
            arguments,
            associated,
        }
        .render(&decl.defaults, true, &mut code)?;
        code.push_str("}\n");
        let mut headers = BTreeSet::new();
        for implementation in &decl.implementations {
            let header = implementation.binding(decl, traits, definitions, &mut code)?;
            if !headers.insert(header) {
                return Err("duplicate template implementation".into());
            }
        }
    }
    Ok(code)
}

impl Constraints<'_> {
    pub(super) fn dispatch(
        &self,
        slot: u32,
        method: u32,
        values: u32,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        let decl = self.traits.get(slot as usize).ok_or("unknown trait slot")?;
        let method = decl
            .methods
            .get(method as usize)
            .ok_or("unknown trait method")?;
        if values as usize != method.parameters.len() {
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
        let mut arguments = Vec::new();
        for _ in 0..decl.arity {
            arguments.push(pop(stack, depth)?.into_type()?);
        }
        arguments.reverse();
        let subject = pop(stack, depth)?.into_type()?;
        let mut matches = self.entries.iter().filter(|c| {
            c.target == (TraitRef::Declared { slot })
                && c.subject == subject
                && c.arguments == arguments
        });
        let bound = matches.next().ok_or("missing template method bound")?;
        if matches.next().is_some() {
            return Err("ambiguous template method bound".into());
        }
        let resolve = |ty: MethodType| -> Result<Shape, String> {
            Ok(match ty {
                MethodType::SelfType => subject.clone(),
                MethodType::Primitive { ty } => Shape::Primitive(ty),
                MethodType::Parameter { index } => arguments
                    .get(index as usize)
                    .ok_or("invalid trait parameter")?
                    .clone(),
                MethodType::Associated { index } => {
                    let name = decl
                        .associated
                        .get(index as usize)
                        .ok_or("invalid associated type")?;
                    bound
                        .associated(name)
                        .cloned()
                        .unwrap_or_else(|| Shape::Projection {
                            slot,
                            associated_index: index,
                            subject: Box::new(subject.clone()),
                            trait_name: decl.name.clone(),
                            arguments: arguments.clone(),
                            associated: name.clone(),
                        })
                }
            })
        };
        let mut values = Vec::new();
        for ((actual, text), formal) in args.into_iter().rev().zip(&method.parameters) {
            if actual != resolve(*formal)? {
                return Err("trait method parameter mismatch".into());
            }
            values.push(text);
        }
        let prefix = match receiver {
            Some((ty, text)) if ty == subject => format!("({text})."),
            None => format!("[{}]::", subject.spelling()),
            _ => return Err("invalid trait method receiver".into()),
        };
        Ok(Term::Value(
            resolve(method.result)?,
            format!("{prefix}{}({})", method.name, values.join(", ")),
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
    decl: &'a Trait,
    definitions: &'a [Template],
    binders: &'a [Binder],
    constraints: Constraints<'a>,
    subject: Shape,
    arguments: Vec<Shape>,
    associated: Vec<Shape>,
}

impl Methods<'_> {
    fn resolve(&self, ty: MethodType) -> Result<Shape, String> {
        Ok(match ty {
            MethodType::SelfType => self.subject.clone(),
            MethodType::Primitive { ty } => Shape::Primitive(ty),
            MethodType::Parameter { index } => self
                .arguments
                .get(index as usize)
                .ok_or("invalid trait parameter")?
                .clone(),
            MethodType::Associated { index } => self
                .associated
                .get(index as usize)
                .ok_or("invalid associated type")?
                .clone(),
        })
    }

    fn render(
        &self,
        bodies: &[MethodBody],
        declaration: bool,
        code: &mut String,
    ) -> Result<(), String> {
        let mut slots = vec![None; self.decl.methods.len()];
        for entry in bodies {
            let slot = slots
                .get_mut(entry.method as usize)
                .ok_or("unknown trait method body")?;
            if slot.replace(&entry.body).is_some() {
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
            let scope = Scope {
                binders: self.binders,
                self_ty: Some(self.subject.clone()),
                receiver: method.receiver != Receiver::None,
            };
            if scope.receiver {
                params.push(if method.receiver == Receiver::Value {
                    "self".to_owned()
                } else {
                    "&self".to_owned()
                });
                types.push(self.subject.clone());
            }
            for ty in &method.parameters {
                let ty = self.resolve(*ty)?;
                params.push(format!("arg{}: {}", types.len(), ty.spelling()));
                types.push(ty);
            }
            let result = self.resolve(method.result)?;
            write!(
                code,
                "fun {}({}) {}",
                method.name,
                params.join(", "),
                result.spelling()
            )
            .unwrap();
            if let Some(ops) = body {
                let (actual, text) = scope
                    .decode(ops, &types, &self.constraints, self.definitions)?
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

impl Implementation {
    fn binding(
        &self,
        decl: &Trait,
        traits: &[Trait],
        definitions: &[Template],
        code: &mut String,
    ) -> Result<String, String> {
        if self.binders.len() > 64
            || self.arguments.len() != decl.arity as usize
            || self.associated.len() != decl.associated.len()
        {
            return Err("trait implementation arity mismatch".into());
        }
        let scope = Scope::new(&self.binders);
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
        let constraints = Constraints::decode(&scope, &self.predicates, traits)?;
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
        Methods {
            decl,
            definitions,
            binders: &self.binders,
            constraints,
            subject,
            arguments,
            associated,
        }
        .render(&self.bodies, false, code)?;
        code.push_str("}\n");
        Ok(header)
    }
}
