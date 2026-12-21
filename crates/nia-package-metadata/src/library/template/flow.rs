// SPDX-License-Identifier: GPL-3.0-or-later
//! Lexical scopes share one operand boundary and a locally extended
//! argument prefix. The reader builds expressions without evaluating them.
use super::{Constraints, Op, Pattern, Scalar, Scope, Shape, Term, matches::Arms, pop};
use nia_ids::BuiltinTrait;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[cfg(test)]
mod tests;

type Stack = Vec<(Term, usize)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Comparison {
    pub(super) fn compare(
        self,
        (lhs, left): (Shape, String),
        (rhs, right): (Shape, String),
        context: super::Context<'_>,
        constraints: &Constraints<'_>,
    ) -> Result<Term, String> {
        let (symbol, required) = match self {
            Self::Eq => ("==", BuiltinTrait::Eq),
            Self::Ne => ("!=", BuiltinTrait::Eq),
            Self::Lt => ("<", BuiltinTrait::Ord),
            Self::Le => ("<=", BuiltinTrait::Ord),
            Self::Gt => (">", BuiltinTrait::Ord),
            Self::Ge => (">=", BuiltinTrait::Ord),
        };
        // Match the intrinsic scalar and fieldless enum cases in nia-trait-solve.
        let intrinsic = lhs == rhs
            && match &lhs {
                Shape::Primitive(Scalar::Bool) => required == BuiltinTrait::Eq,
                Shape::Primitive(_) => true,
                Shape::Nominal { slot, .. } if required == BuiltinTrait::Eq => {
                    matches!(
                        &context.declaration(*slot)?.kind,
                        super::NominalKind::Enum { variants, .. }
                            if variants.iter().all(|v| v.types.is_empty())
                    )
                }
                _ => false,
            };
        if !intrinsic {
            constraints.operator(required, &lhs, Some(&rhs))?;
        }
        Ok(Term::Value(
            Shape::Primitive(Scalar::Bool),
            format!("({left} {symbol} {right})"),
        ))
    }
}

pub(super) fn condition(term: Term) -> Result<String, String> {
    let (ty, text) = term.into_value()?;
    if ty != Shape::Primitive(Scalar::Bool) {
        return Err("expected a boolean template condition".into());
    }
    Ok(text)
}

pub(super) fn conditional(stack: &mut Stack, depth: &mut usize) -> Result<Term, String> {
    let (other_ty, other) = pop(stack, depth)?.into_value()?;
    let (ty, chosen) = pop(stack, depth)?.into_value()?;
    let condition = condition(pop(stack, depth)?)?;
    if ty != other_ty {
        return Err("template if branch result mismatch".into());
    }
    Ok(Term::Value(
        ty,
        format!("(if ({condition}) {{ {chosen} }} else {{ {other} }})"),
    ))
}

pub(super) struct Local {
    pub(super) ty: Shape,
    pub(super) mutable: bool,
}

impl Local {
    pub(super) fn read(&self, index: usize) -> Term {
        let name = super::local_name(index);
        if self.mutable {
            Term::Writable(self.ty.clone(), name)
        } else {
            Term::Value(self.ty.clone(), name)
        }
    }
}

pub(super) enum Region<'a> {
    Block(String),
    Match(Box<Arms<'a>>),
}

pub(super) struct Frame<'a> {
    region: Region<'a>,
    outer: Stack,
    depth: usize,
    base: usize,
}

impl<'a> Frame<'a> {
    pub(super) fn open(region: Region<'a>, depth: usize, base: usize, stack: &mut Stack) -> Self {
        Self {
            region,
            outer: std::mem::take(stack),
            depth,
            base,
        }
    }

    pub(super) fn bind(
        &mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
        params: usize,
        mutable: bool,
    ) -> Result<(), String> {
        let Region::Block(code) = &mut self.region else {
            return Err("binding outside template block".into());
        };
        let (actual, value) = pop(stack, &mut self.depth)?.into_value()?;
        let ty = pop(stack, &mut self.depth)?.into_type()?;
        if !stack.is_empty() || ty != actual {
            return Err("invalid template binding initializer".into());
        }
        let name = super::local_name(params + locals.len());
        let modifier = if mutable { "mut " } else { "" };
        write!(code, "let {modifier}{name}: {} = {value}; ", ty.spelling()).unwrap();
        locals.push(Local { ty, mutable });
        Ok(())
    }

    pub(super) fn statement(
        &mut self,
        op: Op,
        stack: &mut Stack,
        constraints: &Constraints<'_>,
    ) -> Result<(), String> {
        let Region::Block(code) = &mut self.region else {
            return Err("statement outside template block".into());
        };
        let (rhs, value) = pop(stack, &mut self.depth)?.into_value()?;
        match op {
            Op::Assign | Op::CompoundAssign { .. } => {
                let (lhs, place) = pop(stack, &mut self.depth)?.into_writable()?;
                let (output, symbol) = if let Op::CompoundAssign { op } = op {
                    (constraints.arithmetic(op, &lhs, &rhs)?, op.symbol())
                } else {
                    (rhs, "")
                };
                if lhs != output {
                    return Err("template assignment type mismatch".into());
                }
                write!(code, "{place} {symbol}= {value}; ").unwrap();
            }
            Op::Discard => write!(code, "_ = {value}; ").unwrap(),
            Op::Statement if matches!(rhs, Shape::Tuple(fields) if fields.is_empty()) => {
                write!(code, "{value}; ").unwrap()
            }
            _ => return Err("expected a unit template statement".into()),
        }
        if !stack.is_empty() {
            return Err("unexpected template statement operands".into());
        }
        Ok(())
    }

    fn close_branch(
        &mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
    ) -> Result<Option<(Shape, String)>, String> {
        locals.truncate(self.base);
        match stack.len() {
            0 => Ok(None),
            1 => Ok(Some(pop(stack, &mut self.depth)?.into_value()?)),
            _ => Err("unexpected template scope operands".into()),
        }
    }

    pub(super) fn arm(
        &mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
        params: usize,
        pattern: &Pattern,
        scope: &Scope<'_>,
        constraints: &Constraints<'_>,
    ) -> Result<(), String> {
        let value = self.close_branch(stack, locals)?;
        let Region::Match(arms) = &mut self.region else {
            return Err("arm outside template match".into());
        };
        arms.close_arm(value)?;
        arms.arm(locals, params, pattern, scope, constraints)
    }

    pub(super) fn finish(
        mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
        end: Op,
    ) -> Result<(Term, usize), String> {
        let value = self.close_branch(stack, locals)?;
        let term = match (self.region, end) {
            (Region::Block(code), Op::EndBlock) => {
                let (ty, tail) = value.ok_or("missing template block result")?;
                Term::Value(ty, format!("({{ {code}{tail} }})"))
            }
            (Region::Match(mut arms), Op::EndMatch) => {
                arms.close_arm(value)?;
                arms.finish()?
            }
            _ => return Err("mismatched template scope terminator".into()),
        };
        *stack = self.outer;
        Ok((term, self.depth))
    }
}
