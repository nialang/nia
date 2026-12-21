// SPDX-License-Identifier: GPL-3.0-or-later
//! A replacement already belongs to the caller. Splice it exactly once,
//! then let the caller decode the combined type and check its depth.
use super::{Argument, Length, MAX_VALUE_PARTS, Op, Shape, bounds::Constraint};

/// Trait binders form a declaration-order prefix. The remaining indices belong
/// to the function or method and preserve type/constant interleaving.
pub(super) struct Substitution<'a> {
    pub(super) owner: Option<&'a Constraint>,
    pub(super) arguments: &'a [Argument],
}

impl Substitution<'_> {
    pub(super) fn instantiate_type(
        &self,
        scope: &super::Scope<'_>,
        ops: &[Op],
        constraints: &super::Constraints<'_>,
    ) -> Result<Shape, String> {
        // Never dispatch from a signature. An untrusted record could otherwise
        // recursively instantiate the very method currently being validated.
        validate_type_ops(ops)?;
        scope
            .decode(&self.expand(ops)?, &[], constraints, &[])?
            .into_type()
    }

    pub(super) fn expand(&self, ops: &[Op]) -> Result<Vec<Op>, String> {
        let mut result = Vec::new();
        let prefix = self
            .owner
            .map_or(&[][..], |owner| owner.arguments.as_slice());
        for op in ops {
            match op {
                Op::SelfType => self
                    .owner
                    .ok_or("Self outside method")?
                    .subject
                    .append(&mut result)?,
                Op::Param { index } | Op::Constant { index } => {
                    let index = *index as usize;
                    let ty = matches!(op, Op::Param { .. });
                    let argument = if index < prefix.len() {
                        &prefix[index]
                    } else {
                        self.arguments
                            .get(index - prefix.len())
                            .ok_or("invalid generic binder")?
                    };
                    if ty != matches!(argument, Argument::Type(_)) {
                        return Err("invalid generic binder".into());
                    }
                    argument.append(&mut result)?;
                }
                _ => push(&mut result, op.clone())?,
            }
        }
        Ok(result)
    }
}

impl Op {
    pub(super) fn is_type_operand(&self) -> bool {
        matches!(
            self,
            Op::Param { .. }
                | Op::SelfType
                | Op::Constant { .. }
                | Op::Literal { .. }
                | Op::Primitive { .. }
                | Op::Array
                | Op::NominalType { .. }
                | Op::TupleType { .. }
                | Op::Layout { .. }
                | Op::Binary { .. }
                | Op::Projection { .. }
                | Op::ConstProjection { .. }
        )
    }
}

pub(super) fn validate_type_ops(ops: &[Op]) -> Result<(), String> {
    if ops.len() > MAX_VALUE_PARTS || !ops.iter().all(Op::is_type_operand) {
        return Err("invalid template type operation".into());
    }
    Ok(())
}

fn push(ops: &mut Vec<Op>, op: Op) -> Result<(), String> {
    if ops.len() >= MAX_VALUE_PARTS {
        return Err("expanded template type too large".into());
    }
    ops.push(op);
    Ok(())
}

impl Argument {
    fn append(&self, ops: &mut Vec<Op>) -> Result<(), String> {
        match self {
            Self::Type(ty) => ty.append(ops),
            Self::Const(n) => n.append(ops),
        }
    }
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
            Self::Nominal {
                slot, arguments, ..
            } => {
                for argument in arguments {
                    argument.append(ops)?;
                }
                Op::NominalType { slot: *slot }
            }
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
