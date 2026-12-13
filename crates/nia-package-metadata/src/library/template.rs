// SPDX-License-Identifier: GPL-3.0-or-later
//! Relocatable templates. Binder and argument indices are declaration-relative.
//! Postfix records keep decoding flat even for invalid or deeply nested input.
mod bounds;
use super::{MAX_VALUE_PARTS, Scalar, identifier, reserved_binding_name};
use bounds::Constraints;
pub use bounds::{Binding, Bound, Predicate};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binder {
    Type,
    Usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arithmetic {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl Arithmetic {
    fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Param { index: u32 },
    Primitive { ty: Scalar },
    Array,
    TupleType { fields: u32 },
    Constant { index: u32 },
    Literal { value: u64 },
    Layout { builtin: u32 },
    Binary { op: Arithmetic },
    Argument { index: u32 },
    Tuple { fields: u32 },
    Field { index: u32 },
    Index,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub name: String,
    pub binders: Vec<Binder>,
    pub predicates: Vec<Predicate>,
    pub parameters: Vec<Vec<Op>>,
    pub result: Vec<Op>,
    pub body: Vec<Op>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Param(u32),
    Primitive(Scalar),
    Tuple(Vec<Shape>),
    Array(Box<Shape>, Length),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Length {
    Param(u32),
    Literal(u64),
    Layout(nia_ids::LayoutBuiltin, Box<Shape>),
    Binary(Arithmetic, Box<Length>, Box<Length>),
}

impl Length {
    fn spelling(&self) -> String {
        match self {
            Self::Param(i) => format!("G{i}"),
            Self::Literal(n) => format!("{n}usize"),
            Self::Layout(query, ty) => {
                format!("std::builtin::{}[{}]()", query.name(), ty.spelling())
            }
            Self::Binary(op, lhs, rhs) => {
                format!("({} {} {})", lhs.spelling(), op.symbol(), rhs.spelling())
            }
        }
    }
}

impl Shape {
    const USIZE: Self = Self::Primitive(Scalar::Usize);

    fn spelling(&self) -> String {
        match self {
            Self::Param(i) => format!("G{i}"),
            Self::Primitive(s) => s.spelling().into(),
            Self::Tuple(fields) => format!(
                "({})",
                fields
                    .iter()
                    .map(Self::spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Array(elem, len) => format!("[{}; {}]", elem.spelling(), len.spelling()),
        }
    }
}

// A symbolic usize may be used as a value, but even a usize argument
// cannot flow back into a type through an array length.
enum Term {
    Type(Shape),
    Const(Length),
    Value(Shape, String),
}

impl Term {
    fn into_type(self) -> Result<Shape, String> {
        match self {
            Self::Type(ty) => Ok(ty),
            _ => Err("expected template type".into()),
        }
    }

    fn into_value(self) -> Result<(Shape, String), String> {
        match self {
            Self::Const(n) => Ok((Shape::USIZE, n.spelling())),
            Self::Value(ty, text) => Ok((ty, text)),
            Self::Type(_) => Err("expected template value".into()),
        }
    }

    fn usize_value(self) -> Result<String, String> {
        let (ty, value) = self.into_value()?;
        if ty != Shape::USIZE {
            return Err("expected usize operand".into());
        }
        Ok(value)
    }

    fn binary(
        op: Arithmetic,
        lhs: Self,
        rhs: Self,
        constraints: &Constraints,
    ) -> Result<Self, String> {
        match (lhs, rhs) {
            (Self::Const(l), Self::Const(r)) => {
                Ok(Self::Const(Length::Binary(op, Box::new(l), Box::new(r))))
            }
            (l, r) => {
                let (lhs, left) = l.into_value()?;
                let (rhs, right) = r.into_value()?;
                let result = if lhs == Shape::USIZE && rhs == Shape::USIZE {
                    Shape::USIZE
                } else {
                    constraints.arithmetic(op, &lhs, &rhs)?
                };
                Ok(Self::Value(
                    result,
                    format!("({left} {} {right})", op.symbol()),
                ))
            }
        }
    }
}

fn pop(stack: &mut Vec<(Term, usize)>, depth: &mut usize) -> Result<Term, String> {
    let (term, child) = stack.pop().ok_or("missing template operand")?;
    *depth = (*depth).max(child + 1);
    Ok(term)
}

impl Template {
    fn binder(&self, index: u32, expected: Binder) -> Result<u32, String> {
        if self.binders.get(index as usize) != Some(&expected) {
            return Err("invalid generic binder".into());
        }
        Ok(index)
    }

    fn decode(
        &self,
        ops: &[Op],
        params: &[Shape],
        constraints: &Constraints,
    ) -> Result<Term, String> {
        if ops.len() > MAX_VALUE_PARTS {
            return Err("template expression too large".into());
        }
        let mut stack = Vec::new();
        for &op in ops {
            let mut depth = 1;
            let term = match op {
                Op::Param { index } => Term::Type(Shape::Param(self.binder(index, Binder::Type)?)),
                Op::Primitive { ty } => Term::Type(Shape::Primitive(ty)),
                Op::Constant { index } => {
                    Term::Const(Length::Param(self.binder(index, Binder::Usize)?))
                }
                Op::Literal { value } => Term::Const(Length::Literal(value)),
                Op::Array => {
                    let Term::Const(len) = pop(&mut stack, &mut depth)? else {
                        return Err("expected constant array length".into());
                    };
                    let elem = pop(&mut stack, &mut depth)?.into_type()?;
                    Term::Type(Shape::Array(Box::new(elem), len))
                }
                Op::Layout { builtin } => {
                    let query = nia_ids::LayoutBuiltin::from_stable_tag(builtin)
                        .ok_or("invalid layout builtin")?;
                    let ty = pop(&mut stack, &mut depth)?.into_type()?;
                    Term::Const(Length::Layout(query, Box::new(ty)))
                }
                Op::Binary { op } => {
                    let rhs = pop(&mut stack, &mut depth)?;
                    let lhs = pop(&mut stack, &mut depth)?;
                    Term::binary(op, lhs, rhs, constraints)?
                }
                Op::Argument { index } => Term::Value(
                    params
                        .get(index as usize)
                        .ok_or("missing argument")?
                        .clone(),
                    format!("arg{index}"),
                ),
                Op::TupleType { fields } | Op::Tuple { fields } => {
                    if fields == 1 || fields > 64 || fields as usize > stack.len() {
                        return Err("invalid tuple arity".into());
                    }
                    let mut types = Vec::new();
                    let mut values = Vec::new();
                    for (term, child) in stack.drain(stack.len() - fields as usize..) {
                        depth = depth.max(child + 1);
                        if matches!(op, Op::TupleType { .. }) {
                            types.push(term.into_type()?);
                        } else {
                            let (ty, value) = term.into_value()?;
                            types.push(ty);
                            values.push(value);
                        }
                    }
                    let ty = Shape::Tuple(types);
                    if matches!(op, Op::TupleType { .. }) {
                        Term::Type(ty)
                    } else {
                        Term::Value(ty, format!("({})", values.join(", ")))
                    }
                }
                Op::Field { index } => {
                    let (Shape::Tuple(fields), lhs) = pop(&mut stack, &mut depth)?.into_value()?
                    else {
                        return Err("expected tuple".into());
                    };
                    let ty = fields
                        .into_iter()
                        .nth(index as usize)
                        .ok_or("invalid tuple field")?;
                    Term::Value(ty, format!("({lhs}).{index}"))
                }
                Op::Index => {
                    let index = pop(&mut stack, &mut depth)?.usize_value()?;
                    let (Shape::Array(elem, _), lhs) = pop(&mut stack, &mut depth)?.into_value()?
                    else {
                        return Err("expected array".into());
                    };
                    Term::Value(*elem, format!("({lhs})[{index}]"))
                }
            };
            if depth > 32 {
                return Err("template expression too deep".into());
            }
            stack.push((term, depth));
        }
        if stack.len() != 1 {
            return Err("invalid template expression".into());
        }
        Ok(stack.pop().unwrap().0)
    }

    fn shape(&self, ops: &[Op]) -> Result<Shape, String> {
        self.decode(ops, &[], &Constraints::default())?.into_type()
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
            || self.predicates.len() > 64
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
        let constraints = Constraints::decode(self)?;
        let bounds = &constraints.clauses;
        let clause = if bounds.is_empty() {
            String::new()
        } else {
            format!(" where {}", bounds.join(", "))
        };
        let (ty, body) = self
            .decode(&self.body, &params, &constraints)?
            .into_value()?;
        if ty != result {
            return Err("template result type mismatch".into());
        }
        Ok(format!(
            "pub fun {}[{generics}]({arguments}) {}{clause} {{ {body} }}\n",
            self.name,
            result.spelling()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Template {
        let param = vec![Op::Param { index: 0 }];
        Template {
            name: "identity".into(),
            binders: vec![Binder::Type],
            predicates: vec![],
            parameters: vec![param.clone()],
            result: param,
            body: vec![Op::Argument { index: 0 }],
        }
    }

    #[test]
    fn layout_operands_remain_typed_and_ordered() {
        let param = Op::Param { index: 0 };
        let size = Op::Layout {
            builtin: nia_ids::LayoutBuiltin::Size.stable_tag(),
        };
        let one = Op::Literal { value: 1 };
        let sub = Op::Binary {
            op: Arithmetic::Sub,
        };
        let array = vec![param, param, size, one, sub, Op::Array];
        let mut template = Template {
            predicates: vec![Predicate {
                subject: vec![param],
                bounds: vec![Bound {
                    trait_tag: nia_ids::BuiltinTrait::Sized.stable_tag(),
                    arguments: vec![],
                    bindings: vec![],
                }],
            }],
            parameters: vec![array.clone()],
            result: array,
            ..identity()
        };
        let decoded: Template = toml::from_str(&toml::to_string(&template).unwrap()).unwrap();
        assert_eq!(decoded, template);
        decoded.validate().unwrap();
        template.result = vec![param, one, param, size, sub, Op::Array];
        assert_eq!(
            template.validate().unwrap_err(),
            "template result type mismatch"
        );
        template.result = template.parameters[0].clone();
        template.predicates[0].subject.push(size);
        assert!(template.validate().is_err());
    }

    #[test]
    fn layout_records_reject_wrong_operands_and_runtime_lengths() {
        let ty = Op::Primitive { ty: Scalar::Usize };
        let arg = Op::Argument { index: 0 };
        let n = Op::Literal { value: 1 };
        let size = Op::Layout {
            builtin: nia_ids::LayoutBuiltin::Size.stable_tag(),
        };
        for body in [
            vec![n, size],
            vec![arg, size],
            vec![ty, Op::Layout { builtin: u32::MAX }],
            vec![ty, arg, Op::Array, size],
            vec![
                ty,
                n,
                Op::Binary {
                    op: Arithmetic::Add,
                },
            ],
            vec![ty, ty, Op::Array, size],
            vec![ty, n, Op::Array],
        ] {
            assert!(
                Template {
                    parameters: vec![vec![ty]],
                    result: vec![ty],
                    body,
                    ..identity()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn arithmetic_checks_the_operand_order_and_associated_output() {
        let param = |index| vec![Op::Param { index }];
        let mut template = Template {
            binders: vec![Binder::Type; 3],
            predicates: vec![Predicate {
                subject: param(0),
                bounds: vec![Bound {
                    trait_tag: nia_ids::BuiltinTrait::Sub.stable_tag(),
                    arguments: vec![param(1)],
                    bindings: vec![Binding {
                        name: "Output".into(),
                        ty: param(2),
                    }],
                }],
            }],
            parameters: vec![param(0), param(1)],
            result: param(2),
            body: vec![
                Op::Argument { index: 0 },
                Op::Argument { index: 1 },
                Op::Binary {
                    op: Arithmetic::Sub,
                },
            ],
            ..identity()
        };
        let decoded: Template = toml::from_str(&toml::to_string(&template).unwrap()).unwrap();
        assert_eq!(decoded, template);
        template.validate().unwrap();
        template.body.swap(0, 1);
        assert!(template.validate().is_err());
        template.body.swap(0, 1);
        template.result = param(0);
        assert!(template.validate().is_err());
        template.result = param(2);
        let valid = template.predicates[0].bounds[0].clone();
        for invalid in [
            Bound {
                trait_tag: u32::MAX,
                ..valid.clone()
            },
            Bound {
                trait_tag: nia_ids::BuiltinTrait::Add.stable_tag(),
                ..valid.clone()
            },
            Bound {
                arguments: vec![],
                ..valid.clone()
            },
            Bound {
                bindings: vec![],
                ..valid.clone()
            },
            Bound {
                bindings: vec![Binding {
                    name: "Item".into(),
                    ty: param(2),
                }],
                ..valid.clone()
            },
            Bound {
                bindings: vec![Binding {
                    name: "Output".into(),
                    ty: param(3),
                }],
                ..valid.clone()
            },
        ] {
            template.predicates[0].bounds = vec![invalid];
            assert!(template.validate().is_err());
        }
        template.predicates[0].bounds = vec![valid.clone(), valid];
        assert!(template.validate().is_err());
        template.predicates[0].bounds.clear();
        assert!(template.validate().is_err());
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
            vec![Op::Param { index: 1 }],
            vec![Op::Primitive { ty: Scalar::Usize }],
            vec![Op::Tuple { fields: 1 }],
            vec![Op::Array],
            vec![Op::Param { index: 0 }, Op::Constant { index: 0 }, Op::Array],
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
        for _ in 0..32 {
            deep.result.extend([Op::Literal { value: 1 }, Op::Array]);
        }
        deep.parameters[0] = deep.result.clone();
        assert!(deep.validate().is_err());
    }
}
