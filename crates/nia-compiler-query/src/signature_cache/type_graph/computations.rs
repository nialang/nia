// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed const terms form trees inside the topologically ordered type graph.
//! Only a key covering the exact source may carry operation locations.
use super::*;
use nia_ids::{ConstExprId, GlobalConstExprId};
use nia_ty::{
    AssociatedConstProjection, ConstBinaryOp, ConstComputation, ConstComputationKind as Kind,
    ConstMatchArm, ConstPattern, ConstUnaryOp,
};
use std::sync::Arc;

const MAX_DEPTH: usize = 32;
#[cfg(test)]
mod tests;
const MAX_TERMS: usize = 65536;

#[derive(Clone, Copy)]
pub(crate) struct ConstReader<'a> {
    pub types: &'a [InternedTyId],
    pub modules: &'a HashMap<String, ModuleId>,
    pub symbols: &'a SymbolTable,
    pub source: Option<&'a TermSource<'a>>,
}

pub(crate) struct TermSource<'a> {
    pub syntax: Option<(SourceVersion, &'a TypeLowering)>,
    pub sites: std::cell::Cell<usize>,
    pub module: ModuleId,
    pub len: usize,
    pub terms: std::cell::Cell<usize>,
}

impl TermSource<'_> {
    fn write_site(&self, out: &mut Vec<u8>, id: &GlobalConstExprId) -> io::Result<()> {
        let (version, lowering) = self.syntax.ok_or_else(unsupported)?;
        let ConstExprId::Syntax(node) = &id.const_expr_id else {
            return Err(unsupported());
        };
        if id.module_id != self.module
            || node.source_version() != version
            || !lowering.const_exprs.contains_key(id)
        {
            return Err(unsupported());
        }
        write_node_site(out, node.site(), version.id)
    }

    fn read_site(&self, c: &mut Cursor<&[u8]>) -> Option<GlobalConstExprId> {
        let (version, lowering) = self.syntax?;
        let site = read_node_site(c, version.id, self.len)?;
        let id = GlobalConstExprId {
            module_id: self.module,
            const_expr_id: ConstExprId::Syntax(VersionedNodeKey {
                site,
                revision: version.revision,
            }),
        };
        if !lowering.const_exprs.contains_key(&id) {
            return None;
        }
        self.sites.set(self.sites.get() + 1);
        Some(id)
    }
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "non-portable const computation",
    )
}

pub(crate) fn write_array_len(
    encoded: &mut Vec<u8>,
    len: &ArrayLenTy,
    graph: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    match len {
        ArrayLenTy::Infer => encoded.push(0),
        ArrayLenTy::GenericParam(name) => {
            encoded.push(1);
            graph.write_symbol(encoded, *name)?;
        }
        ArrayLenTy::ConstValue(value) => {
            encoded.push(2);
            write_u64(encoded, *value);
        }
        ArrayLenTy::Computation(term) => {
            encoded.push(4);
            write_term(encoded, term, graph, MAX_DEPTH)?;
        }
        ArrayLenTy::ConstExpr(id) => {
            encoded.push(5);
            graph
                .source
                .ok_or_else(unsupported)?
                .write_site(encoded, id)?;
        }
        ArrayLenTy::Builtin { builtin, ty } => {
            encoded.push(3);
            encoded.push(layout_builtin_tag(*builtin));
            write_type_index(encoded, graph.intern(*ty)?);
        }
    }
    Ok(())
}

pub(crate) fn read_array_len(
    cursor: &mut Cursor<&[u8]>,
    reader: ConstReader<'_>,
) -> Option<ArrayLenTy> {
    Some(match read_u8(cursor)? {
        0 => ArrayLenTy::Infer,
        1 => ArrayLenTy::GenericParam(read_symbol(cursor, reader.symbols)?),
        2 => ArrayLenTy::ConstValue(read_u64(cursor)?),
        3 => ArrayLenTy::Builtin {
            builtin: read_layout_builtin(cursor)?,
            ty: read_type_index(cursor, reader.types)?,
        },
        4 => ArrayLenTy::Computation(reader.term(cursor, MAX_DEPTH)?),
        5 => ArrayLenTy::ConstExpr(reader.source?.read_site(cursor)?),
        _ => return None,
    })
}

pub(crate) fn write_const_args(
    out: &mut Vec<u8>,
    args: &[ConstGenericArg],
    graph: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    write_args(out, args, graph, MAX_DEPTH)
}

fn write_args(
    out: &mut Vec<u8>,
    args: &[ConstGenericArg],
    graph: &mut TypeGraphEncoder<'_>,
    depth: usize,
) -> io::Result<()> {
    write_count(out, args.len())?;
    for arg in args {
        write_arg(out, arg, graph, depth)?;
    }
    Ok(())
}

