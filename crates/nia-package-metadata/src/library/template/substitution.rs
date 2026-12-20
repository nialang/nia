// SPDX-License-Identifier: GPL-3.0-or-later
//! A replacement already belongs to the caller. Splice it exactly once,
//! then let the caller decode the combined type and check its depth.
use super::{Length, MAX_VALUE_PARTS, Op, Shape, Term, bounds::Constraint};

pub(super) enum Substitution<'a> {
    Call(&'a [Term]),
    Trait(&'a Constraint),
}

impl Substitution<'_> {
    pub(super) fn expand(&self, ops: &[Op]) -> Result<Vec<Op>, String> {
        let mut result = Vec::new();
        for op in ops {
            match (self, op) {
                (Self::Trait(owner), Op::SelfType) => owner.subject.append(&mut result)?,
                (Self::Trait(owner), Op::Param { index }) => owner
                    .arguments
                    .get(*index as usize)
                    .ok_or("invalid trait parameter")?
                    .append(&mut result)?,
                // Trait parameters are type-only. An implementation's const
                // binder may occur in a replacement, never in the declaration.
                (Self::Trait(_), Op::Constant { .. }) => {
                    return Err("invalid trait constant binder".into());
                }
                (Self::Call(args), Op::Param { index }) => {
                    let Some(Term::Type(ty)) = args.get(*index as usize) else {
                        return Err("invalid template type argument".into());
                    };
                    ty.append(&mut result)?;
                }
                (Self::Call(args), Op::Constant { index }) => {
                    let Some(Term::Const(length)) = args.get(*index as usize) else {
                        return Err("invalid template constant argument".into());
                    };
                    length.append(&mut result)?;
                }
                _ => push(&mut result, op.clone())?,
            }
        }
        Ok(result)
    }
}

fn push(ops: &mut Vec<Op>, op: Op) -> Result<(), String> {
    if ops.len() >= MAX_VALUE_PARTS {
        return Err("expanded template type too large".into());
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
