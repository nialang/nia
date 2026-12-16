// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct calls retain the callee's own binders and evaluation boundary.
use super::super::library_binding_module_name;
use super::{Binder, Length, MAX_DEFINITIONS, MAX_VALUE_PARTS, Op, Shape, Template, Term, pop};
use std::fmt::Write;

pub fn bindings(
    definitions: &[Template],
    traits: &[super::Trait],
    target: nia_target::TargetConfig,
) -> Result<String, String> {
    if definitions.len() > MAX_DEFINITIONS {
        return Err("too many template definitions".into());
    }
    if traits.len() > MAX_DEFINITIONS {
        return Err("too many trait declarations".into());
    }
    let mut pending = Vec::new();
    let mut seen = vec![false; traits.len()];
    let mut work = Vec::new();
    let mut visited = vec![false; definitions.len()];
    let mut incoming = vec![0usize; definitions.len()];
    let mut external_libraries = std::collections::BTreeSet::new();
    for op in definitions
        .iter()
        .flat_map(|definition| definition.body.iter())
        .chain(
            traits
                .iter()
                .flat_map(|declaration| declaration.bodies())
                .flatten(),
        )
    {
        if let Op::LibraryCall { identity, .. } = op {
            external_libraries.insert(identity.as_str());
        }
    }
    let mut code = String::new();
    for identity in external_libraries {
        writeln!(code, "using {};", library_binding_module_name(identity)).unwrap();
    }
    for (i, d) in definitions.iter().enumerate() {
        if d.name.is_some() {
            work.push(i);
        }
    }
    // Follow both kinds of edges from the public roots. A trait can
    // introduce further bounds and calls from defaults and overrides.
    loop {
        while let Some(i) = work.pop() {
            if std::mem::replace(visited.get_mut(i).ok_or("unknown template helper")?, true) {
                continue;
            }
            pending.extend(references(&definitions[i].predicates));
            for target in targets(&definitions[i].body) {
                *incoming
                    .get_mut(target)
                    .ok_or("unknown template call target")? += 1;
                work.push(target);
            }
        }
        let Some(slot) = pending.pop() else { break };
        let mark = seen.get_mut(slot).ok_or("unknown template trait")?;
        if std::mem::replace(mark, true) {
            continue;
        }
        let decl = &traits[slot];
        pending.extend(references(&decl.predicates));
        pending.extend(
            decl.supertraits
                .iter()
                .filter_map(|bound| match bound.target {
                    super::TraitRef::Declared { slot } => Some(slot as usize),
                    super::TraitRef::Builtin { .. } => None,
                }),
        );
        for implementation in &decl.implementations {
            pending.extend(references(&implementation.predicates));
        }
        for body in decl.bodies() {
            work.extend(targets(body))
        }
    }
    if visited.contains(&false) || seen.contains(&false) {
        return Err("unreachable template dependency".into());
    }
    work.extend((0..definitions.len()).filter(|&i| incoming[i] == 0));
    while let Some(i) = work.pop() {
        for target in targets(&definitions[i].body) {
            incoming[target] -= 1;
            if incoming[target] == 0 {
                work.push(target);
            }
        }
    }
    if incoming.iter().any(|&n| n != 0) {
        return Err("recursive template dependency".into());
    }
    code.push_str(&super::traits::declarations(traits, definitions, target)?);
    for (index, definition) in definitions.iter().enumerate() {
        code.push_str(
            &definition
                .binding(index as u32, definitions, traits, target)
                .map_err(|reason| {
                    format!(
                        "invalid template `{}`: {reason}",
                        definition.binding_name(index as u32)
                    )
                })?,
        );
    }
    Ok(code)
}

fn references(predicates: &[super::Predicate]) -> impl Iterator<Item = usize> + '_ {
    predicates
        .iter()
        .flat_map(|p| &p.bounds)
        .filter_map(|bound| match bound.target {
            super::TraitRef::Declared { slot } => Some(slot as usize),
            super::TraitRef::Builtin { .. } => None,
        })
}

fn targets(body: &[Op]) -> impl Iterator<Item = usize> + '_ {
    body.iter().filter_map(|op| match op {
        Op::Call { target, .. } => Some(*target as usize),
        _ => None,
    })
}

