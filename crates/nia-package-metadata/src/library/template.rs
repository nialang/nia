// SPDX-License-Identifier: GPL-3.0-or-later
//! Relocatable templates. Binder and argument indices are declaration-relative.
//! Postfix records keep decoding flat even for invalid or deeply nested input.
mod bounds;
mod calls;
mod flow;
pub use flow::{Comparison, RangeKind};
mod graph;
mod matches;
mod nominals;
mod substitution;
use nominals::Context;
pub use nominals::{Nominal, NominalKind, StructField, Variant};
mod traits;
pub use calls::{bindings, native_library_calls};
use substitution::Substitution;
pub use traits::{
    AssociatedValue, Implementation, MemberType, Method, MethodBody, Receiver, Trait, TraitRef,
};
pub const MAX_DEFINITIONS: usize = 256;
use super::{MAX_VALUE_PARTS, Scalar, identifier, reserved_binding_name};
use bounds::Constraints;
pub use bounds::{Binding, Bound, Predicate};
#[cfg(test)]
use nia_target::TargetConfig;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Pattern {
    Wildcard {},
    Variant { index: u32, bindings: Vec<bool> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Integer {
        ty: Scalar,
        negative: bool,
        high: u64,
        low: u64,
    },
    Bool {
        value: bool,
    },
    Char {
        value: u32,
    },
    Float {
        ty: Scalar,
        bits: u64,
    },
    SelfType,
    Param {
        index: u32,
    },
    Projection {
        slot: u32,
        associated: u32,
        arguments: u32,
    },
    ConstProjection {
        slot: u32,
        associated: u32,
        arguments: u32,
    },
    Primitive {
        ty: Scalar,
    },
    Array,
    TupleType {
        fields: u32,
    },
    Constant {
        index: u32,
    },
    Literal {
        value: u64,
    },
    Layout {
        builtin: u32,
    },
    Binary {
        op: Arithmetic,
    },
    Argument {
        index: u32,
    },
    Tuple {
        fields: u32,
    },
    NominalType {
        slot: u32,
    },
    Compare {
        op: Comparison,
    },
    And,
    Or,
    Not,
    IfElse,
    Block,
    Let {
        mutable: bool,
    },
    Assign,
    CompoundAssign {
        op: Arithmetic,
    },
    Statement,
    Discard,
    Defer,
    EndBlock,
    While,
    ForRange {
        range: RangeKind,
        bind: bool,
    },
    Loop,
    EndLoop,
    Break,
    Continue,
    Return,
    Match {
        slot: u32,
    },
    Arm {
        pattern: Pattern,
    },
    EndMatch,
    EnumCast {
        slot: u32,
        ty: Scalar,
    },
    EnumVariant {
        slot: u32,
        variant: u32,
    },
    StructLiteral {
        slot: u32,
        fields: Vec<u32>,
    },
    StructField {
        slot: u32,
        index: u32,
    },
    TupleField {
        index: u32,
    },
    Index,
    Dispatch {
        slot: u32,
        method: u32,
        types: u32,
        constants: u32,
        values: u32,
    },
    Call {
        target: u32,
        types: u32,
        constants: u32,
        values: u32,
    },
    LibraryCall {
        identity: String,
        name: String,
        parameters: Vec<Vec<Op>>,
        result: Vec<Op>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub name: Option<String>,
    pub binders: Vec<Binder>,
    pub predicates: Vec<Predicate>,
    pub parameters: Vec<Vec<Op>>,
    pub result: Vec<Op>,
    pub body: Vec<Op>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    SelfType,
    Projection {
        slot: u32,
        associated_index: u32,
        subject: Box<Shape>,
        trait_name: String,
        arguments: Vec<Argument>,
        associated: String,
    },
    Nominal {
        slot: u32,
        name: String,
        arguments: Vec<Argument>,
    },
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
    AssociatedConst {
        slot: u32,
        associated: u32,
        subject: Box<Shape>,
        trait_name: String,
        arguments: Vec<Argument>,
        name: String,
    },
    Binary(Arithmetic, Box<Length>, Box<Length>),
}

// Generated bindings share a module with public declarations. Keep
// synthetic locals and generics in the reserved compiler namespace.
fn binder_name(index: usize) -> String {
    format!("nia_query_g{index}")
}

fn local_name(index: usize) -> String {
    format!("nia_query_arg{index}")
}

impl Length {
    fn spelling(&self) -> String {
        match self {
            Self::Param(i) => binder_name(*i as usize),
            Self::Literal(n) => format!("{n}usize"),
            Self::Layout(query, ty) => {
                format!("std::builtin::{}[{}]()", query.name(), ty.spelling())
            }
            Self::AssociatedConst {
                subject,
                trait_name,
                arguments,
                name,
                ..
            } => {
                let arguments = generic_suffix(arguments);
                format!(
                    "[{} as {trait_name}{arguments}]::{name}",
                    subject.spelling()
                )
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
            Self::Param(i) => binder_name(*i as usize),
            Self::SelfType => "Self".into(),
            Self::Nominal {
                name, arguments, ..
            } => format!("{name}{}", generic_suffix(arguments)),
            Self::Projection {
                slot: _,
                associated_index: _,
                subject,
                trait_name,
                arguments,
                associated,
            } => {
                let arguments = generic_suffix(arguments);
                format!(
                    "[{} as {trait_name}{arguments}]::{associated}",
                    subject.spelling()
                )
            }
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

/// Declaration-order substitutions never contain runtime values.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Argument {
    Type(Shape),
    Const(Length),
}

impl Argument {
    fn parameter(index: usize, binder: Binder) -> Self {
        match binder {
            Binder::Type => Self::Type(Shape::Param(index as u32)),
            Binder::Usize => Self::Const(Length::Param(index as u32)),
        }
    }
    fn spelling(&self) -> String {
        match self {
            Self::Type(ty) => ty.spelling(),
            Self::Const(value) => value.spelling(),
        }
    }
    fn checked(binder: Binder, term: Term) -> Result<Self, String> {
        match (binder, term) {
            (Binder::Type, Term::Type(ty)) => Ok(Self::Type(ty)),
            (Binder::Usize, Term::Const(n)) => Ok(Self::Const(n)),
            _ => Err("template argument kind mismatch".into()),
        }
    }
}

fn generic_suffix(arguments: &[Argument]) -> String {
    if arguments.is_empty() {
        String::new()
    } else {
        format!(
            "[{}]",
            arguments
                .iter()
                .map(Argument::spelling)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

// A symbolic usize may be used as a value, but even a usize argument
// cannot flow back into a type through an array length.
enum Term {
    Type(Shape),
    Const(Length),
    Value(Shape, String),
    Writable(Shape, String),
    Diverging(String),
    // A borrowed receiver denotes a pointer. It may be reborrowed or
    // projected through, but is neither a Self value nor a writable slot.
    BorrowedSelf { ty: Shape, mutable: bool },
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
            Self::Value(ty, text) | Self::Writable(ty, text) => Ok((ty, text)),
            Self::Type(_) | Self::BorrowedSelf { .. } | Self::Diverging(_) => {
                Err("expected template value".into())
            }
        }
    }

    fn into_writable(self) -> Result<(Shape, String), String> {
        match self {
            Self::Writable(ty, name) => Ok((ty, name)),
            _ => Err("expected a writable template place".into()),
        }
    }

    // Nia implicitly dereferences a receiver for field access. Indexing
    // a pointer instead addresses its pointee, even for &mut [T; N].
    fn field_base(self) -> Self {
        match self {
            Self::BorrowedSelf { ty, mutable: true } => Self::Writable(ty, "self".into()),
            Self::BorrowedSelf { ty, mutable: false } => Self::Value(ty, "self".into()),
            other => other,
        }
    }

    // Only storage projections preserve the base's write permission.
    fn project(
        self,
        projection: impl FnOnce(Shape, String) -> Result<(Shape, String), String>,
    ) -> Result<Self, String> {
        let writable = matches!(self, Self::Writable(..));
        let (ty, base) = self.into_value()?;
        let (ty, text) = projection(ty, base)?;
        Ok(if writable {
            Self::Writable(ty, text)
        } else {
            Self::Value(ty, text)
        })
    }

    fn index_value(self) -> Result<String, String> {
        let (ty, value) = self.into_value()?;
        if !matches!(ty,Shape::Primitive(s) if integer(s)) {
            return Err("expected integer index".into());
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
                let result = constraints.arithmetic(op, &lhs, &rhs)?;
                Ok(Self::Value(
                    result,
                    format!("({left} {} {right})", op.symbol()),
                ))
            }
        }
    }
}

fn integer(ty: Scalar) -> bool {
    !matches!(ty, Scalar::Bool | Scalar::Char | Scalar::F32 | Scalar::F64)
}

fn validate_integer(
    ty: Scalar,
    negative: bool,
    value: u128,
    pointer_width: u32,
) -> Result<(), String> {
    let (width, signed) = match ty {
        Scalar::I8 => (8, true),
        Scalar::I16 => (16, true),
        Scalar::I32 => (32, true),
        Scalar::I64 => (64, true),
        Scalar::I128 => (128, true),
        Scalar::Isize => (pointer_width, true),
        Scalar::U8 => (8, false),
        Scalar::U16 => (16, false),
        Scalar::U32 => (32, false),
        Scalar::U64 => (64, false),
        Scalar::U128 => (128, false),
        _ => return Err("invalid template integer type".into()),
    };
    let max = u128::MAX >> (128 - width + u32::from(signed));
    if (negative && (!signed || value == 0)) || value > max + u128::from(negative) {
        return Err(format!(
            "template integer is out of range for {}",
            ty.spelling()
        ));
    }
    Ok(())
}

fn pop(stack: &mut Vec<(Term, usize)>, depth: &mut usize) -> Result<Term, String> {
    let (term, child) = stack.pop().ok_or("missing template operand")?;
    *depth = (*depth).max(child + 1);
    Ok(term)
}

struct Scope<'a> {
    context: Context<'a>,
    binders: &'a [Binder],
    self_ty: Option<Shape>,
    receiver: Receiver,
}
impl<'a> Scope<'a> {
    fn new(binders: &'a [Binder], context: Context<'a>) -> Self {
        Self {
            context,
            binders,
            self_ty: None,
            receiver: Receiver::None,
        }
    }
    fn generics(&self) -> String {
        self.generics_from(0)
    }

    fn generics_from(&self, start: usize) -> String {
        let generics = self
            .binders
            .iter()
            .enumerate()
            .skip(start)
            .map(|(i, b)| match b {
                Binder::Type => binder_name(i),
                Binder::Usize => format!("{}: usize", binder_name(i)),
            })
            .collect::<Vec<_>>()
            .join(", ");
        if generics.is_empty() {
            String::new()
        } else {
            format!("[{generics}]")
        }
    }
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
        definitions: &[Template],
    ) -> Result<Term, String> {
        self.program(ops, params, constraints, definitions, None)
    }

    fn body(
        &self,
        ops: &[Op],
        params: &[Shape],
        constraints: &Constraints<'_>,
        definitions: &[Template],
        result: &Shape,
    ) -> Result<String, String> {
        let body = self
            .program(ops, params, constraints, definitions, Some(result))?
            .branch()?;
        if body.ty.as_ref().is_some_and(|ty| ty != result) {
            return Err("template result type mismatch".into());
        }
        Ok(body.text)
    }

    fn program(
        &self,
        ops: &[Op],
        params: &[Shape],
        constraints: &Constraints<'_>,
        definitions: &[Template],
        result: Option<&Shape>,
    ) -> Result<Term, String> {
        if ops.len() > MAX_VALUE_PARTS {
            return Err("template expression too large".into());
        }
        let mut stack = Vec::new();
        let mut frames = Vec::new();
        let mut locals = Vec::new();
        for op in ops.iter().cloned() {
            if frames.last().is_some_and(flow::Frame::terminated)
                && !matches!(op, Op::EndBlock | Op::EndLoop)
            {
                return Err("operation after template exit".into());
            }
            let mut depth = 1;
            let term = match op {
                Op::Integer {
                    ty,
                    negative,
                    high,
                    low,
                } => {
                    let value = (u128::from(high) << 64) | u128::from(low);
                    validate_integer(ty, negative, value, self.context.target.pointer_width())?;
                    Term::Value(
                        Shape::Primitive(ty),
                        format!(
                            "{}{value}{}",
                            if negative { "-" } else { "" },
                            ty.spelling()
                        ),
                    )
                }
                Op::Bool { value } => {
                    Term::Value(Shape::Primitive(Scalar::Bool), value.to_string())
                }
                Op::Char { value } => {
                    let value = char::from_u32(value).ok_or("invalid template char constant")?;
                    Term::Value(Shape::Primitive(Scalar::Char), format!("{value:?}"))
                }
                Op::Float { ty, bits } => {
                    let spelling = match ty {
                        Scalar::F32 if bits <= u64::from(u32::MAX) => {
                            let value = f32::from_bits(bits as u32);
                            if !value.is_finite() {
                                return Err("non-finite template float constant".into());
                            }
                            format!("{value:?}f32")
                        }
                        Scalar::F64 => {
                            let value = f64::from_bits(bits);
                            if !value.is_finite() {
                                return Err("non-finite template float constant".into());
                            }
                            format!("{value:?}f64")
                        }
                        _ => return Err("invalid template float type".into()),
                    };
                    Term::Value(Shape::Primitive(ty), spelling)
                }
                Op::SelfType => Term::Type(self.self_ty.clone().ok_or("Self outside method")?),
                Op::Param { index } => Term::Type(Shape::Param(self.binder(index, Binder::Type)?)),
                Op::Projection {
                    slot,
                    associated,
                    arguments,
                } => constraints.projection(slot, associated, arguments, &mut stack, &mut depth)?,
                Op::ConstProjection {
                    slot,
                    associated,
                    arguments,
                } => constraints
                    .const_projection(slot, associated, arguments, &mut stack, &mut depth)?,
                Op::Primitive { ty } => Term::Type(Shape::Primitive(ty)),
                Op::Constant { index } => {
                    Term::Const(Length::Param(self.binder(index, Binder::Usize)?))
                }
                Op::Literal { value } => {
                    if value > u64::MAX >> (64 - self.context.target.pointer_width()) {
                        return Err("template integer is out of range for usize".into());
                    }
                    Term::Const(Length::Literal(value))
                }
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
                Op::Dispatch {
                    slot,
                    method,
                    types,
                    constants,
                    values,
                } => constraints.dispatch(
                    self,
                    slot,
                    method,
                    [types, constants, values],
                    &mut stack,
                    &mut depth,
                )?,
                Op::Call {
                    target,
                    types,
                    constants,
                    values,
                } => {
                    let callee = definitions
                        .get(target as usize)
                        .ok_or("unknown template call target")?;
                    callee.call(
                        self,
                        target,
                        [types, constants, values],
                        constraints,
                        &mut stack,
                        &mut depth,
                    )?
                }
                Op::LibraryCall {
                    identity,
                    name,
                    parameters,
                    result,
                } => {
                    if identity.is_empty()
                        || !identifier(&name)
                        || parameters.len() > 64
                        || result.is_empty()
                        || parameters.iter().any(|parameter| parameter.is_empty())
                    {
                        return Err("invalid external library call signature".into());
                    }
                    let alias = super::library_binding_module_name(&identity);
                    let mut arguments = Vec::with_capacity(parameters.len());
                    for parameter in parameters.iter().rev() {
                        let actual = pop(&mut stack, &mut depth)?;
                        let expected = self
                            .decode(parameter, &[], constraints, definitions)?
                            .into_type()?;
                        let (actual, spelling) = actual.into_value()?;
                        if actual != expected {
                            return Err("external library call parameter mismatch".into());
                        }
                        arguments.push(spelling);
                    }
                    arguments.reverse();
                    let result = self
                        .decode(&result, &[], constraints, definitions)?
                        .into_type()?;
                    Term::Value(result, format!("{alias}::{name}({})", arguments.join(", ")))
                }
                Op::Compare { op } => {
                    let rhs = pop(&mut stack, &mut depth)?.into_value()?;
                    let lhs = pop(&mut stack, &mut depth)?.into_value()?;
                    op.compare(lhs, rhs, self.context, constraints)?
                }
                Op::And | Op::Or => {
                    let right = flow::condition(pop(&mut stack, &mut depth)?)?;
                    let left = flow::condition(pop(&mut stack, &mut depth)?)?;
                    let symbol = if matches!(op, Op::And) { "and" } else { "or" };
                    Term::Value(
                        Shape::Primitive(Scalar::Bool),
                        format!("({left} {symbol} {right})"),
                    )
                }
                Op::Not => {
                    let (ty, value) = pop(&mut stack, &mut depth)?.into_value()?;
                    if ty != Shape::Primitive(Scalar::Bool) {
                        constraints.operator(nia_ids::BuiltinTrait::Not, &ty, None)?;
                    }
                    Term::Value(Shape::Primitive(Scalar::Bool), format!("(not ({value}))"))
                }
                Op::IfElse => flow::conditional(&mut stack, &mut depth)?,
                Op::Match { .. } | Op::Block | Op::Loop | Op::While | Op::ForRange { .. } => {
                    flow::Frame::enter(
                        &mut frames,
                        op,
                        self,
                        params.len(),
                        &mut locals,
                        &mut stack,
                    )?;
                    continue;
                }
                Op::Break | Op::Continue | Op::Return => {
                    flow::Frame::exit(&mut frames, op, result, &mut stack)?;
                    continue;
                }
                Op::Assign
                | Op::CompoundAssign { .. }
                | Op::Discard
                | Op::Statement
                | Op::Defer => {
                    let frame = frames
                        .last_mut()
                        .ok_or("statement outside template block")?;
                    frame.statement(op, &mut stack, constraints)?;
                    continue;
                }
                Op::Let { mutable } => {
                    let frame = frames.last_mut().ok_or("binding outside template block")?;
                    frame.bind(&mut stack, &mut locals, params.len(), mutable)?;
                    continue;
                }
                Op::Arm { pattern } => {
                    let frame = frames.last_mut().ok_or("arm outside template match")?;
                    frame.arm(
                        &mut stack,
                        &mut locals,
                        params.len(),
                        &pattern,
                        self,
                        constraints,
                    )?;
                    continue;
                }
                Op::EndLoop => {
                    flow::Frame::end_loop(&mut frames, &mut stack, &mut locals)?;
                    continue;
                }
                Op::EndMatch | Op::EndBlock => {
                    let frame = frames.pop().ok_or("unexpected end of template scope")?;
                    let (term, scope_depth) = frame.finish(&mut stack, &mut locals, op)?;
                    depth = scope_depth;
                    term
                }
                Op::Argument { index } => {
                    let index = index as usize;
                    if let Some(ty) = params.get(index) {
                        match (index, self.receiver) {
                            (0, Receiver::Value) => Term::Value(ty.clone(), "self".into()),
                            (0, Receiver::Mutable | Receiver::ReadOnly) => Term::BorrowedSelf {
                                ty: ty.clone(),
                                mutable: self.receiver == Receiver::Mutable,
                            },
                            _ => Term::Value(ty.clone(), local_name(index)),
                        }
                    } else {
                        let local = locals.get(index - params.len()).ok_or("missing argument")?;
                        local.read(index)
                    }
                }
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
                Op::NominalType { slot } => {
                    self.context.nominal_type(slot, &mut stack, &mut depth)?
                }
                Op::EnumCast { slot, ty } => {
                    let (source, text) = pop(&mut stack, &mut depth)?.into_value()?;
                    self.context.declaration(slot)?.variants()?;
                    source.nominal_arguments(slot)?;
                    if !integer(ty) {
                        return Err("expected integer enum cast target".into());
                    }
                    Term::Value(
                        Shape::Primitive(ty),
                        format!("(({text}) as {})", ty.spelling()),
                    )
                }
                Op::EnumVariant { slot, variant } => {
                    self.enum_variant(slot, variant, constraints, &mut stack, &mut depth)?
                }
                Op::StructLiteral { slot, fields } => {
                    self.struct_literal(slot, &fields, constraints, &mut stack, &mut depth)?
                }
                Op::StructField { slot, index } => {
                    self.struct_field(slot, index, constraints, pop(&mut stack, &mut depth)?)?
                }
                Op::TupleField { index } => {
                    pop(&mut stack, &mut depth)?
                        .field_base()
                        .project(|ty, lhs| {
                            let Shape::Tuple(fields) = ty else {
                                return Err("expected tuple".into());
                            };
                            let ty = fields
                                .into_iter()
                                .nth(index as usize)
                                .ok_or("invalid tuple field")?;
                            Ok((ty, format!("({lhs}).{index}")))
                        })?
                }
                Op::Index => {
                    let index = pop(&mut stack, &mut depth)?.index_value()?;
                    pop(&mut stack, &mut depth)?.project(|ty, lhs| {
                        let Shape::Array(elem, _) = ty else {
                            return Err("expected array".into());
                        };
                        Ok((*elem, format!("({lhs})[{index}]")))
                    })?
                }
            };
            if depth > 32 {
                return Err("template expression too deep".into());
            }
            stack.push((term, depth));
        }
        if !frames.is_empty() || stack.len() != 1 {
            return Err("invalid template expression".into());
        }
        Ok(stack.pop().unwrap().0)
    }

    fn shape(&self, ops: &[Op]) -> Result<Shape, String> {
        self.decode(ops, &[], &Constraints::default(), &[])?
            .into_type()
    }
}

impl Template {
    #[cfg(test)]
    fn shape(&self, ops: &[Op]) -> Result<Shape, String> {
        Scope::new(&self.binders, Context::host()).shape(ops)
    }

    #[cfg(test)]
    fn validate(&self) -> Result<(), String> {
        tests::bindings(std::slice::from_ref(self), &[]).map(drop)
    }

    fn binding(
        &self,
        index: u32,
        definitions: &[Template],
        traits: &[Trait],
        context: Context<'_>,
    ) -> Result<String, String> {
        if self.name.as_ref().is_some_and(|name| {
            !identifier(name) || reserved_binding_name(name) || self.binders.is_empty()
        }) || self.binders.len() > 64
            || self.parameters.len() > 64
            || self.predicates.len() > 64
        {
            return Err("invalid template name, arity or body size".into());
        }
        let scope = Scope::new(&self.binders, context);
        let generics = scope.generics();
        let constraints = Constraints::decode(&scope, &self.predicates, traits)?;
        let params = self
            .parameters
            .iter()
            .map(|p| scope.decode(p, &[], &constraints, definitions)?.into_type())
            .collect::<Result<Vec<_>, _>>()?;
        let arguments = params
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}: {}", local_name(i), s.spelling()))
            .collect::<Vec<_>>()
            .join(", ");
        let result = scope
            .decode(&self.result, &[], &constraints, definitions)?
            .into_type()?;
        let clause = constraints.clause();
        let body = scope.body(&self.body, &params, &constraints, definitions, &result)?;
        let visibility = if self.name.is_some() { "pub " } else { "" };
        Ok(format!(
            "{visibility}fun {}{generics}({arguments}) {}{clause} {{ {body} }}\n",
            self.binding_name(index),
            result.spelling()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn bindings(definitions: &[Template], traits: &[Trait]) -> Result<String, String> {
        super::bindings(definitions, traits, &[], TargetConfig::host().unwrap())
    }

    fn identity() -> Template {
        let param = vec![Op::Param { index: 0 }];
        Template {
            name: Some("identity".into()),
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
        let array = vec![
            param.clone(),
            param.clone(),
            size.clone(),
            one.clone(),
            sub.clone(),
            Op::Array,
        ];
        let mut template = Template {
            predicates: vec![Predicate {
                subject: vec![param.clone()],
                bounds: vec![Bound {
                    target: TraitRef::Builtin {
                        tag: nia_ids::BuiltinTrait::Sized.stable_tag(),
                    },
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
        template.result = vec![
            param.clone(),
            one.clone(),
            param.clone(),
            size.clone(),
            sub.clone(),
            Op::Array,
        ];
        assert_ne!(
            template.shape(&template.parameters[0]).unwrap(),
            template.shape(&template.result).unwrap()
        );
        assert!(template.validate().is_err());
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
            vec![n.clone(), size.clone()],
            vec![arg.clone(), size.clone()],
            vec![ty.clone(), Op::Layout { builtin: u32::MAX }],
            vec![ty.clone(), arg.clone(), Op::Array, size.clone()],
            vec![
                ty.clone(),
                n.clone(),
                Op::Binary {
                    op: Arithmetic::Add,
                },
            ],
            vec![ty.clone(), ty.clone(), Op::Array, size.clone()],
            vec![ty.clone(), n.clone(), Op::Array],
        ] {
            assert!(
                Template {
                    parameters: vec![vec![ty.clone()]],
                    result: vec![ty.clone()],
                    body,
                    ..identity()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn template_calls_validate_reachability_and_target_identity() {
        let helper = Template {
            name: None,
            ..identity()
        };
        let mut root = identity();
        let call = |target| Op::Call {
            target,
            types: 1,
            constants: 0,
            values: 1,
        };
        let forward = |target| {
            vec![
                Op::Param { index: 0 },
                Op::Argument { index: 0 },
                call(target),
            ]
        };
        assert!(bindings(&[root.clone(), helper.clone()], &[]).is_err());
        root.body = forward(1);
        assert!(bindings(std::slice::from_ref(&root), &[]).is_err());
        let mut second = Template {
            name: Some("second".into()),
            ..root.clone()
        };
        let mut shared = root.clone();
        shared.body = forward(2);
        second.body = forward(2);
        let table = vec![shared, second, helper.clone()];
        bindings(&table, &[]).unwrap();
        let mut recursive = helper.clone();
        recursive.body = forward(0);
        assert!(bindings(&[root.clone(), recursive], &[]).is_err());
        root.body = forward(0);
        assert!(bindings(&[root], &[]).is_err());
    }

    #[test]
    fn call_substitution_keeps_caller_and_callee_binders_separate() {
        let param = |index| Op::Param { index };
        let arg = |index| Op::Argument { index };
        let constant = |index| Op::Constant { index };
        let call = || Op::Call {
            target: 1,
            types: 1,
            constants: 1,
            values: 1,
        };
        let array = vec![param(0), constant(1), Op::Array];
        let mut root = Template {
            binders: vec![Binder::Type, Binder::Usize],
            parameters: vec![array.clone()],
            result: array,
            body: vec![param(0), constant(1), arg(0), call()],
            ..identity()
        };
        let formal = vec![param(1), constant(0), Op::Array];
        let helper = Template {
            name: None,
            binders: vec![Binder::Usize, Binder::Type],
            parameters: vec![formal.clone()],
            result: formal,
            ..identity()
        };
        bindings(&[root.clone(), helper.clone()], &[]).unwrap();
        for invalid in [
            vec![param(0), Op::Literal { value: 2 }, arg(0), call()],
            vec![param(0), arg(0), arg(0), call()],
            vec![constant(1), param(0), arg(0), call()],
            vec![param(0), constant(1), call()],
            vec![
                param(0),
                constant(1),
                arg(0),
                Op::Call {
                    target: 1,
                    types: u32::MAX,
                    constants: 1,
                    values: 1,
                },
            ],
        ] {
            root.body = invalid;
            assert!(bindings(&[root.clone(), helper.clone()], &[]).is_err());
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
                    target: TraitRef::Builtin {
                        tag: nia_ids::BuiltinTrait::Sub.stable_tag(),
                    },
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
                target: TraitRef::Builtin { tag: u32::MAX },
                ..valid.clone()
            },
            Bound {
                target: TraitRef::Builtin {
                    tag: nia_ids::BuiltinTrait::Add.stable_tag(),
                },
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
    fn integer_indices_remain_runtime_values() {
        let param = Op::Param { index: 0 };
        let index = Op::Integer {
            ty: Scalar::I32,
            negative: false,
            high: 0,
            low: 0,
        };
        let mut root = Template {
            parameters: vec![vec![param.clone(), Op::Literal { value: 2 }, Op::Array]],
            body: vec![Op::Argument { index: 0 }, index.clone(), Op::Index],
            ..identity()
        };
        root.validate().unwrap();
        root.parameters[0][1] = index;
        assert!(root.validate().is_err());
        root.parameters[0][1] = Op::Literal { value: 2 };
        root.body[1] = Op::Integer {
            ty: Scalar::Bool,
            negative: false,
            high: 0,
            low: 0,
        };
        assert!(root.validate().is_err());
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
            vec![arg.clone(), arg.clone()],
            vec![Op::Argument { index: 1 }],
            vec![Op::Constant { index: 0 }],
            vec![arg.clone(), Op::TupleField { index: 0 }],
            vec![arg.clone(), arg.clone(), Op::Index],
            vec![arg.clone(), Op::Tuple { fields: 2 }],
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

    #[test]
    fn external_library_calls_round_trip_and_validate_their_signature() {
        let scalar = vec![Op::Primitive { ty: Scalar::I32 }];
        let call = Op::LibraryCall {
            identity: "example.math.core.3".into(),
            name: "increment".into(),
            parameters: vec![scalar.clone()],
            result: scalar.clone(),
        };
        let template = Template {
            name: Some("apply_increment".into()),
            binders: vec![Binder::Type],
            predicates: vec![],
            parameters: vec![scalar.clone()],
            result: scalar,
            body: vec![Op::Argument { index: 0 }, call.clone()],
        };
        let encoded = toml::to_string(&template).unwrap();
        let decoded: Template = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, template);
        decoded.validate().unwrap();
        let generated = bindings(std::slice::from_ref(&decoded), &[]).unwrap();
        assert!(generated.contains("using nia_library_"));
        assert!(generated.contains("::increment(nia_query_arg0)"));

        let mut malformed = decoded.clone();
        malformed.body[1] = match call.clone() {
            Op::LibraryCall {
                name,
                parameters,
                result,
                ..
            } => Op::LibraryCall {
                identity: String::new(),
                name,
                parameters,
                result,
            },
            _ => unreachable!(),
        };
        assert!(malformed.validate().is_err());

        let mut mismatch = decoded;
        mismatch.body[0] = Op::Integer {
            ty: Scalar::I64,
            negative: false,
            high: 0,
            low: 1,
        };
        assert!(mismatch.validate().is_err());
    }

    #[test]
    fn associated_projection_operations_round_trip_in_persisted_templates() {
        let projection = Op::Projection {
            slot: 3,
            associated: 2,
            arguments: 1,
        };
        let template = Template {
            name: Some("projected".into()),
            binders: vec![Binder::Type],
            predicates: vec![Predicate {
                subject: vec![Op::Param { index: 0 }],
                bounds: vec![Bound {
                    target: TraitRef::Declared { slot: 3 },
                    arguments: vec![],
                    bindings: vec![],
                }],
            }],
            parameters: vec![vec![Op::Param { index: 0 }, projection.clone()]],
            result: vec![Op::Param { index: 0 }, projection],
            body: vec![Op::Argument { index: 0 }],
        };
        let text = toml::to_string(&template).unwrap();
        let decoded: Template = toml::from_str(&text).unwrap();
        assert_eq!(decoded, template);
    }
}
