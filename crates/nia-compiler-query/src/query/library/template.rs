// SPDX-License-Identifier: GPL-3.0-or-later
use nia_body_ir::{TypedBody, TypedExprKind, TypedLocalKind, TypedStmtKind};
use nia_ids::InternedTyId;
use nia_item_signatures::{FunctionSignature, GenericParamSignatureKind};
use nia_package_metadata::library::{
    MAX_VALUE_PARTS,
    template::{Binder, Op, Template, TypeOp},
};
use nia_ty::{ArrayLenTy, ConstGenericValue, PrimitiveTy, TyKind};

pub(super) fn extract<'a>(
    name: &str,
    sig: &FunctionSignature,
    body: &TypedBody,
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
) -> Result<Template, &'static str> {
    if sig.generic_params.is_empty()
        || !sig.has_body
        || sig.is_const
        || sig.is_extern
        || sig.is_variadic
        || !sig.attributes.is_empty()
        || !sig.where_predicates.is_empty()
    {
        return Err("expected an unconstrained generic runtime definition");
    }
    let binders = sig
        .generic_params
        .iter()
        .map(|p| match p.kind {
            GenericParamSignatureKind::Type => Ok(Binder::Type),
            GenericParamSignatureKind::Const { ty }
                if matches!(kind(ty), Some(TyKind::Primitive(PrimitiveTy::Usize))) =>
            {
                Ok(Binder::Usize)
            }
            _ => Err("expected a type or usize binder"),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let binder = |key| {
        sig.generic_params
            .iter()
            .position(|p| p.name == key)
            .map(|i| i as u32)
            .ok_or("unknown binder")
    };
    let encode = |root| {
        let mut stack = vec![root];
        let mut ops = Vec::new();
        while let Some(ty) = stack.pop() {
            if ops.len() >= MAX_VALUE_PARTS {
                return Err("type too large");
            }
            ops.push(match kind(ty) {
                Some(TyKind::GenericParam(name)) => TypeOp::Param {
                    index: binder(*name)?,
                },
                Some(TyKind::Primitive(p)) => TypeOp::Primitive {
                    ty: super::scalar(*p).ok_or("unsupported primitive")?,
                },
                Some(TyKind::Tuple(fields)) if fields.len() <= 64 => {
                    stack.extend(fields.iter().copied());
                    TypeOp::Tuple {
                        fields: fields.len() as u32,
                    }
                }
                Some(TyKind::Array { elem, len }) => {
                    stack.push(*elem);
                    match len {
                        ArrayLenTy::ConstValue(length) => TypeOp::Array { length: *length },
                        ArrayLenTy::GenericParam(name) => TypeOp::BoundArray {
                            index: binder(*name)?,
                        },
                        _ => return Err("unsupported array length"),
                    }
                }
                _ => return Err("unsupported parameter or result type"),
            });
        }
        ops.reverse();
        Ok(ops)
    };
    let parameters = sig
        .params
        .iter()
        .map(|p| encode(p.ty))
        .collect::<Result<Vec<_>, _>>()?;
    let result = encode(sig.return_type)?;
    let params = body
        .locals
        .iter()
        .filter(|l| l.kind == TypedLocalKind::Param)
        .collect::<Vec<_>>();
    if params.len() != sig.params.len() {
        return Err("missing parameter binding");
    }
    let expr = match (body.stmts.as_slice(), body.tail.as_deref()) {
        ([], Some(expr))
        | (
            [
                nia_body_ir::TypedStmt {
                    kind: TypedStmtKind::Return(Some(expr)),
                    ..
                },
            ],
            None,
        ) => expr,
        _ => return Err("expected a single result expression"),
    };
    let mut stack = vec![expr];
    let mut ops = Vec::new();
    while let Some(expr) = stack.pop() {
        if ops.len() >= MAX_VALUE_PARTS {
            return Err("body too large");
        }
        ops.push(match &expr.kind {
            TypedExprKind::Local(id) => Op::Argument {
                index: params
                    .iter()
                    .position(|p| p.id == *id)
                    .ok_or("missing argument")? as u32,
            },
            TypedExprKind::ConstGeneric(arg) => match &arg.value {
                ConstGenericValue::GenericParam(name) => Op::Constant {
                    index: binder(*name)?,
                },
                _ => return Err("unsupported const expression"),
            },
            TypedExprKind::Tuple(fields) if fields.len() <= 64 => {
                stack.extend(fields);
                Op::Tuple {
                    fields: fields.len() as u32,
                }
            }
            TypedExprKind::TupleField { lhs, index } => {
                stack.push(lhs);
                Op::Field {
                    index: *index as u32,
                }
            }
            TypedExprKind::Index { lhs, index } => {
                stack.push(lhs);
                stack.push(index);
                Op::Index
            }
            _ => return Err("unsupported expression or external dependency"),
        });
    }
    ops.reverse();
    Ok(Template {
        name: name.into(),
        binders,
        parameters,
        result,
        body: ops,
    })
}
