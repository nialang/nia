// SPDX-License-Identifier: GPL-3.0-or-later
//! Close all declaration tables from the same exported roots. A struct
//! predicate can add a trait whose implementations introduce more helpers.
use super::{
    Bound, MAX_DEFINITIONS, MethodBody, Op, Predicate, Struct, Template, Trait, TraitRef,
    substitution::validate_type_ops,
};

enum Node {
    Function(usize),
    Trait(usize),
    Struct(usize),
}

#[derive(Default)]
struct Work(Vec<Node>);

impl Work {
    fn ty(&mut self, ops: &[Op]) -> Result<(), String> {
        validate_type_ops(ops)?;
        self.0.extend(struct_slots(ops).map(Node::Struct));
        Ok(())
    }

    fn bounds(&mut self, bounds: &[Bound]) -> Result<(), String> {
        for bound in bounds {
            if let TraitRef::Declared { slot } = bound.target {
                self.0.push(Node::Trait(slot as usize));
            }
            for argument in &bound.arguments {
                self.ty(argument)?;
            }
            for binding in &bound.bindings {
                self.ty(&binding.ty)?;
            }
        }
        Ok(())
    }

    fn predicates(&mut self, predicates: &[Predicate]) -> Result<(), String> {
        for predicate in predicates {
            self.ty(&predicate.subject)?;
            self.bounds(&predicate.bounds)?;
        }
        Ok(())
    }

    fn signature(
        &mut self,
        predicates: &[Predicate],
        params: &[Vec<Op>],
        result: &[Op],
    ) -> Result<(), String> {
        self.predicates(predicates)?;
        for param in params {
            self.ty(param)?;
        }
        self.ty(result)
    }

    fn body(&mut self, body: &[Op]) -> Result<(), String> {
        for op in body {
            match op {
                Op::Call { target, .. } => self.0.push(Node::Function(*target as usize)),
                Op::StructType { slot } => self.0.push(Node::Struct(*slot as usize)),
                Op::LibraryCall {
                    parameters, result, ..
                } => self.signature(&[], parameters, result)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn methods(&mut self, methods: &[MethodBody]) -> Result<(), String> {
        for method in methods {
            self.predicates(&method.predicates)?;
            self.body(&method.body)?;
        }
        Ok(())
    }

    fn declaration(&mut self, decl: &Trait) -> Result<(), String> {
        self.predicates(&decl.predicates)?;
        self.bounds(&decl.supertraits)?;
        for method in &decl.methods {
            self.signature(&method.predicates, &method.parameters, &method.result)?;
        }
        self.methods(&decl.defaults)?;
        for implementation in &decl.implementations {
            self.predicates(&implementation.predicates)?;
            self.ty(&implementation.subject)?;
            for ty in implementation
                .arguments
                .iter()
                .chain(&implementation.associated)
            {
                self.ty(ty)?;
            }
            for value in &implementation.associated_values {
                self.0.extend(struct_slots(value).map(Node::Struct));
            }
            self.methods(&implementation.bodies)?;
        }
        Ok(())
    }
}

fn struct_slots(ops: &[Op]) -> impl Iterator<Item = usize> + '_ {
    ops.iter().filter_map(|op| match op {
        Op::StructType { slot } => Some(*slot as usize),
        _ => None,
    })
}

pub(super) fn validate(
    functions: &[Template],
    traits: &[Trait],
    structs: &[Struct],
) -> Result<(), String> {
    if [functions.len(), traits.len(), structs.len()]
        .into_iter()
        .any(|n| n > MAX_DEFINITIONS)
    {
        return Err("too many template declarations".into());
    }
    let mut work = Work::default();
    for (i, f) in functions.iter().enumerate() {
        if f.name.is_some() {
            work.0.push(Node::Function(i));
        }
    }
    let mut visited = vec![false; functions.len()];
    let mut seen_traits = vec![false; traits.len()];
    let mut seen_structs = vec![false; structs.len()];
    while let Some(node) = work.0.pop() {
        let mark = match node {
            Node::Function(i) => visited.get_mut(i).ok_or("unknown template helper")?,
            Node::Trait(i) => seen_traits.get_mut(i).ok_or("unknown template trait")?,
            Node::Struct(i) => seen_structs.get_mut(i).ok_or("unknown template struct")?,
        };
        if std::mem::replace(mark, true) {
            continue;
        }
        match node {
            Node::Function(i) => {
                let f = &functions[i];
                work.signature(&f.predicates, &f.parameters, &f.result)?;
                work.body(&f.body)?;
            }
            Node::Trait(i) => work.declaration(&traits[i])?,
            Node::Struct(i) => {
                work.predicates(&structs[i].predicates)?;
                for field in &structs[i].fields {
                    work.ty(&field.ty)?;
                }
            }
        }
    }
    if visited.contains(&false) || seen_traits.contains(&false) || seen_structs.contains(&false) {
        return Err("unreachable template dependency".into());
    }
    // Trait witnesses may refer back to their owners. Only direct calls and
    // inline field types must each form an acyclic graph.
    acyclic(
        functions,
        |f| {
            f.body.iter().filter_map(|op| match op {
                Op::Call { target, .. } => Some(*target as usize),
                _ => None,
            })
        },
        "recursive template dependency",
    )?;
    acyclic(
        structs,
        |s| s.fields.iter().flat_map(|f| struct_slots(&f.ty)),
        "recursive template struct",
    )
}

fn acyclic<'a, T, I: Iterator<Item = usize>>(
    items: &'a [T],
    edges: impl Fn(&'a T) -> I,
    reason: &str,
) -> Result<(), String> {
    let mut incoming = vec![0usize; items.len()];
    for item in items {
        for next in edges(item) {
            *incoming
                .get_mut(next)
                .ok_or("unknown template dependency")? += 1;
        }
    }
    let mut work = (0..items.len())
        .filter(|&i| incoming[i] == 0)
        .collect::<Vec<_>>();
    while let Some(i) = work.pop() {
        for next in edges(&items[i]) {
            incoming[next] -= 1;
            if incoming[next] == 0 {
                work.push(next);
            }
        }
    }
    if incoming.iter().any(|&n| n != 0) {
        return Err(reason.into());
    }
    Ok(())
}