pub fn native_library_calls(
    definitions: &[Template],
    traits: &[super::Trait],
) -> std::collections::BTreeSet<(String, String)> {
    definitions
        .iter()
        .flat_map(|definition| definition.body.iter())
        .chain(
            traits
                .iter()
                .flat_map(|declaration| declaration.bodies())
                .flatten(),
        )
        .filter_map(|op| match op {
            Op::LibraryCall { identity, name, .. } => Some((identity.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

impl Template {
    pub(super) fn binding_name(&self, index: u32) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("nia_query_helper_{index}"))
    }

    pub(super) fn call(
        &self,
        caller: &super::Scope<'_>,
        index: u32,
        [types, constants, values]: [u32; 3],
        caller_constraints: &super::Constraints<'_>,
        stack: &mut Vec<(Term, usize)>,
        depth: &mut usize,
    ) -> Result<Term, String> {
        if self.binders.len() > 64
            || self.parameters.len() > 64
            || values as usize != self.parameters.len()
            || types as usize != self.binders.iter().filter(|b| **b == Binder::Type).count()
            || constants as usize != self.binders.len() - types as usize
        {
            return Err("template call arity mismatch".into());
        }
        let mut args = Vec::new();
        for _ in 0..values {
            args.push(pop(stack, depth)?.into_value()?);
        }
        args.reverse();
        let mut lengths = Vec::new();
        for _ in 0..constants {
            let Term::Const(length) = pop(stack, depth)? else {
                return Err("template call requires a constant".into());
            };
            lengths.push(length);
        }
        let mut shapes = Vec::new();
        for _ in 0..types {
            shapes.push(pop(stack, depth)?.into_type()?);
        }
        let mut substitutions = Vec::new();
        let mut generics = Vec::new();
        for binder in &self.binders {
            let mut ops = Vec::new();
            match binder {
                Binder::Type => {
                    let ty = shapes.pop().ok_or("missing template type")?;
                    ty.append(&mut ops)?;
                    generics.push(ty.spelling());
                }
                Binder::Usize => {
                    let length = lengths.pop().ok_or("missing template constant")?;
                    length.append(&mut ops)?;
                    generics.push(length.spelling());
                }
            }
            substitutions.push(ops);
        }
        let callee = super::Scope::new(&self.binders, caller.target);
        let callee_constraints =
            super::Constraints::decode(&callee, &self.predicates, caller_constraints.traits)?;
        // Splice each binder once. Re-decoding bounds the expanded type and
        // keeps caller binder indices out of the callee's substitution scope.
        let instantiate = |ops: &[Op]| -> Result<Shape, String> {
            callee
                .decode(ops, &[], &callee_constraints, &[])?
                .into_type()?;
            let mut expanded = Vec::new();
            for op in ops {
                match op {
                    Op::Param { index } | Op::Constant { index } => {
                        expanded.extend_from_slice(&substitutions[*index as usize])
                    }
                    _ => expanded.push(op.clone()),
                }
                if expanded.len() > MAX_VALUE_PARTS {
                    return Err("expanded template type too large".into());
                }
            }
            caller
                .decode(&expanded, &[], caller_constraints, &[])?
                .into_type()
        };
        let mut arguments = Vec::new();
        for ((actual, text), formal) in args.into_iter().zip(&self.parameters) {
            if actual != instantiate(formal)? {
                return Err("template call parameter mismatch".into());
            }
            arguments.push(text);
        }
        let generics = if generics.is_empty() {
            String::new()
        } else {
            format!("[{}]", generics.join(", "))
        };
        Ok(Term::Value(
            instantiate(&self.result)?,
            format!(
                "{}{generics}({})",
                self.binding_name(index),
                arguments.join(", ")
            ),
        ))
    }
}

fn push(ops: &mut Vec<Op>, op: Op) -> Result<(), String> {
    if ops.len() >= MAX_VALUE_PARTS {
        return Err("template call operand too large".into());
    }
    ops.push(op);
    Ok(())
}
impl Shape {
    fn append(&self, ops: &mut Vec<Op>) -> Result<(), String> {
        let op = match self {
            Self::SelfType => Op::SelfType,
            Self::Projection {
                slot,
                associated_index,
                subject,
                arguments,
                ..
            } => {
                subject.append(ops)?;
                for argument in arguments {
                    argument.append(ops)?;
                }
                push(
                    ops,
                    Op::Projection {
                        slot: *slot,
                        associated: *associated_index,
                        arguments: arguments.len() as u32,
                    },
                )?;
                return Ok(());
            }
            Self::Param(index) => Op::Param { index: *index },
            Self::Primitive(ty) => Op::Primitive { ty: *ty },
            Self::Tuple(fields) => {
                for field in fields {
                    field.append(ops)?;
                }
                Op::TupleType {
                    fields: fields.len() as u32,
                }
            }
            Self::Array(elem, len) => {
                elem.append(ops)?;
                len.append(ops)?;
                Op::Array
            }
        };
        push(ops, op)
    }
}
impl Length {
    fn append(&self, ops: &mut Vec<Op>) -> Result<(), String> {
        let op = match self {
            Self::Param(index) => Op::Constant { index: *index },
            Self::Literal(value) => Op::Literal { value: *value },
            Self::Layout(query, ty) => {
                ty.append(ops)?;
                Op::Layout {
                    builtin: query.stable_tag(),
                }
            }
            Self::AssociatedConst {
                slot,
                associated,
                subject,
                arguments,
                ..
            } => {
                subject.append(ops)?;
                for argument in arguments {
                    argument.append(ops)?;
                }
                Op::ConstProjection {
                    slot: *slot,
                    associated: *associated,
                    arguments: arguments.len() as u32,
                }
            }
            Self::Binary(op, l, r) => {
                l.append(ops)?;
                r.append(ops)?;
                Op::Binary { op: *op }
            }
        };
        push(ops, op)
    }
}