fn write_count(out: &mut Vec<u8>, len: usize) -> io::Result<()> {
    if len > MAX_TERMS {
        return Err(unsupported());
    }
    write_u64(out, len as u64);
    Ok(())
}

fn write_arg(
    encoded: &mut Vec<u8>,
    arg: &ConstGenericArg,
    graph: &mut TypeGraphEncoder<'_>,
    depth: usize,
) -> io::Result<()> {
    write_type_index(encoded, graph.intern(arg.ty)?);
    match arg.value {
        ConstGenericValue::GenericParam(name) => {
            encoded.push(0);
            graph.write_symbol(encoded, name)?;
        }
        ConstGenericValue::Computation(ref term) => {
            encoded.push(5);
            write_term(encoded, term, graph, depth)?;
        }
        ConstGenericValue::ConstExpr(ref id) => {
            encoded.push(6);
            graph
                .source
                .ok_or_else(unsupported)?
                .write_site(encoded, id)?;
        }
        ConstGenericValue::Int(value) => {
            encoded.push(1);
            write_u128(encoded, value.bits());
            write_bool(encoded, value.is_signed());
        }
        ConstGenericValue::Bool(value) => {
            encoded.push(2);
            write_bool(encoded, value);
        }
        ConstGenericValue::Char(value) => {
            encoded.push(3);
            write_u32(encoded, value as u32);
        }
        ConstGenericValue::Layout { builtin, ty } => {
            encoded.push(4);
            encoded.push(layout_builtin_tag(builtin));
            write_type_index(encoded, graph.intern(ty)?);
        }
    }
    Ok(())
}

fn write_term(
    out: &mut Vec<u8>,
    term: &ConstComputation,
    graph: &mut TypeGraphEncoder<'_>,
    depth: usize,
) -> io::Result<()> {
    let depth = depth.checked_sub(1).ok_or_else(unsupported)?;
    let source = graph.source.ok_or_else(unsupported)?;
    let (owner, len) = (source.module, source.len);
    if term.module_id != owner
        || term.span.start > term.span.end
        || term.span.end > len
        || graph.terms >= MAX_TERMS
    {
        return Err(unsupported());
    }
    graph.terms += 1;
    write_span(out, term.span);
    let arg = |out: &mut Vec<u8>, graph: &mut TypeGraphEncoder<'_>, value: &ConstGenericArg| {
        write_arg(out, value, graph, depth)
    };
    match &term.kind {
        Kind::AssociatedConst(projection) => {
            out.push(10);
            write_trait_id(out, projection.trait_id, graph.module_paths)?;
            write_type_index(out, graph.intern(projection.self_ty)?);
            write_count(out, projection.trait_args.len())?;
            for ty in &projection.trait_args {
                write_type_index(out, graph.intern(*ty)?);
            }
            graph.write_symbol(out, projection.name)?;
            write_args(out, &projection.trait_const_args, graph, depth)?;
        }
        Kind::Unary { op, operand } => {
            out.extend([0, unary_tag(*op)]);
            arg(out, graph, operand)?;
        }
        Kind::Binary { op, lhs, rhs } => {
            out.extend([1, binary_tag(*op)]);
            arg(out, graph, lhs)?;
            arg(out, graph, rhs)?;
        }
        Kind::Cast(value) => {
            out.push(2);
            arg(out, graph, value)?;
        }
        Kind::If {
            condition,
            then_value,
            else_value,
        } => {
            out.push(3);
            arg(out, graph, condition)?;
            arg(out, graph, then_value)?;
            arg(out, graph, else_value)?;
        }
        Kind::ArrayList(values) => {
            out.push(4);
            write_args(out, values, graph, depth)?;
        }
        Kind::ArrayRepeat { value, count } => {
            out.push(5);
            arg(out, graph, value)?;
            arg(out, graph, count)?;
        }
        Kind::Index { array, index } => {
            out.push(6);
            arg(out, graph, array)?;
            arg(out, graph, index)?;
        }
        Kind::Call {
            function,
            type_args,
            const_args,
            args,
        } => {
            if !type_args.windows(2).all(|w| w[0].0 < w[1].0)
                || !const_args.windows(2).all(|w| w[0].0 < w[1].0)
            {
                return Err(unsupported());
            }
            out.push(7);
            write_global_def(out, *function, graph.module_paths)?;
            write_count(out, type_args.len())?;
            for (name, ty) in type_args {
                graph.write_symbol(out, *name)?;
                write_type_index(out, graph.intern(*ty)?);
            }
            write_count(out, const_args.len())?;
            for (name, value) in const_args {
                graph.write_symbol(out, *name)?;
                arg(out, graph, value)?;
            }
            write_args(out, args, graph, depth)?;
        }
        Kind::Match { scrutinee, arms } => {
            out.push(8);
            arg(out, graph, scrutinee)?;
            write_count(out, arms.len())?;
            for arm in arms {
                write_count(out, arm.patterns.len())?;
                for pattern in &arm.patterns {
                    match pattern {
                        ConstPattern::Wildcard => out.push(0),
                        ConstPattern::Value(v) => {
                            out.push(1);
                            arg(out, graph, v)?;
                        }
                        ConstPattern::Range {
                            start,
                            end,
                            inclusive,
                        } => {
                            out.push(2);
                            arg(out, graph, start)?;
                            arg(out, graph, end)?;
                            write_bool(out, *inclusive);
                        }
                    }
                }
                arg(out, graph, &arm.value)?;
            }
        }
        Kind::Fail(message) => {
            out.push(9);
            write_string(out, message);
        }
    }
    Ok(())
}

