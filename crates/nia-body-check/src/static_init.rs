// SPDX-License-Identifier: GPL-3.0-or-later
use crate::BodyChecker;
use crate::aggregates::ConstEvalError;
use crate::literals::{
    decode_byte_char_literal, decode_byte_string_literal, decode_char_literal,
    decode_string_literal, numeric_literal_body, parse_int_literal,
};
use nia_ast::{ArrayElements, Expr, ExprKind, IndexArg};
use nia_diagnostic::{Diagnostic, codes};
use nia_ids::{GlobalDefId, InternedTyId};
use nia_local_resolve::LocalUse;
use nia_sema_ir::{BuiltinValue, ExprAdjustment};
use nia_static_ir::{StaticAddressElem, StaticDataAddress, StaticFieldInit, StaticInit};
use nia_ty::{ArrayLenTy, IntConst, TyKind};
use nia_value_resolve::ValueNameResolution;

impl<'a> BodyChecker<'a> {
    /// Lower a static initializer only when this lowering pass accepts it.
    ///
    /// The low-level lowering routines deliberately return `StaticInit::Zero`
    /// as a recovery value so aggregate traversal can continue reporting
    /// independent errors. That placeholder is not a valid product, however:
    /// publishing it would leak a fake initializer into reachability or
    /// executable Body IR. Treat both new diagnostics and any recovery value in
    /// the initializer tree as transaction failure.
    pub(crate) fn lower_global_static_init_checked(
        &mut self,
        expr: &Expr,
        ty: InternedTyId,
    ) -> Option<StaticInit> {
        // Expression checking has already visited every initializer child.
        // A rejected initializer cannot produce a valid static-data product.
        if self.is_error_recovery_ty(ty)
            || self.diagnostics.iter().any(|diagnostic| {
                diagnostic.severity() == nia_diagnostic::Severity::Error
                    && diagnostic.primary_span().is_some_and(|span| {
                        expr.span.start <= span.start && span.end <= expr.span.end
                    })
            })
        {
            return None;
        }
        let diagnostics_before = self.diagnostics.len();
        let init = self.lower_global_static_init(expr, ty);
        (self.diagnostics.len() == diagnostics_before && !Self::contains_static_recovery(&init))
            .then_some(init)
    }

    fn contains_static_recovery(init: &StaticInit) -> bool {
        match init {
            StaticInit::Zero => true,
            StaticInit::Array(values) | StaticInit::Tuple(values) | StaticInit::Vector(values) => {
                values.iter().any(Self::contains_static_recovery)
            }
            StaticInit::Repeat { value, .. } => Self::contains_static_recovery(value),
            StaticInit::Struct(fields) => fields
                .iter()
                .any(|field| Self::contains_static_recovery(&field.value)),
            StaticInit::AddrOfData(data) | StaticInit::Slice { data, .. } => match data {
                StaticDataAddress::Temporary { value, .. } => Self::contains_static_recovery(value),
                StaticDataAddress::Global { .. } => false,
            },
            StaticInit::Int(_)
            | StaticInit::Float(_)
            | StaticInit::Bool(_)
            | StaticInit::Char(_)
            | StaticInit::Byte(_)
            | StaticInit::Chars(_)
            | StaticInit::Bytes(_)
            | StaticInit::NullPtr
            | StaticInit::AddrOfFunction { .. } => false,
        }
    }

    pub(crate) fn lower_global_static_init(&mut self, expr: &Expr, ty: InternedTyId) -> StaticInit {
        self.lower_static_init_with_target(expr, ty)
    }

    /// Applies the adjustments checking recorded for `expr`, in order, as
    /// executable lowering does: an implicit address of a static or of a
    /// temporary, a function item's address, an array pointer widened to a
    /// slice. Every element of an aggregate initializer has its own expected
    /// type and plan, so this applies at every level, not only to the whole
    /// initializer.
    fn lower_static_adjusted_init(&mut self, expr: &Expr, steps: &[ExprAdjustment]) -> StaticInit {
        let Some((first, rest)) = steps.split_first() else {
            return self.lower_static_init(expr);
        };
        let init = match *first {
            ExprAdjustment::AddressOf(adjustment) => self.lower_static_address_init(
                expr,
                adjustment.source_ty,
                !adjustment.is_readonly,
                false,
            ),
            ExprAdjustment::FunctionItemToPointer(_) => self.lower_static_function_address(expr),
            step => {
                let init = self.lower_static_unadjusted_init(expr, step.source_ty());
                self.apply_static_adjustment(expr, init, step)
            }
        };
        rest.iter().fold(init, |init, step| {
            self.apply_static_adjustment(expr, init, *step)
        })
    }

