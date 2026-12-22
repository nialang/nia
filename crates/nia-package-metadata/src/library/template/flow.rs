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

// A diverging branch contributes no candidate type. Keep it out of
// ordinary operands, including type programs and assignment destinations.
pub(super) struct Branch {
    pub(super) ty: Option<Shape>,
    pub(super) text: String,
}

impl Term {
    pub(super) fn branch(self) -> Result<Branch, String> {
        match self {
            Self::Diverging(text) => Ok(Branch { ty: None, text }),
            other => {
                let (ty, text) = other.into_value()?;
                Ok(Branch { ty: Some(ty), text })
            }
        }
    }
    pub(super) fn joined(ty: Option<Shape>, text: String) -> Self {
        match ty {
            Some(ty) => Self::Value(ty, text),
            None => Self::Diverging(text),
        }
    }
}

pub(super) fn join(left: Option<Shape>, right: Option<Shape>) -> Result<Option<Shape>, String> {
    match (left, right) {
        (Some(a), Some(b)) if a != b => Err("template branch result mismatch".into()),
        (a, b) => Ok(a.or(b)),
    }
}

pub(super) fn conditional(stack: &mut Stack, depth: &mut usize) -> Result<Term, String> {
    let other = pop(stack, depth)?.branch()?;
    let chosen = pop(stack, depth)?.branch()?;
    let condition = condition(pop(stack, depth)?)?;
    Ok(Term::joined(
        join(chosen.ty, other.ty)?,
        format!(
            "(if ({condition}) {{ {} }} else {{ {} }})",
            chosen.text, other.text
        ),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RangeKind {
    Exclusive,
    Inclusive,
    From,
}

impl RangeKind {
    // Bounds belong to the surrounding scope. Only the body sees the item.
    fn header(
        self,
        bind: bool,
        params: usize,
        locals: &mut Vec<Local>,
        stack: &mut Stack,
        depth: &mut usize,
    ) -> Result<String, String> {
        let end = if self == Self::From {
            None
        } else {
            Some(pop(stack, depth)?.into_value()?)
        };
        let (ty, start) = pop(stack, depth)?.into_value()?;
        if !matches!(ty, Shape::Primitive(s) if super::integer(s))
            || end.as_ref().is_some_and(|(other, _)| other != &ty)
        {
            return Err("expected matching integer template range bounds".into());
        }
        let name = if bind {
            let name = super::local_name(params + locals.len());
            locals.push(Local { ty, mutable: false });
            name
        } else {
            "_".into()
        };
        let mut text = format!("for {name} in ({start})..");
        if let Some((_, end)) = end {
            if self == Self::Inclusive {
                text.push('=');
            }
            write!(text, "({end})").unwrap();
        }
        Ok(text)
    }
}

enum BlockKind {
    Plain,
    GuardedLoop(String),
    Loop { has_break: bool },
}

struct Block {
    kind: BlockKind,
    code: String,
    terminated: bool,
    // Once an unconditional transfer has been registered, no later
    // exit can pass through this block unchanged. Earlier paths still
    // keep the loop edges they established before registration.
    overrides_exit: bool,
}

impl Block {
    fn finish(self, value: Option<Branch>) -> Result<(BlockKind, Branch), String> {
        let tail = match (self.terminated, value) {
            (false, Some(tail)) => tail,
            (_, None) if self.terminated || self.overrides_exit => Branch {
                ty: None,
                text: String::new(),
            },
            _ => return Err("missing template block result".into()),
        };
        Ok((
            self.kind,
            Branch {
                ty: tail.ty,
                text: format!("{{ {}{} }}", self.code, tail.text),
            },
        ))
    }
}

enum Region<'a> {
    Block(Block),
    Match(Box<Arms<'a>>),
}

pub(super) struct Frame<'a> {
    region: Region<'a>,
    outer: Stack,
    depth: usize,
    base: usize,
}

impl<'a> Frame<'a> {
    pub(super) fn enter(
        frames: &mut Vec<Self>,
        op: Op,
        scope: &Scope<'a>,
        params: usize,
        locals: &mut Vec<Local>,
        stack: &mut Stack,
    ) -> Result<(), String> {
        let base = locals.len();
        if frames.len() >= 32 {
            return Err("template expression too deep".into());
        }
        let mut depth = 1;
        let region = if let Op::Match { slot } = op {
            let target = pop(stack, &mut depth)?.into_value()?;
            Region::Match(Box::new(Arms::new(scope, slot, target)?))
        } else {
            let kind = match op {
                Op::Block => BlockKind::Plain,
                Op::While => BlockKind::GuardedLoop(format!(
                    "while ({})",
                    condition(pop(stack, &mut depth)?)?
                )),
                Op::ForRange { range, bind } => {
                    BlockKind::GuardedLoop(range.header(bind, params, locals, stack, &mut depth)?)
                }
                Op::Loop => BlockKind::Loop { has_break: false },
                _ => return Err("invalid template scope".into()),
            };
            if !matches!(kind, BlockKind::Plain)
                && (!stack.is_empty()
                    || !matches!(frames.last().map(|f| &f.region), Some(Region::Block(_))))
            {
                return Err("expected template loop at statement boundary".into());
            }
            Region::Block(Block {
                kind,
                code: String::new(),
                terminated: false,
                overrides_exit: false,
            })
        };
        frames.push(Self {
            region,
            outer: std::mem::take(stack),
            depth,
            base,
        });
        Ok(())
    }

    pub(super) fn exit(
        frames: &mut [Self],
        op: Op,
        result: Option<&Shape>,
        stack: &mut Stack,
    ) -> Result<(), String> {
        if matches!(op, Op::Break | Op::Continue) {
            // Only the nearest loop owns the jump. Its condition was
            // decoded before entering the loop body.
            let mut overridden = false;
            let target = frames
                .iter_mut()
                .rev()
                .find_map(|frame| {
                    let Region::Block(block) = &mut frame.region else {
                        return None;
                    };
                    overridden |= block.overrides_exit;
                    match &mut block.kind {
                        BlockKind::Plain => None,
                        other => Some(other),
                    }
                })
                .ok_or("jump outside template loop")?;
            if !overridden && let (Op::Break, BlockKind::Loop { has_break }) = (&op, target) {
                *has_break = true;
            }
        }
        let frame = frames.last_mut().ok_or("exit outside template block")?;
        let Region::Block(block) = &mut frame.region else {
            return Err("exit outside template block".into());
        };
        match op {
            Op::Break => block.code.push_str("break;"),
            Op::Continue => block.code.push_str("continue;"),
            Op::Return => {
                let (ty, text) = pop(stack, &mut frame.depth)?.into_value()?;
                if Some(&ty) != result {
                    return Err("template return type mismatch".into());
                }
                write!(block.code, "return {text};").unwrap();
            }
            _ => return Err("invalid template exit".into()),
        }
        if !stack.is_empty() {
            return Err("unexpected operands at template exit".into());
        }
        block.terminated = true;
        Ok(())
    }

    pub(super) fn terminated(&self) -> bool {
        matches!(&self.region, Region::Block(block) if block.terminated)
    }

    pub(super) fn bind(
        &mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
        params: usize,
        mutable: bool,
    ) -> Result<(), String> {
        let Region::Block(Block { code, .. }) = &mut self.region else {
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
        let Region::Block(Block {
            code,
            overrides_exit,
            ..
        }) = &mut self.region
        else {
            return Err("statement outside template block".into());
        };
        if matches!(op, Op::Defer) {
            let deferred = pop(stack, &mut self.depth)?.branch()?;
            if !stack.is_empty()
                || deferred
                    .ty
                    .as_ref()
                    .is_some_and(|ty| !matches!(ty, Shape::Tuple(fields) if fields.is_empty()))
            {
                return Err("expected one unit or diverging deferred expression".into());
            }
            *overrides_exit |= deferred.ty.is_none();
            write!(code, "defer {}; ", deferred.text).unwrap();
            return Ok(());
        }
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
    ) -> Result<Option<Branch>, String> {
        locals.truncate(self.base);
        match stack.len() {
            0 => Ok(None),
            1 => Ok(Some(pop(stack, &mut self.depth)?.branch()?)),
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

    // A loop belongs to its parent's statement list. No value is pushed
    // onto the parent's operand stack, including for a zero-trip while.
    pub(super) fn end_loop(
        frames: &mut Vec<Self>,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
    ) -> Result<(), String> {
        let mut frame = frames.pop().ok_or("end outside template loop")?;
        let value = frame.close_branch(stack, locals)?;
        let Region::Block(body) = frame.region else {
            return Err("loop terminator inside template match".into());
        };
        let (kind, body) = body.finish(value)?;
        if body
            .ty
            .is_some_and(|ty| !matches!(ty, Shape::Tuple(fields) if fields.is_empty()))
        {
            return Err("expected unit template loop body".into());
        }
        let parent = frames.last_mut().ok_or("missing template loop parent")?;
        let Region::Block(block) = &mut parent.region else {
            return Err("expected template loop in a block".into());
        };
        match kind {
            BlockKind::GuardedLoop(header) => {
                write!(block.code, "{header} {} ", body.text).unwrap()
            }
            BlockKind::Loop { has_break } => {
                write!(block.code, "loop {} ", body.text).unwrap();
                block.terminated = !has_break;
            }
            BlockKind::Plain => return Err("unexpected end of template loop".into()),
        }
        parent.depth = parent.depth.max(frame.depth + 1);
        *stack = frame.outer;
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        stack: &mut Stack,
        locals: &mut Vec<Local>,
        end: Op,
    ) -> Result<(Term, usize), String> {
        let value = self.close_branch(stack, locals)?;
        let term = match (self.region, end) {
            (Region::Block(block), Op::EndBlock) => {
                let (BlockKind::Plain, body) = block.finish(value)? else {
                    return Err("expected template loop terminator".into());
                };
                Term::joined(body.ty, format!("({})", body.text))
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
