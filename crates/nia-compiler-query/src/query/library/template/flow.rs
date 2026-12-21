// SPDX-License-Identifier: GPL-3.0-or-later
//! Statement order, lexical prefixes and storage projections for checked bodies.
use super::{
    Arithmetic, EncodeError, Encoder, GlobalDefId, Input, InternedTyId, MAX_VALUE_PARTS, Op, TyKind,
};
use nia_body_ir::{
    PlaceBase, PlaceElem, TypedBody, TypedExpr, TypedExprKind, TypedLocalKind, TypedPlace,
    TypedStmtKind,
};

#[derive(Default)]
pub(super) struct Locals {
    pub(super) ids: Vec<nia_ids::LocalId>,
    borrowed_self: Option<nia_ids::LocalId>,
}

impl Locals {
    pub(super) fn for_body(
        sig: &nia_item_signatures::FunctionSignature,
        body: &TypedBody,
    ) -> Result<Self, EncodeError> {
        let ids: Vec<_> = body
            .locals
            .iter()
            .filter(|l| l.kind == TypedLocalKind::Param)
            .map(|l| l.id)
            .collect();
        if ids.len() != sig.params.len() {
            return Err("missing parameter binding".into());
        }
        let borrowed_self = match sig.params.first().and_then(|p| p.receiver) {
            Some(nia_ids::ReceiverKind::Ref | nia_ids::ReceiverKind::RefReadOnly) => Some(ids[0]),
            _ => None,
        };
        Ok(Self { ids, borrowed_self })
    }

    // Named field reads contain the implicit dereference in BIR. A store
    // already projects directly from the receiver's local slot.
    pub(super) fn field_base<'a>(&self, lhs: &'a TypedExpr) -> &'a TypedExpr {
        if let TypedExprKind::Unary {
            op: nia_ast::UnaryOp::Deref,
            expr,
        } = &lhs.kind
            && let TypedExprKind::Local(id) = &expr.kind
            && self.borrowed_self == Some(*id)
        {
            return expr;
        }
        lhs
    }
}

impl<'ty, F: Fn(InternedTyId) -> Option<&'ty TyKind>> Encoder<'_, '_, F> {
    // Schedule in source order. Reverse traversal starts with all locals
    // visible to the tail, then retracts each binding before its initializer.
    pub(super) fn block<'a>(
        &self,
        body: &'a TypedBody,
        function: bool,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<(), EncodeError> {
        let (statements, tail) = match (body.stmts.as_slice(), body.tail.as_deref()) {
            (
                [
                    stmts @ ..,
                    nia_body_ir::TypedStmt {
                        kind: TypedStmtKind::Return(value),
                        ..
                    },
                ],
                None,
            ) if function => (stmts, value.as_ref()),
            other => other,
        };
        let tail = match tail {
            Some(expr) => Input::Expr(expr),
            None if matches!((self.kind)(body.ty), Some(TyKind::Tuple(fields)) if fields.is_empty()) => {
                Input::Emit(Op::Tuple { fields: 0 })
            }
            None => return Err("expected a block result or final function return".into()),
        };
        if statements.is_empty() && function {
            stack.push(tail);
            return Ok(());
        }
        if statements.len() > MAX_VALUE_PARTS / 2 {
            return Err("too many template statements".into());
        }
        let mut locals = Vec::new();
        stack.push(Input::Emit(Op::Block));
        for stmt in statements {
            match &stmt.kind {
                TypedStmtKind::Binding(binding) => {
                    let value = binding
                        .value
                        .as_ref()
                        .ok_or("expected a template initializer")?;
                    stack.push(Input::Type(binding.ty));
                    stack.push(Input::Expr(value));
                    stack.push(Input::Prefix {
                        op: Op::Let {
                            mutable: binding.is_mutable,
                        },
                        base: self.locals.ids.len() + locals.len(),
                    });
                    locals.push(binding.local_id);
                }
                TypedStmtKind::Expr(expr) => match &expr.kind {
                    TypedExprKind::Assign { place, op, rhs } => {
                        stack.push(Input::Place(place));
                        stack.push(Input::Expr(rhs));
                        stack.push(Input::Emit(assignment(*op)?));
                    }
                    TypedExprKind::Discard(value) => {
                        stack.push(Input::Expr(value));
                        stack.push(Input::Emit(Op::Discard));
                    }
                    _ => {
                        stack.push(Input::Expr(expr));
                        stack.push(Input::Emit(Op::Statement));
                    }
                },
                TypedStmtKind::Return(_) => {
                    return Err("expected a block result or final function return".into());
                }
                _ => return Err("unsupported template statement".into()),
            }
        }
        stack.push(tail);
        stack.push(Input::Enter(locals));
        stack.push(Input::Emit(Op::EndBlock));
        Ok(())
    }