    fn apply_static_adjustment(
        &mut self,
        expr: &Expr,
        init: StaticInit,
        step: ExprAdjustment,
    ) -> StaticInit {
        match (step, init) {
            // Already reported where the recovery value was produced.
            (_, StaticInit::Zero) => StaticInit::Zero,
            (ExprAdjustment::MutableToReadonly(_), init) => init,
            (ExprAdjustment::PointerArrayToSlice(adjustment), StaticInit::AddrOfData(data)) => {
                match self.static_array_len(adjustment.array_ty) {
                    Some(len) => StaticInit::Slice { data, len },
                    None => {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::TYPE_CHECK,
                            expr.span,
                            "static slice initializer has no constant array length",
                        ));
                        StaticInit::Zero
                    }
                }
            }
            _ => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "global initializer is not representable as static data yet",
                ));
                StaticInit::Zero
            }
        }
    }

    pub(crate) fn lower_static_init(&mut self, expr: &Expr) -> StaticInit {
        match &expr.kind {
            ExprKind::Integer(text) => parse_int_literal(text)
                .map(|value| StaticInit::Int(IntConst::unsigned(value)))
                .unwrap_or_else(|| {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::TYPE_CHECK,
                        expr.span,
                        format!("invalid integer literal `{text}` in static initializer"),
                    ));
                    StaticInit::Zero
                }),
            ExprKind::Float(text) => StaticInit::Float(numeric_literal_body(text).to_string()),
            ExprKind::Bool(value) => StaticInit::Bool(*value),
            ExprKind::String(literal) => self.lower_static_string_array_init(expr, literal),
            ExprKind::ByteString(literal) => {
                self.lower_static_byte_string_array_init(expr, literal)
            }
            ExprKind::Char(text) => decode_char_literal(text)
                .map(StaticInit::Char)
                .unwrap_or_else(|| {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::TYPE_CHECK,
                        expr.span,
                        format!("invalid char literal `{text}` in static initializer"),
                    ));
                    StaticInit::Char(0)
                }),
            ExprKind::ByteChar(text) => decode_byte_char_literal(text)
                .map(StaticInit::Byte)
                .unwrap_or_else(|| {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::TYPE_CHECK,
                        expr.span,
                        format!("invalid byte char literal `{text}` in static initializer"),
                    ));
                    StaticInit::Byte(0)
                }),
            ExprKind::Ident(_) | ExprKind::Qualified { .. } => {
                if let Some(BuiltinValue::Int(value)) = self.builtin_value(expr) {
                    return StaticInit::Int(*value);
                }
                if let Some(BuiltinValue::Usize(value)) = self.builtin_value(expr) {
                    return StaticInit::Int(IntConst::unsigned(*value as u128));
                }
                if let Some(value) = self.static_const_value(expr) {
                    let value_ty = self.expr_ty(expr).unwrap_or_else(|| self.error());
                    let kind = Self::const_value_kind_name(&value);
                    if let Some(init) = self.lower_static_const_value(value, value_ty) {
                        return init;
                    }
                    // The expression is a named const value whose kind has no
                    // `StaticInit` equivalent. Report it here: the recovery
                    // `Zero` below is not publishable, and without a
                    // diagnostic the caller cannot distinguish this refusal
                    // from an absent initializer, which zero-initializes.
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::TYPE_CHECK,
                        expr.span,
                        format!("const value of kind `{kind}` is not representable as static data"),
                    ));
                    return StaticInit::Zero;
                }
                // Every other name is refused, and a refusal must be
                // reported: the recovery `Zero` publishes no initializer, and
                // an absent initializer zero-initializes the static.
                self.diagnostics.push(self.static_name_refusal(expr));
                StaticInit::Zero
            }
            ExprKind::ArrayLiteral { elems } => match elems {
                ArrayElements::List(elems) => {
                    let elem_ty = self
                        .expr_ty(expr)
                        .and_then(|ty| self.static_array_elem_ty(ty));
                    StaticInit::Array(
                        elems
                            .iter()
                            .map(|elem| {
                                elem_ty
                                    .map(|ty| self.lower_static_init_with_target(elem, ty))
                                    .unwrap_or_else(|| self.lower_static_init(elem))
                            })
                            .collect(),
                    )
                }
                ArrayElements::Repeat { value, count } => StaticInit::Repeat {
                    value: Box::new(
                        self.expr_ty(expr)
                            .and_then(|ty| self.static_array_elem_ty(ty))
                            .map(|ty| self.lower_static_init_with_target(value, ty))
                            .unwrap_or_else(|| self.lower_static_init(value)),
                    ),
                    // A static is not generic, so its repeat count is a value.
                    count: match self.lower_array_repeat_count(count) {
                        ArrayLenTy::ConstValue(count) => count,
                        len => self.array_len_value(&len).unwrap_or(0),
                    },
                },
            },
            ExprKind::Tuple(elems) => {
                let elem_tys = self.expr_ty(expr).and_then(|ty| {
                    let ty = self.normalization.normalize(ty);
                    match self.interner.get(ty).cloned() {
                        Some(TyKind::Tuple(elems)) => Some(elems),
                        _ => None,
                    }
                });
                StaticInit::Tuple(
                    elems
                        .iter()
                        .enumerate()
                        .map(|(index, elem)| {
                            elem_tys
                                .as_ref()
                                .and_then(|types| types.get(index).copied())
                                .map(|ty| self.lower_static_init_with_target(elem, ty))
                                .unwrap_or_else(|| self.lower_static_init(elem))
                        })
                        .collect(),
                )
            }
            ExprKind::TypedStructLiteral { fields, .. }
            | ExprKind::QualifiedStructLiteral { fields, .. } => {
                // Static aggregate layout is always driven by the nominal type
                // recorded for the checked expression, never by field shape.
                let ty = self.expr_ty(expr).unwrap_or_else(|| self.error());
                StaticInit::Struct(
                    fields
                        .iter()
                        .map(|field| StaticFieldInit {
                            field: self.field_def_for_aggregate_ty(ty, &field.name),
                            value: self
                                .field_ty_for_aggregate_ty(ty, &field.name)
                                .map(|field_ty| {
                                    self.lower_static_init_with_target(&field.value, field_ty)
                                })
                                .unwrap_or_else(|| self.lower_static_init(&field.value)),
                        })
                        .collect(),
                )
            }
            ExprKind::Unary {
                op: nia_ast::UnaryOp::Neg,
                expr: inner,
            } if let ExprKind::Float(text) = &inner.kind => {
                StaticInit::Float(format!("-{}", numeric_literal_body(text)))
            }
            ExprKind::Unary {
                op: nia_ast::UnaryOp::Neg,
                ..
            }
            | ExprKind::Binary { .. } => match self.eval_static_const_int_expr(expr) {
                Ok(value) => StaticInit::Int(value),
                Err(ConstEvalError::Reported) => StaticInit::Zero,
                Err(ConstEvalError::Error(err)) => {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::TYPE_CHECK,
                        expr.span,
                        format!(
                            "invalid integer constant in static initializer: {}",
                            err.message
                        ),
                    ));
                    StaticInit::Zero
                }
            },
            ExprKind::Unary {
                op: nia_ast::UnaryOp::Deref,
                expr: inner,
            } => {
                let _ = inner;
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "global initializer is not representable as static data yet",
                ));
                StaticInit::Zero
            }
            ExprKind::Unary {
                op: op @ (nia_ast::UnaryOp::Ref | nia_ast::UnaryOp::RefReadOnly),
                expr: inner,
            } => {
                let pointee_ty = self
                    .expr_ty(expr)
                    .and_then(|ty| self.static_pointee_ty(ty))
                    .or_else(|| self.expr_ty(inner))
                    .unwrap_or_else(|| self.error());
                self.lower_static_address_init(
                    inner,
                    pointee_ty,
                    matches!(op, nia_ast::UnaryOp::Ref),
                    true,
                )
            }
            ExprKind::Cast { expr: inner, .. } => self.lower_static_cast_init(expr, inner),
            _ => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "global initializer is not representable as static data yet",
                ));
                StaticInit::Zero
            }
        }
    }

    fn lower_static_init_with_target(&mut self, expr: &Expr, ty: InternedTyId) -> StaticInit {
        if let Some(plan) = self.node_expr_adjustments.get(&expr.node_key).cloned() {
            return self.lower_static_adjusted_init(expr, &plan.steps);
        }
        self.lower_static_unadjusted_init(expr, ty)
    }

    /// Lowers `expr` itself, of type `ty`, before any recorded adjustment.
    fn lower_static_unadjusted_init(&mut self, expr: &Expr, ty: InternedTyId) -> StaticInit {
        match &expr.kind {
            ExprKind::Cast { expr: inner, .. } => {
                let cast_ty = self.expr_ty(expr).unwrap_or(ty);
                self.lower_static_cast_init_with_target(expr, inner, cast_ty)
            }
            _ => {
                let init = self.lower_static_init(expr);
                self.finish_static_target_init(init, ty)
            }
        }
    }

    /// Applies the checked initializer's integer signedness without changing
    /// its complete bit pattern. Explicit casts use
    /// [`Self::finish_static_cast_init`] and are the only boundary that masks
    /// to the destination width.
    fn finish_static_target_init(
        &mut self,
        init: StaticInit,
        target_ty: InternedTyId,
    ) -> StaticInit {
        let Some(TyKind::Primitive(primitive)) = self.interner.get(target_ty) else {
            return init;
        };
        let StaticInit::Int(value) = init else {
            return init;
        };
        let value = if primitive.is_signed_integer() {
            IntConst::signed_bits(value.bits())
        } else if primitive.is_integer() {
            IntConst::unsigned(value.bits())
        } else {
            return StaticInit::Int(value);
        };
        StaticInit::Int(value)
    }

    fn lower_static_string_array_init(
        &mut self,
        expr: &Expr,
        literal: &nia_ast::StringLiteral,
    ) -> StaticInit {
        decode_string_literal(literal)
            .map(StaticInit::Chars)
            .unwrap_or_else(|| {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "invalid string literal in static initializer",
                ));
                StaticInit::Chars(Vec::new())
            })
    }

    fn lower_static_byte_string_array_init(
        &mut self,
        expr: &Expr,
        literal: &nia_ast::StringLiteral,
    ) -> StaticInit {
        decode_byte_string_literal(literal)
            .map(StaticInit::Bytes)
            .unwrap_or_else(|| {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "invalid byte string literal in static initializer",
                ));
                StaticInit::Bytes(Vec::new())
            })
    }

    fn static_array_elem_ty(&mut self, ty: InternedTyId) -> Option<InternedTyId> {
        let ty = self.normalization.normalize(ty);
        match self.interner.get(ty).cloned() {
            Some(TyKind::Array { elem, .. }) => Some(elem),
            _ => None,
        }
    }

    fn eval_static_const_int_expr(&mut self, expr: &Expr) -> Result<IntConst, ConstEvalError> {
        let expr = self.eval_static_const_expr(expr)?;
        self.evaluate_const_int_expr(&expr)
    }

    fn eval_static_const_array_len_expr(&mut self, expr: &Expr) -> Result<u64, ConstEvalError> {
        let expr = self.eval_static_const_expr(expr)?;
        self.evaluate_const_array_len_expr(&expr)
    }

    fn eval_static_const_expr(
        &mut self,
        expr: &Expr,
    ) -> Result<nia_const_ir::ResolvedConstExpr, nia_const_eval::ConstError> {
        self.with_const_context(|this| {
            this.lower_const_expr(expr)
                .map_err(|err| nia_const_eval::ConstError {
                    span: err.span,
                    message: err.message,
                })
        })
    }

    fn lower_static_cast_init(&mut self, cast: &Expr, inner: &Expr) -> StaticInit {
        let init = self.lower_static_init(inner);
        let Some(target_ty) = self.expr_ty(cast) else {
            return init;
        };
        self.finish_static_cast_init(cast, init, target_ty)
    }

    fn lower_static_cast_init_with_target(
        &mut self,
        cast: &Expr,
        inner: &Expr,
        target_ty: InternedTyId,
    ) -> StaticInit {
        let init = self.lower_static_init_with_target(inner, target_ty);
        self.finish_static_cast_init(cast, init, target_ty)
    }

    fn finish_static_cast_init(
        &mut self,
        _cast: &Expr,
        init: StaticInit,
        target_ty: InternedTyId,
    ) -> StaticInit {
        let Some(TyKind::Primitive(primitive)) = self.interner.get(target_ty) else {
            return init;
        };
        let StaticInit::Int(value) = init else {
            return init;
        };
        value
            .cast_to_primitive_int(*primitive, self.target.pointer_width())
            .map(StaticInit::Int)
            .unwrap_or(StaticInit::Int(value))
    }

    /// The address of `expr`, of type `pointee_ty`: a static's storage, or
    /// any other value as a temporary. A temporary in a static initializer
    /// lives as long as the static that refers to it, so it becomes static
    /// data of its own, writable when the address is `&mut`.
    ///
    /// `adjusted` says whether `expr`'s own recorded adjustments produce the
    /// temporary's value. They do for an explicit `&expr`; for an implicit
    /// address, `expr` is the operand of its own plan's first step.
    fn lower_static_address_init(
        &mut self,
        expr: &Expr,
        pointee_ty: InternedTyId,
        mutable: bool,
        adjusted: bool,
    ) -> StaticInit {
        if let Some((function, args, const_args)) = self.static_function_address(expr) {
            return StaticInit::AddrOfFunction {
                function,
                args,
                const_args,
            };
        }
        let place = self.lower_static_place(expr);
        match place.base {
            StaticAddressBase::Global(global) => {
                StaticInit::AddrOfData(StaticDataAddress::Global {
                    global,
                    path: place.path,
                })
            }
            StaticAddressBase::Temporary => {
                let value = if adjusted {
                    self.lower_static_init_with_target(expr, pointee_ty)
                } else {
                    self.lower_static_unadjusted_init(expr, pointee_ty)
                };
                if matches!(value, StaticInit::Zero) {
                    // Already reported where the recovery value was produced.
                    return StaticInit::Zero;
                }
                StaticInit::AddrOfData(StaticDataAddress::Temporary {
                    ty: pointee_ty,
                    value: Box::new(value),
                    mutable,
                })
            }
            StaticAddressBase::Deref(span) => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    span,
                    "global address initializer cannot dereference runtime pointers",
                ));
                StaticInit::Zero
            }
        }
    }

    fn lower_static_function_address(&mut self, expr: &Expr) -> StaticInit {
        match self.static_function_address(expr) {
            Some((function, args, const_args)) => StaticInit::AddrOfFunction {
                function,
                args,
                const_args,
            },
            None => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    "function address initializer must name a function",
                ));
                StaticInit::Zero
            }
        }
    }

    fn static_pointee_ty(&mut self, ty: InternedTyId) -> Option<InternedTyId> {
        let ty = self.normalization.normalize(ty);
        match self.interner.get(ty).cloned() {
            Some(TyKind::Pointer { elem, .. }) => Some(elem),
            _ => None,
        }
    }

    fn static_array_len(&mut self, ty: InternedTyId) -> Option<u64> {
        let ty = self.normalization.normalize(ty);
        match self.interner.get(ty).cloned() {
            Some(TyKind::Array { len, .. }) => self.array_len_value(&len).ok(),
            _ => None,
        }
    }

    fn static_function_address(
        &self,
        expr: &Expr,
    ) -> Option<(GlobalDefId, Vec<InternedTyId>, Vec<nia_ty::ConstGenericArg>)> {
        self.function_reference(expr).map(|reference| {
            (
                reference.def_id,
                reference.args.clone(),
                reference.const_args.clone(),
            )
        })
    }

    fn lower_static_place(&mut self, expr: &Expr) -> StaticAddressPlace {
        let mut elems = Vec::new();
        let base = self.lower_static_place_inner(expr, &mut elems);
        StaticAddressPlace { base, path: elems }
    }

    /// A value definition named in an address: a static's storage, or a
    /// `const`, which has no storage, so its address is a temporary copy's.
    fn static_storage_base(&self, global: GlobalDefId) -> StaticAddressBase {
        if self.global_def_kind(global) == Some(nia_defs::DefKind::Global) {
            StaticAddressBase::Global(global)
        } else {
            StaticAddressBase::Temporary
        }
    }

    fn lower_static_place_inner(
        &mut self,
        expr: &Expr,
        elems: &mut Vec<StaticAddressElem>,
    ) -> StaticAddressBase {
        if self.variant_enum(expr).is_some() {
            return StaticAddressBase::Temporary;
        }
        if let Some(def_id) = self.qualified_value(expr) {
            return self.static_storage_base(def_id);
        }
        match &expr.kind {
            ExprKind::Ident(_) => match self.local_use(expr) {
                Some(LocalUse::ModuleValue) => match self.value_name(expr) {
                    Some(ValueNameResolution::Def(def_id)) => {
                        self.static_storage_base(self.global_def_id(def_id))
                    }
                    _ => StaticAddressBase::Temporary,
                },
                _ => StaticAddressBase::Temporary,
            },
            ExprKind::Unary {
                op: nia_ast::UnaryOp::Deref,
                expr,
            } => StaticAddressBase::Deref(expr.span),
            ExprKind::Field { lhs, name } | ExprKind::Qualified { lhs, name, .. } => {
                let base = self.lower_static_place_inner(lhs, elems);
                if matches!(base, StaticAddressBase::Global(_)) {
                    let lhs_ty = self.expr_ty(lhs).unwrap_or_else(|| self.error());
                    let field = self
                        .field_def_for_base_ty(lhs_ty, name)
                        .map(StaticAddressElem::Field)
                        .unwrap_or(StaticAddressElem::Error);
                    elems.push(field);
                }
                base
            }
            ExprKind::Index { lhs, index } => {
                let base = self.lower_static_place_inner(lhs, elems);
                if matches!(base, StaticAddressBase::Global(_))
                    && let IndexArg::Expr(index) = index
                {
                    elems.push(StaticAddressElem::Index(
                        self.lower_static_place_index(index),
                    ));
                }
                base
            }
            ExprKind::BracketSuffix { callee, args } => {
                if matches!(
                    self.bracket_suffix_resolution(expr),
                    Some(nia_sema_ir::BracketSuffixResolution::Index)
                ) {
                    let base = self.lower_static_place_inner(callee, elems);
                    if matches!(base, StaticAddressBase::Global(_))
                        && let Some(index) = args.first().and_then(|arg| arg.expr.as_ref())
                    {
                        elems.push(StaticAddressElem::Index(
                            self.lower_static_place_index(index),
                        ));
                    }
                    base
                } else {
                    StaticAddressBase::Temporary
                }
            }
            _ => StaticAddressBase::Temporary,
        }
    }

    fn lower_static_place_index(&mut self, expr: &Expr) -> u64 {
        match self.eval_static_const_array_len_expr(expr) {
            Ok(value) => value,
            Err(ConstEvalError::Reported) => 0,
            Err(ConstEvalError::Error(error)) => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    expr.span,
                    format!(
                        "static address index is not a valid usize constant: {}",
                        error.message
                    ),
                ));
                0
            }
        }
    }

    /// Why a name that is neither a builtin value nor a const cannot be static
    /// data. Reading another static would copy its run-time storage, which
    /// static data cannot do; its address, or a `const` holding the value, can.
    fn static_name_refusal(&self, expr: &Expr) -> Diagnostic {
        let static_value = matches!(
            self.semantic_uses.node_value_use(&expr.node_key),
            Some(nia_sema_ir::SemanticValueUse::Global(global))
                if self.global_def_kind(global) == Some(nia_defs::DefKind::Global)
        );
        if static_value {
            Diagnostic::user_error(
                codes::TYPE_CHECK,
                "a static initializer cannot read the value of another static",
            )
            .primary(expr.span, "this reads a static's storage")
            .help("put the value in a `const` and use it in both statics, or store the static's address")
            .finish()
        } else {
            Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                expr.span,
                "global initializer is not representable as static data yet",
            )
        }
    }

    fn static_const_value(&self, expr: &Expr) -> Option<nia_const_check::ConstValue> {
        if let Some(global_id) = self.global_const_use(expr) {
            return self.global_const_value(global_id);
        }
        if let Some(local_id) = self.local_const_use(expr) {
            return Some(
                self.const_eval
                    .values
                    .get(&nia_const_check::ConstKey::Local(local_id))?
                    .clone(),
            );
        }
        None
    }

    /// Names a const value kind for the refusal diagnostic.
    ///
    /// This exists so a kind without a `StaticInit` equivalent is reported by
    /// name rather than silently declined. Kinds that
    /// [`Self::lower_static_const_value`] does handle are still named, because
    /// that function can also refuse a handled kind whose target type does not
    /// match.
    fn const_value_kind_name(value: &nia_const_check::ConstValue) -> &'static str {
        match value {
            nia_const_check::ConstValue::Int(_) => "integer",
            nia_const_check::ConstValue::Float(_) => "float",
            nia_const_check::ConstValue::Bool(_) => "bool",
            nia_const_check::ConstValue::String(_) => "string",
            nia_const_check::ConstValue::Pointer(_) => "pointer",
            nia_const_check::ConstValue::Tuple(_) => "tuple",
            nia_const_check::ConstValue::Array(_) => "array",
            nia_const_check::ConstValue::Vector(_) => "vector",
            nia_const_check::ConstValue::Range(_) => "range",
            nia_const_check::ConstValue::Struct(_) => "struct",
            nia_const_check::ConstValue::Union(_) => "union",
            nia_const_check::ConstValue::Enum { .. } => "enum",
            nia_const_check::ConstValue::Optional(_) => "optional",
            nia_const_check::ConstValue::ErrorUnion(_) => "error union",
        }
    }

    fn lower_static_const_value(
        &mut self,
        value: nia_const_check::ConstValue,
        ty: InternedTyId,
    ) -> Option<StaticInit> {
        let ty = self.normalization.normalize(ty);
        match value {
            nia_const_check::ConstValue::Int(value) => {
                Some(self.finish_static_target_init(StaticInit::Int(value), ty))
            }
            nia_const_check::ConstValue::Float(value) => Some(StaticInit::Float(value.to_string())),
            nia_const_check::ConstValue::Bool(value) => Some(StaticInit::Bool(value)),
            nia_const_check::ConstValue::Array(values) => {
                let TyKind::Array { elem, .. } = self.interner.get(ty).cloned()? else {
                    return None;
                };
                Some(StaticInit::Array(
                    values
                        .into_iter()
                        .map(|value| self.lower_static_const_value(value, elem))
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            nia_const_check::ConstValue::Tuple(values) => {
                let TyKind::Tuple(elems) = self.interner.get(ty).cloned()? else {
                    return None;
                };
                if elems.len() != values.len() {
                    return None;
                }
                Some(StaticInit::Tuple(
                    values
                        .into_iter()
                        .zip(elems)
                        .map(|(value, elem_ty)| self.lower_static_const_value(value, elem_ty))
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            nia_const_check::ConstValue::Vector(values) => {
                let TyKind::Vector { elem, lanes } = self.interner.get(ty).cloned()? else {
                    return None;
                };
                if usize::try_from(lanes).ok()? != values.len() {
                    return None;
                }
                let lane_ty = self.interner.primitive(elem);
                Some(StaticInit::Vector(
                    values
                        .into_iter()
                        .map(|value| self.lower_static_const_value(value, lane_ty))
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            nia_const_check::ConstValue::Struct(values) => {
                let TyKind::Nominal { def_id, .. } = self.interner.get(ty).cloned()? else {
                    return None;
                };
                if self.is_union_def(def_id) {
                    return None;
                }
                Some(StaticInit::Struct(
                    values
                        .into_iter()
                        .map(|(name, value)| {
                            let field_ty = self.field_ty_for_aggregate_ty(ty, &name)?;
                            Some(StaticFieldInit {
                                field: self.field_def_for_aggregate_ty(ty, &name),
                                value: self.lower_static_const_value(value, field_ty)?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            _ => None,
        }
    }
}

struct StaticAddressPlace {
    base: StaticAddressBase,
    path: Vec<StaticAddressElem>,
}

enum StaticAddressBase {
    /// A static's storage.
    Global(GlobalDefId),
    /// A place behind a pointer dereference, at this span; static data cannot
    /// read run-time pointers.
    Deref(nia_span::Span),
    /// Not a place: the value is a temporary.
    Temporary,
}
