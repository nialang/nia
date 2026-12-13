// SPDX-License-Identifier: GPL-3.0-or-later
//! Interface-local trait slots. Dispatch stays open until client specialization.
#[cfg(test)]
mod tests;
use super::{
    Constraints, MAX_DEFINITIONS, Scalar, Shape, Template, Term, identifier, pop,
    reserved_binding_name,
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
    pub associated: Vec<String>,
    pub methods: Vec<Method>,
    pub implementations: Vec<Implementation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Implementation {
    pub subject: Scalar,
    pub arguments: Vec<Scalar>,
    pub associated: Vec<Scalar>,
    pub bodies: Vec<u32>,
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
    let mut used = vec![false; traits.len()];
    for bound in definitions
        .iter()
        .flat_map(|d| &d.predicates)
        .flat_map(|p| &p.bounds)
    {
        if let TraitRef::Declared { slot } = bound.target {
            *used
                .get_mut(slot as usize)
                .ok_or("unknown template trait")? = true;
        }
    }
    if used.contains(&false) {
        return Err("unused template trait".into());
    }
    let mut code = String::new();
    let mut names = BTreeSet::new();
    for decl in traits {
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
        writeln!(code, "pub trait {path} {{").unwrap();
        let mut members = BTreeSet::new();
        for name in &decl.associated {
            if !identifier(name) || !members.insert(name) {
                return Err("invalid trait associated type".into());
            }
            writeln!(code, "type {name};").unwrap();
        }
        let spell = |ty: MethodType| -> Result<String, String> {
            Ok(match ty {
                MethodType::SelfType => "Self".into(),
                MethodType::Primitive { ty } => ty.spelling().into(),
                MethodType::Parameter { index } if index < decl.arity => format!("G{index}"),
                MethodType::Parameter { .. } => return Err("invalid trait parameter".into()),
                MethodType::Associated { index } => {
                    let name = decl
                        .associated
                        .get(index as usize)
                        .ok_or("invalid associated type index")?;
                    format!("[Self as {path}]::{name}")
                }
            })
        };
        for method in &decl.methods {
            if !identifier(&method.name)
                || !members.insert(&method.name)
                || method.parameters.len() > 64
            {
                return Err("invalid trait method".into());
            }
            let mut params = match method.receiver {
                Receiver::Value => vec!["self".to_owned()],
                Receiver::ReadOnly => vec!["&self".to_owned()],
                Receiver::None => vec![],
            };
            for (i, ty) in method.parameters.iter().enumerate() {
                params.push(format!("arg{i}: {}", spell(*ty)?));
            }
            writeln!(
                code,
                "fun {}({}) {};",
                method.name,
                params.join(", "),
                spell(method.result)?
            )
            .unwrap();
        }
        code.push_str("}\n");
        let mut headers = BTreeSet::new();
        for implementation in &decl.implementations {
            let header = implementation.binding(decl, definitions, &mut code)?;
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
                MethodType::Parameter { index } => arguments[index as usize].clone(),
                MethodType::Associated { index } => bound
                    .associated(&decl.associated[index as usize])
                    .ok_or("missing method associated type binding")?
                    .clone(),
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
            None if matches!(subject, Shape::Param(_)) => format!("[{}]::", subject.spelling()),
            _ => return Err("invalid trait method receiver".into()),
        };
        Ok(Term::Value(
            resolve(method.result)?,
            format!("{prefix}{}({})", method.name, values.join(", ")),
        ))
    }
}
impl Implementation {
    fn binding(
        &self,
        decl: &Trait,
        definitions: &[Template],
        code: &mut String,
    ) -> Result<String, String> {
        if self.arguments.len() != decl.arity as usize
            || self.associated.len() != decl.associated.len()
            || self.bodies.len() != decl.methods.len()
        {
            return Err("trait implementation arity mismatch".into());
        }
        let args = if self.arguments.is_empty() {
            String::new()
        } else {
            format!(
                "[{}]",
                self.arguments
                    .iter()
                    .map(|a| a.spelling())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let header = format!("extend {} : {}{args}", self.subject.spelling(), decl.name);
        writeln!(code, "{header} {{").unwrap();
        for (name, ty) in decl.associated.iter().zip(&self.associated) {
            writeln!(code, "type {name} = {};", ty.spelling()).unwrap();
        }
        let resolve = |ty: MethodType| match ty {
            MethodType::SelfType => self.subject,
            MethodType::Parameter { index } => self.arguments[index as usize],
            MethodType::Associated { index } => self.associated[index as usize],
            MethodType::Primitive { ty } => ty,
        };
        for (method, &slot) in decl.methods.iter().zip(&self.bodies) {
            let function = definitions
                .get(slot as usize)
                .ok_or("missing trait method body")?;
            let mut params = Vec::new();
            let mut arguments = Vec::new();
            let mut types = Vec::new();
            match method.receiver {
                Receiver::Value => {
                    params.push("self".to_owned());
                    arguments.push("self".to_owned());
                    types.push(self.subject);
                }
                Receiver::None => {}
                Receiver::ReadOnly => {
                    return Err(
                        "provider methods require value receivers or associated functions".into(),
                    );
                }
            }
            for (i, ty) in method.parameters.iter().enumerate() {
                let concrete = resolve(*ty);
                types.push(concrete);
                params.push(format!("arg{i}: {}", concrete.spelling()));
                arguments.push(format!("arg{i}"));
            }
            let result = resolve(method.result);
            if function.name.is_some()
                || !function.binders.is_empty()
                || !function.predicates.is_empty()
                || function.parameters.len() != types.len()
                || function.shape(&function.result)? != Shape::Primitive(result)
            {
                return Err("invalid trait implementation signature".into());
            }
            for (parameter, ty) in function.parameters.iter().zip(types) {
                if function.shape(parameter)? != Shape::Primitive(ty) {
                    return Err("trait implementation parameter mismatch".into());
                }
            }
            writeln!(
                code,
                "fun {}({}) {} {{ {}({}) }}",
                method.name,
                params.join(", "),
                result.spelling(),
                function.binding_name(slot),
                arguments.join(", ")
            )
            .unwrap();
        }
        code.push_str("}\n");
        Ok(header)
    }
}
