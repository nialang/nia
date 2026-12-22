// SPDX-License-Identifier: GPL-3.0-or-later
//! Statement order, lexical prefixes and storage projections for checked bodies.
use super::{
    Arithmetic, EncodeError, Encoder, GlobalDefId, Input, InternedTyId, MAX_VALUE_PARTS, Op, TyKind,
};
use nia_body_ir::{
    PlaceBase, PlaceElem, TypedBody, TypedExpr, TypedExprKind, TypedForIn, TypedLocalKind,
    TypedPatternKind, TypedPlace, TypedStmtKind,
};
use nia_package_metadata::library::template::RangeKind;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BodyKind {
    Function,
    Block,
    While,
    ForRange {
        kind: RangeKind,
        item: Option<nia_ids::LocalId>,
    },
    Loop,
}

pub(super) fn exit<'a>(
    stmt: &'a TypedStmtKind,
    stack: &mut Vec<Input<'a>>,
) -> Result<(), EncodeError> {
    let op = match stmt {
        TypedStmtKind::Break => Op::Break,
        TypedStmtKind::Continue => Op::Continue,
        TypedStmtKind::Return(value) => {
            stack.push(match value {
                Some(value) => Input::Expr(value),
                None => Input::Emit(Op::Tuple { fields: 0 }),
            });
            Op::Return
        }
        _ => return Err("expected a control transfer in template statement arm".into()),
    };
    stack.push(Input::Emit(op));
    Ok(())
}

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
    // Range syntax replays the toolchain's Iterable/Iterator pair. An
    // arbitrary provider iterator must not silently become a std range.
    fn for_range<'a>(
        &self,
        node: &'a TypedForIn,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<(), EncodeError> {
        const UNSUPPORTED: &str =
            "unsupported iterator loop in templates: expected a direct standard integer range";
        let TypedExprKind::Range(range) = &node.iter.kind else {
            return Err(UNSUPPORTED.into());
        };
        let Some(start) = range.start.as_deref() else {
            return Err(UNSUPPORTED.into());
        };
        let (kind, name) = match (range.inclusive, range.end.is_some()) {
            (true, true) => (RangeKind::Inclusive, "RangeInclusive"),
            (false, true) => (RangeKind::Exclusive, "Range"),
            (false, false) => (RangeKind::From, "RangeFrom"),
            _ => return Err(UNSUPPORTED.into()),
        };
        if node.iter.ty != node.iterable_self_ty
            || !matches!((self.kind)(node.item_ty), Some(TyKind::Primitive(p)) if p.is_integer())
            || start.ty != node.item_ty
            || range
                .end
                .as_deref()
                .is_some_and(|end| end.ty != node.item_ty)
        {
            return Err(UNSUPPORTED.into());
        }
        self.check_range_iterator(node, name)?;
        let item = match &node.pattern.kind {
            TypedPatternKind::Bind { local_id, .. } => Some(*local_id),
            TypedPatternKind::Wildcard => None,
            _ => return Err("unsupported template range pattern".into()),
        };
        stack.push(Input::Expr(start));
        if let Some(end) = range.end.as_deref() {
            stack.push(Input::Expr(end));
        }
        stack.push(Input::Body(&node.body, BodyKind::ForRange { kind, item }));
        Ok(())
    }

    fn check_range_iterator(&self, node: &TypedForIn, name: &str) -> Result<(), EncodeError> {
        const ITERATOR: &str = "expected the standard integer range iterator in templates";
        let Some(TyKind::Nominal {
            def_id,
            args,
            const_args,
        }) = (self.kind)(node.iterator_ty)
        else {
            return Err(ITERATOR.into());
        };
        let db = self.definitions.db;
        let graph = db.db.get(super::ModuleGraphQuery)?;
        let module = graph.get(def_id.module_id).ok_or(ITERATOR)?;
        let [iter, range] = module.module_path.segments.as_slice() else {
            return Err(ITERATOR.into());
        };
        let root = graph.std_package_root().ok_or(ITERATOR)?;
        if args.as_slice() != [node.item_ty]
            || !const_args.is_empty()
            || graph.current_package_root(def_id.module_id) != Some(root)
            || db.source_symbol_text(*iter).as_deref() != Some("iter")
            || db.source_symbol_text(*range).as_deref() != Some("range")
            || db
                .source_definitions(def_id.module_id)?
                .defs
                .get(def_id.def_id)
                .and_then(|def| db.source_symbol_text(def.name))
                .as_deref()
                != Some(name)
        {
            return Err(ITERATOR.into());
        }
        Ok(())
    }

    // Schedule in source order. Reverse traversal starts with all locals
    // visible to the tail, then retracts each binding before its initializer.
    pub(super) fn block<'a>(
        &self,
        body: &'a TypedBody,
        kind: BodyKind,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<(), EncodeError> {
        let statements = &body.stmts;
        let tail = match body.tail.as_deref() {
            Some(expr) => Some(Input::Expr(expr)),
            None if matches!((self.kind)(body.ty), Some(TyKind::Tuple(fields)) if fields.is_empty()) => {
                Some(Input::Emit(Op::Tuple { fields: 0 }))
            }
            None if matches!(
                (self.kind)(body.ty),
                Some(TyKind::Primitive(super::PrimitiveTy::Never))
            ) =>
            {
                None
            }
            None => return Err("expected a template block result".into()),
        };
        if statements.is_empty() && kind == BodyKind::Function {
            stack.push(tail.ok_or("missing template function result")?);
            return Ok(());
        }
        if statements.len() > MAX_VALUE_PARTS / 2 {
            return Err("too many template statements".into());
        }
        let (start, end) = match kind {
            BodyKind::Block | BodyKind::Function => (Op::Block, Op::EndBlock),
            BodyKind::While => (Op::While, Op::EndLoop),
            BodyKind::Loop => (Op::Loop, Op::EndLoop),
            BodyKind::ForRange { kind, item } => (
                Op::ForRange {
                    range: kind,
                    bind: item.is_some(),
                },
                Op::EndLoop,
            ),
        };
        let mut locals = Vec::new();
        if let BodyKind::ForRange { item: Some(id), .. } = kind {
            locals.push(id);
            stack.push(Input::Prefix {
                op: start,
                base: self.locals.ids.len(),
            });
        } else {
            stack.push(Input::Emit(start));
        }
        for (index, stmt) in statements.iter().enumerate() {
            // A final diverging expression is the result, even when written
            // with a semicolon. Never append a fabricated unit after an exit.
            let terminal = tail.is_none() && index + 1 == statements.len();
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
                TypedStmtKind::Expr(expr) => effect(
                    expr,
                    if terminal {
                        Effect::Tail
                    } else {
                        Effect::Statement
                    },
                    stack,
                )?,
                TypedStmtKind::Defer(expr) => effect(expr, Effect::Deferred, stack)?,
                TypedStmtKind::While(node) => {
                    stack.push(Input::Expr(&node.cond));
                    stack.push(Input::Body(&node.body, BodyKind::While));
                }
                TypedStmtKind::Loop(node) => {
                    stack.push(Input::Body(&node.body, BodyKind::Loop));
                }
                TypedStmtKind::Break | TypedStmtKind::Continue | TypedStmtKind::Return(_) => {
                    exit(&stmt.kind, stack)?
                }
                TypedStmtKind::ForIn(node) => self.for_range(node, stack)?,
                TypedStmtKind::PatternBinding(_) => {
                    return Err("unsupported template binding pattern".into());
                }
            }
        }
        stack.extend(tail);
        stack.push(Input::Enter(locals));
        stack.push(Input::Emit(end));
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

#[derive(PartialEq, Eq)]
enum Effect {
    Statement,
    Tail,
    Deferred,
}

// Assignment and discard are statement records. Give them a unit block
// when the whole effect must be delayed, including its place projections.
fn effect<'a>(
    expr: &'a TypedExpr,
    effect: Effect,
    stack: &mut Vec<Input<'a>>,
) -> Result<(), EncodeError> {
    let wrapped = effect == Effect::Deferred
        && matches!(
            expr.kind,
            TypedExprKind::Assign { .. } | TypedExprKind::Discard(_)
        );
    if wrapped {
        stack.push(Input::Emit(Op::Block));
    }
    match &expr.kind {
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
            if effect == Effect::Statement {
                stack.push(Input::Emit(Op::Statement));
            }
        }
    }
    if wrapped {
        stack.push(Input::Emit(Op::Tuple { fields: 0 }));
        stack.push(Input::Emit(Op::EndBlock));
    }
    if effect == Effect::Deferred {
        stack.push(Input::Emit(Op::Defer));
    }
    Ok(())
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
