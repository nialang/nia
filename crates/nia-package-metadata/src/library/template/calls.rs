// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct calls retain the callee's own binders and evaluation boundary.
use super::{Binder, Length, MAX_DEFINITIONS, MAX_VALUE_PARTS, Op, Shape, Template, Term, pop};

pub fn bindings(definitions: &[Template], traits: &[super::Trait]) -> Result<String, String> {
    if definitions.len() > MAX_DEFINITIONS {
        return Err("too many template definitions".into());
    }
    let mut code = super::traits::declarations(traits, definitions)?;
    // Provider methods are additional roots, independent of which client
    // instantiations will eventually dispatch to them.
    let mut work = Vec::new();
    let mut visited = vec![false; definitions.len()];
    let mut incoming = vec![0usize; definitions.len()];
    for (i, d) in definitions.iter().enumerate() {
        if d.name.is_some() {
            work.push(i);
        }
    }
    work.extend(
        traits
            .iter()
            .flat_map(|t| &t.implementations)
            .flat_map(|i| &i.bodies)
            .map(|&i| i as usize),
    );
    while let Some(i) = work.pop() {
        if std::mem::replace(&mut visited[i], true) {
            continue;
        }
        for target in definitions[i].targets() {
            *incoming
                .get_mut(target)
                .ok_or("unknown template call target")? += 1;
            work.push(target);
        }
    }
    if visited.contains(&false) {
        return Err("unreachable private template".into());
    }
    work.extend((0..definitions.len()).filter(|&i| incoming[i] == 0));
    while let Some(i) = work.pop() {
        for target in definitions[i].targets() {
            incoming[target] -= 1;
            if incoming[target] == 0 {
                work.push(target);
            }
        }
    }
    if incoming.iter().any(|&n| n != 0) {
        return Err("recursive template dependency".into());
    }
    for (index, definition) in definitions.iter().enumerate() {
        code.push_str(
            &definition
                .binding(index as u32, definitions, traits)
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

impl Template {
    fn targets(&self) -> impl Iterator<Item = usize> + '_ {
        self.body.iter().filter_map(|op| match op {
            Op::Call { target, .. } => Some(*target as usize),
            _ => None,
        })
    }

    pub(super) fn binding_name(&self, index: u32) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("nia_query_helper_{index}"))
    }

    pub(super) fn call(
        &self,
        caller: &Template,
        index: u32,
        [types, constants, values]: [u32; 3],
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
        // Splice each binder once. Re-decoding bounds the expanded type and
        // keeps caller binder indices out of the callee's substitution scope.
        let instantiate = |ops: &[Op]| -> Result<Shape, String> {
            self.shape(ops)?;
            let mut expanded = Vec::new();
            for op in ops {
                match op {
                    Op::Param { index } | Op::Constant { index } => {
                        expanded.extend_from_slice(&substitutions[*index as usize])
                    }
                    _ => expanded.push(*op),
                }
                if expanded.len() > MAX_VALUE_PARTS {
                    return Err("expanded template type too large".into());
                }
            }
            caller.shape(&expanded)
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
            Self::Binary(op, l, r) => {
                l.append(ops)?;
                r.append(ops)?;
                Op::Binary { op: *op }
            }
        };
        push(ops, op)
    }
}
