// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct calls retain the callee's own binders and evaluation boundary.
use super::super::library_binding_module_name;
use super::{Argument, Binder, Op, Shape, Substitution, Template, Term, pop};
use std::fmt::Write;

pub fn bindings(
    definitions: &[Template],
    traits: &[super::Trait],
    nominals: &[super::Nominal],
    target: nia_target::TargetConfig,
) -> Result<String, String> {
    super::graph::validate(definitions, traits, nominals)?;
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
    let context = super::Context { target, nominals };
    code.push_str(&context.declarations(traits)?);
    code.push_str(&super::traits::declarations(traits, definitions, context)?);
    for (index, definition) in definitions.iter().enumerate() {
        code.push_str(
            &definition
                .binding(index as u32, definitions, traits, context)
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
        if self.parameters.len() > 64 || values as usize != self.parameters.len() {
            return Err("template call arity mismatch".into());
        }
        let mut args = Vec::new();
        for _ in 0..values {
            args.push(pop(stack, depth)?.into_value()?);
        }
        args.reverse();
        let (substitutions, generics) =
            generic_arguments(&self.binders, types, constants, stack, depth)?;
        let callee = super::Scope::new(&self.binders, caller.context);
        let callee_constraints =
            super::Constraints::decode(&callee, &self.predicates, caller_constraints.traits)?;
        // Splice each binder once. Re-decoding bounds the expanded type and
        // keeps caller binder indices out of the callee's substitution scope.
        let instantiate = |ops: &[Op]| -> Result<Shape, String> {
            callee
                .decode(ops, &[], &callee_constraints, &[])?
                .into_type()?;
            let expanded = Substitution {
                owner: None,
                arguments: &substitutions,
            }
            .expand(ops)?;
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

// Typed calls group type arguments before constants. Restore the declaration
// order only after validating both counts, before reading any generic operand.
pub(super) fn generic_arguments(
    binders: &[Binder],
    types: u32,
    constants: u32,
    stack: &mut Vec<(Term, usize)>,
    depth: &mut usize,
) -> Result<(Vec<Argument>, String), String> {
    if binders.len() > 64
        || types as usize != binders.iter().filter(|b| **b == Binder::Type).count()
        || constants as usize != binders.len() - types as usize
    {
        return Err("template call arity mismatch".into());
    }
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
    for binder in binders {
        substitutions.push(match binder {
            Binder::Type => Argument::Type(shapes.pop().ok_or("missing template type")?),
            Binder::Usize => Argument::Const(lengths.pop().ok_or("missing template constant")?),
        });
    }
    let generics = super::generic_suffix(&substitutions);
    Ok((substitutions, generics))
}