impl ConstReader<'_> {
    pub(crate) fn args(self, c: &mut Cursor<&[u8]>) -> Option<Vec<ConstGenericArg>> {
        self.operands(c, MAX_DEPTH)
    }
    fn operands(self, c: &mut Cursor<&[u8]>, depth: usize) -> Option<Vec<ConstGenericArg>> {
        let mut values = Vec::new();
        for _ in 0..read_len(c, MAX_TERMS)? {
            values.push(self.arg(c, depth)?);
        }
        Some(values)
    }
    fn arg(self, cursor: &mut Cursor<&[u8]>, depth: usize) -> Option<ConstGenericArg> {
        let ty = read_type_index(cursor, self.types)?;
        let value = match read_u8(cursor)? {
            0 => ConstGenericValue::GenericParam(read_symbol(cursor, self.symbols)?),
            1 => {
                let bits = read_u128(cursor)?;
                ConstGenericValue::Int(if read_bool(cursor)? {
                    IntConst::signed_bits(bits)
                } else {
                    IntConst::unsigned(bits)
                })
            }
            2 => ConstGenericValue::Bool(read_bool(cursor)?),
            3 => ConstGenericValue::Char(char::from_u32(read_u32(cursor)?)?),
            4 => ConstGenericValue::Layout {
                builtin: read_layout_builtin(cursor)?,
                ty: read_type_index(cursor, self.types)?,
            },
            5 => ConstGenericValue::Computation(self.term(cursor, depth)?),
            6 => ConstGenericValue::ConstExpr(self.source?.read_site(cursor)?),
            _ => return None,
        };

        Some(ConstGenericArg { ty, value })
    }
    fn term(self, c: &mut Cursor<&[u8]>, depth: usize) -> Option<Arc<ConstComputation>> {
        let depth = depth.checked_sub(1)?;
        let source = self.source?;
        let (module_id, len) = (source.module, source.len);
        if source.terms.get() >= MAX_TERMS {
            return None;
        }
        source.terms.set(source.terms.get() + 1);
        let span = read_span(c, len)?;
        let arg = |c: &mut Cursor<&[u8]>| self.arg(c, depth);
        let kind = match read_u8(c)? {
            10 => Kind::AssociatedConst(AssociatedConstProjection {
                trait_id: read_trait_id(c, self.modules)?,
                self_ty: read_type_index(c, self.types)?,
                trait_args: (0..read_len(c, MAX_TERMS)?)
                    .map(|_| read_type_index(c, self.types))
                    .collect::<Option<Vec<_>>>()?,
                name: read_symbol(c, self.symbols)?,
                trait_const_args: self.operands(c, depth)?,
            }),
            0 => Kind::Unary {
                op: read_unary(read_u8(c)?)?,
                operand: arg(c)?,
            },
            1 => Kind::Binary {
                op: read_binary(read_u8(c)?)?,
                lhs: arg(c)?,
                rhs: arg(c)?,
            },
            2 => Kind::Cast(arg(c)?),
            3 => Kind::If {
                condition: arg(c)?,
                then_value: arg(c)?,
                else_value: arg(c)?,
            },
            4 => Kind::ArrayList(self.operands(c, depth)?),
            5 => Kind::ArrayRepeat {
                value: arg(c)?,
                count: arg(c)?,
            },
            6 => Kind::Index {
                array: arg(c)?,
                index: arg(c)?,
            },
            7 => {
                let function = read_global_def(c, self.modules)?;
                let type_args = self.substitutions(c, |c| read_type_index(c, self.types))?;
                let const_args = self.substitutions(c, arg)?;
                Kind::Call {
                    function,
                    type_args,
                    const_args,
                    args: self.operands(c, depth)?,
                }
            }
            8 => {
                let scrutinee = arg(c)?;
                let mut arms = Vec::new();
                for _ in 0..read_len(c, MAX_TERMS)? {
                    let mut patterns = Vec::new();
                    for _ in 0..read_len(c, MAX_TERMS)? {
                        patterns.push(match read_u8(c)? {
                            0 => ConstPattern::Wildcard,
                            1 => ConstPattern::Value(arg(c)?),
                            2 => ConstPattern::Range {
                                start: arg(c)?,
                                end: arg(c)?,
                                inclusive: read_bool(c)?,
                            },
                            _ => return None,
                        });
                    }
                    arms.push(ConstMatchArm {
                        patterns,
                        value: arg(c)?,
                    });
                }
                Kind::Match { scrutinee, arms }
            }
            9 => Kind::Fail(read_string(c, MAX_ENTRY_BYTES)?.into()),
            _ => return None,
        };
        Some(Arc::new(ConstComputation {
            module_id,
            span,
            kind,
        }))
    }
    fn substitutions<T>(
        self,
        c: &mut Cursor<&[u8]>,
        read: impl Fn(&mut Cursor<&[u8]>) -> Option<T>,
    ) -> Option<Vec<(nia_symbol::SymbolId, T)>> {
        let mut args = Vec::new();
        for _ in 0..read_len(c, MAX_TERMS)? {
            let name = read_symbol(c, self.symbols)?;
            if args.last().is_some_and(|(previous, _)| *previous >= name) {
                return None;
            }
            args.push((name, read(c)?));
        }
        Some(args)
    }
}
fn unary_tag(op: ConstUnaryOp) -> u8 {
    match op {
        ConstUnaryOp::Neg => 0,
        ConstUnaryOp::Not => 1,
        ConstUnaryOp::BitNot => 2,
        ConstUnaryOp::RefReadOnly => 3,
        ConstUnaryOp::Ref => 4,
        ConstUnaryOp::Deref => 5,
    }
}
fn read_unary(tag: u8) -> Option<ConstUnaryOp> {
    Some(match tag {
        0 => ConstUnaryOp::Neg,
        1 => ConstUnaryOp::Not,
        2 => ConstUnaryOp::BitNot,
        3 => ConstUnaryOp::RefReadOnly,
        4 => ConstUnaryOp::Ref,
        5 => ConstUnaryOp::Deref,
        _ => return None,
    })
}
fn binary_tag(op: ConstBinaryOp) -> u8 {
    match op {
        ConstBinaryOp::Mul => 0,
        ConstBinaryOp::Div => 1,
        ConstBinaryOp::Rem => 2,
        ConstBinaryOp::Add => 3,
        ConstBinaryOp::Sub => 4,
        ConstBinaryOp::Shl => 5,
        ConstBinaryOp::Shr => 6,
        ConstBinaryOp::Lt => 7,
        ConstBinaryOp::Le => 8,
        ConstBinaryOp::Gt => 9,
        ConstBinaryOp::Ge => 10,
        ConstBinaryOp::Eq => 11,
        ConstBinaryOp::Ne => 12,
        ConstBinaryOp::BitAnd => 13,
        ConstBinaryOp::BitXor => 14,
        ConstBinaryOp::BitOr => 15,
        ConstBinaryOp::And => 16,
        ConstBinaryOp::Or => 17,
    }
}
fn read_binary(tag: u8) -> Option<ConstBinaryOp> {
    Some(match tag {
        0 => ConstBinaryOp::Mul,
        1 => ConstBinaryOp::Div,
        2 => ConstBinaryOp::Rem,
        3 => ConstBinaryOp::Add,
        4 => ConstBinaryOp::Sub,
        5 => ConstBinaryOp::Shl,
        6 => ConstBinaryOp::Shr,
        7 => ConstBinaryOp::Lt,
        8 => ConstBinaryOp::Le,
        9 => ConstBinaryOp::Gt,
        10 => ConstBinaryOp::Ge,
        11 => ConstBinaryOp::Eq,
        12 => ConstBinaryOp::Ne,
        13 => ConstBinaryOp::BitAnd,
        14 => ConstBinaryOp::BitXor,
        15 => ConstBinaryOp::BitOr,
        16 => ConstBinaryOp::And,
        17 => ConstBinaryOp::Or,
        _ => return None,
    })
}
