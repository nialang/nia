// SPDX-License-Identifier: GPL-3.0-or-later
//! Relocatable templates. Binder and argument indices are declaration-relative.
//! Postfix records keep decoding flat even for invalid or deeply nested input.
use super::{MAX_VALUE_PARTS, Scalar, identifier, reserved_binding_name};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binder {
    Type,
    Usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TypeOp {
    Param { index: u32 },
    Primitive { ty: Scalar },
    Array { length: u64 },
    BoundArray { index: u32 },
    Tuple { fields: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Argument { index: u32 },
    Constant { index: u32 },
    Tuple { fields: u32 },
    Field { index: u32 },
    Index,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub name: String,
    pub binders: Vec<Binder>,
    pub parameters: Vec<Vec<TypeOp>>,
    pub result: Vec<TypeOp>,
    pub body: Vec<Op>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Atom(String),
    Tuple(Vec<Shape>),
    Array(Box<Shape>, String),
}
impl Shape {
    fn spelling(&self) -> String {
        match self {
            Self::Atom(s) => s.clone(),
            Self::Tuple(fields) => format!(
                "({})",
                fields
                    .iter()
                    .map(Self::spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Array(elem, len) => format!("[{}; {len}]", elem.spelling()),
        }
    }
}

fn take_fields<T>(stack: &mut Vec<T>, fields: u32) -> Result<Vec<T>, String> {
    if fields == 1 || fields > 64 || fields as usize > stack.len() {
        return Err("invalid tuple arity".into());
    }
    Ok(stack.split_off(stack.len() - fields as usize))
}

impl Template {
    fn binder(&self, index: u32, expected: Binder) -> Result<String, String> {
        if self.binders.get(index as usize) != Some(&expected) {
            return Err("invalid generic binder".into());
        }
        Ok(format!("G{index}"))
    }
    fn shape(&self, ops: &[TypeOp]) -> Result<Shape, String> {
        if ops.len() > MAX_VALUE_PARTS {
            return Err("template type too large".into());
        }
        let mut stack: Vec<(Shape, usize)> = Vec::new();
        for op in ops {
            let (shape, depth) = match *op {
                TypeOp::Param { index } => (Shape::Atom(self.binder(index, Binder::Type)?), 1),
                TypeOp::Primitive { ty } => (Shape::Atom(ty.spelling().into()), 1),
                TypeOp::Tuple { fields } => {
                    let items = take_fields(&mut stack, fields)?;
                    let depth = items.iter().map(|(_, d)| *d).max().unwrap_or(0) + 1;
                    (
                        Shape::Tuple(items.into_iter().map(|(s, _)| s).collect()),
                        depth,
                    )
                }
                TypeOp::Array { length } => {
                    let (elem, depth) = stack.pop().ok_or("missing array element")?;
                    (Shape::Array(Box::new(elem), length.to_string()), depth + 1)
                }
                TypeOp::BoundArray { index } => {
                    let (elem, depth) = stack.pop().ok_or("missing array element")?;
                    (
                        Shape::Array(Box::new(elem), self.binder(index, Binder::Usize)?),
                        depth + 1,
                    )
                }
            };
            if depth > 32 {
                return Err("template type too deep".into());
            }
            stack.push((shape, depth));
        }
        if stack.len() != 1 {
            return Err("invalid template type".into());
        }
        Ok(stack.pop().unwrap().0)
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        self.binding().map(drop)
    }

    /// Rebuild only compiler-owned syntax, never text taken from a function body.
    pub fn binding(&self) -> Result<String, String> {
        if !identifier(&self.name)
            || reserved_binding_name(&self.name)
            || !(1..=64).contains(&self.binders.len())
            || self.parameters.len() > 64
            || self.body.len() > MAX_VALUE_PARTS
        {
            return Err("invalid template name, arity or body size".into());
        }
        let generics = self
            .binders
            .iter()
            .enumerate()
            .map(|(i, b)| match b {
                Binder::Type => format!("G{i}"),
                Binder::Usize => format!("G{i}: usize"),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let params = self
            .parameters
            .iter()
            .map(|p| self.shape(p))
            .collect::<Result<Vec<_>, _>>()?;
        let arguments = params
            .iter()
            .enumerate()
            .map(|(i, s)| format!("arg{i}: {}", s.spelling()))
            .collect::<Vec<_>>()
            .join(", ");
        let result = self.shape(&self.result)?;
        let mut stack: Vec<(Shape, String, usize)> = Vec::new();
        let usize_ty = Shape::Atom("usize".into());
        for op in &self.body {
            let (shape, text, depth) = match *op {
                Op::Argument { index } => (
                    params
                        .get(index as usize)
                        .ok_or("missing argument")?
                        .clone(),
                    format!("arg{index}"),
                    1,
                ),
                Op::Constant { index } => (usize_ty.clone(), self.binder(index, Binder::Usize)?, 1),
                Op::Tuple { fields } => {
                    let items = take_fields(&mut stack, fields)?;
                    let depth = items.iter().map(|(_, _, d)| *d).max().unwrap_or(0) + 1;
                    let mut types = Vec::new();
                    let mut values = Vec::new();
                    for (ty, value, _) in items {
                        types.push(ty);
                        values.push(value)
                    }
                    (
                        Shape::Tuple(types),
                        format!("({})", values.join(", ")),
                        depth,
                    )
                }
                Op::Field { index } => {
                    let Some((Shape::Tuple(fields), lhs, d)) = stack.pop() else {
                        return Err("expected tuple".into());
                    };
                    let ty = fields
                        .into_iter()
                        .nth(index as usize)
                        .ok_or("invalid tuple field")?;
                    (ty, format!("({lhs}).{index}"), d + 1)
                }
                Op::Index => {
                    let (index_ty, index, id) = stack.pop().ok_or("missing index")?;
                    let Some((Shape::Array(elem, _), lhs, d)) = stack.pop() else {
                        return Err("expected array".into());
                    };
                    if index_ty != usize_ty {
                        return Err("expected usize index".into());
                    }
                    (*elem, format!("({lhs})[{index}]"), d.max(id) + 1)
                }
            };
            if depth > 32 {
                return Err("template body too deep".into());
            }
            stack.push((shape, text, depth));
        }
        let [(ty, body, _)] = stack.as_slice() else {
            return Err("invalid template expression".into());
        };
        if ty != &result {
            return Err("template result type mismatch".into());
        }
        Ok(format!(
            "pub fun {}[{generics}]({arguments}) {} {{ {body} }}\n",
            self.name,
            result.spelling()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Template {
        let param = vec![TypeOp::Param { index: 0 }];
        Template {
            name: "identity".into(),
            binders: vec![Binder::Type],
            parameters: vec![param.clone()],
            result: param,
            body: vec![Op::Argument { index: 0 }],
        }
    }

    #[test]
    fn malformed_template_records_fail_before_binding() {
        let valid = identity();
        let text = toml::to_string(&valid).unwrap();
        let decoded: Template = toml::from_str(&text).unwrap();
        assert_eq!(decoded, valid);
        decoded.validate().unwrap();
        let arg = Op::Argument { index: 0 };
        for body in [
            vec![],
            vec![arg, arg],
            vec![Op::Argument { index: 1 }],
            vec![Op::Constant { index: 0 }],
            vec![arg, Op::Field { index: 0 }],
            vec![arg, arg, Op::Index],
            vec![arg, Op::Tuple { fields: 2 }],
            vec![arg; MAX_VALUE_PARTS + 1],
        ] {
            assert!(
                Template {
                    body,
                    ..valid.clone()
                }
                .validate()
                .is_err()
            );
        }
        for result in [
            vec![TypeOp::Param { index: 1 }],
            vec![TypeOp::Primitive { ty: Scalar::Usize }],
            vec![TypeOp::Tuple { fields: 1 }],
            vec![TypeOp::Array { length: 4 }],
            vec![TypeOp::Param { index: 0 }, TypeOp::BoundArray { index: 0 }],
        ] {
            assert!(
                Template {
                    result,
                    ..valid.clone()
                }
                .validate()
                .is_err()
            );
        }
        let mut deep = identity();
        deep.result.extend([TypeOp::Array { length: 1 }; 32]);
        deep.parameters[0] = deep.result.clone();
        assert!(deep.validate().is_err());
    }
}