    // BIR inserts the readonly pointer view for a call from an &mut self
    // method to an &self method. Dispatch recreates it from the signature.
    pub(super) fn receiver<'a>(
        &self,
        receiver: &'a TypedExpr,
        kind: nia_ids::ReceiverKind,
    ) -> &'a TypedExpr {
        if kind == nia_ids::ReceiverKind::RefReadOnly
            && let TypedExprKind::Cast { expr, ty } = &receiver.kind
            && let TypedExprKind::Local(id) = &expr.kind
            && self.locals.borrowed_self == Some(*id)
            && let (
                Some(TyKind::Pointer {
                    elem: source,
                    is_readonly: false,
                }),
                Some(TyKind::Pointer {
                    elem: target,
                    is_readonly: true,
                }),
            ) = ((self.kind)(expr.ty), (self.kind)(*ty))
            && source == target
        {
            return expr;
        }
        receiver
    }

    pub(super) fn local(&self, id: nia_ids::LocalId) -> Result<Op, EncodeError> {
        Ok(Op::Argument {
            index: self
                .locals
                .ids
                .iter()
                .position(|p| *p == id)
                .ok_or("missing argument")? as u32,
        })
    }

    pub(super) fn field(&mut self, field: GlobalDefId) -> Result<Op, EncodeError> {
        let db = self.definitions.db;
        let owner = db
            .source_definitions(field.module_id)?
            .defs
            .get(field.def_id)
            .and_then(|def| def.parent)
            .ok_or("missing template field owner")?;
        let (slot, header) = self.definitions.nominals.reference(
            db,
            GlobalDefId {
                module_id: field.module_id,
                def_id: owner,
            },
        )?;
        Ok(Op::StructField {
            slot,
            index: header.member(field)?,
        })
    }

    pub(super) fn place<'a>(
        &mut self,
        place: &'a TypedPlace,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<(), EncodeError> {
        let PlaceBase::Local(id) = place.base else {
            return Err("expected a local template assignment target".into());
        };
        if place.elems.len() >= MAX_VALUE_PARTS {
            return Err("template place too large".into());
        }
        stack.push(Input::Emit(self.local(id)?));
        for elem in &place.elems {
            let op = match elem {
                PlaceElem::Field(field) => self.field(*field)?,
                PlaceElem::TupleField(index) => Op::TupleField {
                    index: *index as u32,
                },
                PlaceElem::Index(index) => {
                    stack.push(Input::Expr(index));
                    Op::Index
                }
                PlaceElem::Error => return Err("invalid template projection".into()),
            };
            stack.push(Input::Emit(op));
        }
        Ok(())
    }
}

fn assignment(op: nia_ast::AssignOp) -> Result<Op, EncodeError> {
    use nia_ast::AssignOp;
    let op = match op {
        AssignOp::Assign => return Ok(Op::Assign),
        AssignOp::Add => Arithmetic::Add,
        AssignOp::Sub => Arithmetic::Sub,
        AssignOp::Mul => Arithmetic::Mul,
        AssignOp::Div => Arithmetic::Div,
        AssignOp::Rem => Arithmetic::Rem,
        _ => return Err("unsupported template assignment operator".into()),
    };
    Ok(Op::CompoundAssign { op })
}
