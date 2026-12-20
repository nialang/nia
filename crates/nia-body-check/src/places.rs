// SPDX-License-Identifier: GPL-3.0-or-later
use crate::BodyChecker;
use nia_ast::{Expr, ExprKind, IndexArg, SliceRange, UnaryOp};
use nia_defs::{DefId, DefKind};
use nia_diagnostic::{Diagnostic, SuggestionApplicability, codes};
use nia_ids::{BuiltinTraitMethod, InternedTyId};
use nia_local_resolve::{LocalKind, LocalUse};
use nia_sema_ir::BracketSuffixResolution;
use nia_span::Span;
use nia_symbol::known;
use nia_ty::{BuiltinTrait, PrimitiveTy, RangeTyKind, TraitId, TyKind};
use nia_value_resolve::ValueNameResolution;

pub(crate) enum PlaceFailure {
    Storage(&'static str),
    Obligation {
        self_ty: InternedTyId,
        trait_id: BuiltinTrait,
        args: Vec<InternedTyId>,
        resolution: nia_trait_solve::TraitObligationResolution,
    },
}

impl<'a> BodyChecker<'a> {
    fn place_trait_failure(
        &mut self,
        self_ty: InternedTyId,
        trait_id: BuiltinTrait,
        args: Vec<InternedTyId>,
    ) -> PlaceFailure {
        let resolution = self.current_context_explain_trait_obligation_with_const_args(
            self_ty,
            TraitId::Builtin(trait_id),
            args.clone(),
            Vec::new(),
        );
        PlaceFailure::Obligation {
            self_ty,
            trait_id,
            args,
            resolution,
        }
    }

    fn report_place_failure(
        &mut self,
        span: Span,
        context: &str,
        property: &str,
        reason: PlaceFailure,
    ) {
        let diagnostic = match reason {
            PlaceFailure::Storage(reason) => Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                span,
                format!("{context} is not {property}: {reason}"),
            ),
            PlaceFailure::Obligation {
                self_ty,
                trait_id,
                args,
                resolution,
            } => {
                let kind = match resolution {
                    nia_trait_solve::TraitObligationResolution::Failed(failure) => {
                        crate::type_support::trait_obligation_explanation_kind(failure)
                    }
                    nia_trait_solve::TraitObligationResolution::Satisfied(_)
                    | nia_trait_solve::TraitObligationResolution::Unavailable => return,
                };
                let explanation = nia_diagnostic::explain_trait_obligation(
                    &self.ty_name(self_ty),
                    &self.builtin_trait_ty_name(trait_id, &args),
                    kind,
                );
                let summary = format!("{context} is not {property}: {}", explanation.summary);
                Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                    .primary(span, summary)
                    .note(explanation.note)
                    .help(explanation.help)
                    .finish()
            }
        };
        self.diagnostics.push(diagnostic);
    }

    pub(crate) fn check_assignment_lhs(&mut self, expr: &Expr) -> InternedTyId {
        let ty = match &expr.kind {
            ExprKind::Field { lhs, name } => {
                let lhs_ty = self.check_assignment_lhs(lhs);
                self.field_access_type_from_lhs_ty(expr.span, lhs_ty, name)
            }
            ExprKind::TupleField { lhs, index } => {
                let lhs_ty = self.check_assignment_lhs(lhs);
                self.tuple_field_type(expr.span, lhs_ty, *index)
            }
            ExprKind::Index {
                lhs,
                index: IndexArg::Expr(index),
            } => {
                let lhs_ty = self.check_assignment_lhs(lhs);
                let index_ty =
                    self.check_index_expr_for_trait(lhs_ty, BuiltinTrait::IndexMut, index);
                let index_ty = self.expr_ty(index).unwrap_or(index_ty);
                if index_ty == self.error() {
                    return self.error();
                }
                self.index_result_type_for_write_index(expr.span, lhs_ty, index_ty)
            }
            ExprKind::BracketSuffix { callee, args } if self.bracket_suffix_is_index(expr) => {
                let lhs_ty = self.check_assignment_lhs(callee);
                if let Some(index) = args.first().and_then(|arg| arg.expr.as_ref()) {
                    let index_ty =
                        self.check_index_expr_for_trait(lhs_ty, BuiltinTrait::IndexMut, index);
                    let index_ty = self.expr_ty(index).unwrap_or(index_ty);
                    if index_ty == self.error() {
                        return self.error();
                    }
                    self.index_result_type_for_write_index(expr.span, lhs_ty, index_ty)
                } else {
                    self.check_expr(expr)
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr: inner,
            } => {
                let inner_ty = self.check_expr(inner);
                self.deref_result_type_for_write(expr.span, inner_ty)
            }
            _ => self.check_expr(expr),
        };
        self.record_expr_node_type(expr, ty);
        ty
    }

    pub(crate) fn assignable_expr_type(&mut self, expr: &Expr) -> InternedTyId {
        let ty = self.expr_ty(expr).unwrap_or_else(|| self.error());
        match &expr.kind {
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr: inner,
            } => {
                let Some(inner_ty) = self.expr_ty(inner) else {
                    return ty;
                };
                self.record_builtin_trait_method_ref(
                    BuiltinTraitMethod::DerefMut,
                    inner_ty,
                    Vec::new(),
                );
                let target = self.interner.intern(TyKind::Projection {
                    self_ty: inner_ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::DerefMut),
                    trait_args: Vec::new(),
                    trait_const_args: Vec::new(),
                    name: known::TARGET,
                });
                self.normalize_projection(target)
            }
            ExprKind::Index {
                lhs,
                index: IndexArg::Expr(index),
            } => {
                let Some(lhs_ty) = self.expr_ty(lhs) else {
                    return ty;
                };
                let Some(index_ty) = self.expr_ty(index) else {
                    return ty;
                };
                self.record_builtin_trait_method_ref(
                    BuiltinTraitMethod::IndexMut,
                    lhs_ty,
                    vec![index_ty],
                );
                let output = self.interner.intern(TyKind::Projection {
                    self_ty: lhs_ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::IndexMut),
                    trait_args: vec![index_ty],
                    trait_const_args: Vec::new(),
                    name: known::OUTPUT,
                });
                self.normalize_projection(output)
            }
            ExprKind::BracketSuffix { callee, args } if self.bracket_suffix_is_index(expr) => {
                let Some(index) = args.first().and_then(|arg| arg.expr.as_ref()) else {
                    return ty;
                };
                let Some(lhs_ty) = self.expr_ty(callee) else {
                    return ty;
                };
                let Some(index_ty) = self.expr_ty(index) else {
                    return ty;
                };
                self.record_builtin_trait_method_ref(
                    BuiltinTraitMethod::IndexMut,
                    lhs_ty,
                    vec![index_ty],
                );
                let output = self.interner.intern(TyKind::Projection {
                    self_ty: lhs_ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::IndexMut),
                    trait_args: vec![index_ty],
                    trait_const_args: Vec::new(),
                    name: known::OUTPUT,
                });
                self.normalize_projection(output)
            }
            _ => ty,
        }
    }

    pub(crate) fn check_assignable(&mut self, expr: &Expr, context: &str) {
        if self.expr_ty(expr) == Some(self.error()) {
            return;
        }
        if let Some(reason) = self.not_assignable_reason(expr) {
            if let Some(failure) = self.values.node_unresolved_usings.get(&expr.node_key) {
                self.diagnostics
                    .push(self.unresolved_using_diagnostic(expr, failure.clone()));
                return;
            }
            self.report_place_failure(expr.span, context, "assignable", reason);
        }
    }

    pub(crate) fn check_reference_target(&mut self, expr: &Expr, context: &str, is_readonly: bool) {
        let ty = self.expr_ty(expr);
        self.check_reference_target_with_ty(expr, context, is_readonly, ty);
    }

    pub(crate) fn check_reference_target_with_ty(
        &mut self,
        expr: &Expr,
        context: &str,
        is_readonly: bool,
        ty: Option<InternedTyId>,
    ) {
        if ty == Some(self.error()) {
            return;
        }
        let reason = if self.is_place_expr(expr) {
            if is_readonly {
                self.not_addressable_reason(expr)
            } else {
                self.not_assignable_reason(expr)
            }
        } else {
            self.not_materializable_reason(ty)
                .map(PlaceFailure::Storage)
        };
        if let Some(reason) = reason {
            if let Some(failure) = self.values.node_unresolved_usings.get(&expr.node_key) {
                self.diagnostics
                    .push(self.unresolved_using_diagnostic(expr, failure.clone()));
                return;
            }
            let property = if is_readonly {
                "addressable"
            } else {
                "assignable"
            };
            self.report_place_failure(expr.span, context, property, reason);
        }
    }

    pub(crate) fn not_materializable_reason(
        &self,
        ty: Option<InternedTyId>,
    ) -> Option<&'static str> {
        let Some(ty) = ty else {
            return Some("expression type is not known");
        };
        if self.is_invalid_temporary_type(ty) {
            Some("temporary cannot have an uninhabited type")
        } else {
            None
        }
    }

    pub(crate) fn not_addressable_reason(&mut self, expr: &Expr) -> Option<PlaceFailure> {
        if self.qualified_value(expr).is_some() {
            return None;
        }
        match &expr.kind {
            ExprKind::Ident(_) | ExprKind::SelfValue => match self.local_use(expr) {
                Some(LocalUse::Local(_))
                | Some(LocalUse::Static(_))
                | Some(LocalUse::ModuleValue) => None,
                Some(LocalUse::Module) => Some(PlaceFailure::Storage(
                    "module namespace is not a value place",
                )),
                Some(LocalUse::TypePrefix) => {
                    Some(PlaceFailure::Storage("type prefix is not a value place"))
                }
                Some(LocalUse::Uncaptured(_)) => {
                    Some(PlaceFailure::Storage("closure does not capture this local"))
                }
                Some(LocalUse::Unresolved) | None => {
                    Some(PlaceFailure::Storage("name is unresolved"))
                }
            },
            ExprKind::Field { lhs, .. } | ExprKind::TupleField { lhs, .. } => {
                self.not_addressable_reason(lhs)
            }
            ExprKind::Index { lhs, index } => match index {
                IndexArg::Expr(_) if self.indirect_index_base(lhs).is_some() => None,
                IndexArg::Expr(_) => self.not_addressable_reason(lhs),
                IndexArg::Range(_) => Some(PlaceFailure::Storage(
                    "range index must be taken as a slice pointer",
                )),
            },
            ExprKind::BracketSuffix { callee, .. } if self.bracket_suffix_is_index(expr) => {
                if self.indirect_index_base(callee).is_some() {
                    None
                } else {
                    self.not_addressable_reason(callee)
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr: inner,
            } => self.deref_addressable_reason(inner),
            _ => Some(PlaceFailure::Storage("expression is not a place")),
        }
    }

    fn deref_addressable_reason(&mut self, expr: &Expr) -> Option<PlaceFailure> {
        let ty = self.expr_runtime_ty(expr);
        self.record_trait_provider_demand(ty, TraitId::Builtin(BuiltinTrait::Deref), &[]);
        let has_deref = self.current_context_proves_trait_obligation(
            ty,
            TraitId::Builtin(BuiltinTrait::Deref),
            Vec::new(),
        );
        match self.interner.get(ty) {
            Some(_) if self.is_error_recovery_ty(ty) => None,
            Some(_) if has_deref => None,
            Some(_) => Some(self.place_trait_failure(ty, BuiltinTrait::Deref, Vec::new())),
            None => Some(PlaceFailure::Storage("pointer type is not known")),
        }
    }

    pub(crate) fn not_assignable_reason(&mut self, expr: &Expr) -> Option<PlaceFailure> {
        if self.qualified_value(expr).is_some() {
            return Some(PlaceFailure::Storage(
                "cross-module value is not assignable",
            ));
        }
        match &expr.kind {
            ExprKind::Ident(_) | ExprKind::SelfValue => self
                .ident_not_assignable_reason(expr)
                .map(PlaceFailure::Storage),
            ExprKind::Field { lhs, .. } | ExprKind::TupleField { lhs, .. } => {
                self.not_assignable_reason(lhs)
            }
            ExprKind::Index { lhs, index } => match index {
                IndexArg::Range(_) => Some(PlaceFailure::Storage(
                    "range index must be taken as a slice pointer",
                )),
                IndexArg::Expr(index) if self.indirect_index_base(lhs).is_some() => {
                    self.index_write_not_assignable_reason(lhs, index)
                }
                IndexArg::Expr(index) => self
                    .not_assignable_reason(lhs)
                    .or_else(|| self.index_write_not_assignable_reason(lhs, index)),
            },
            ExprKind::BracketSuffix { callee, args } if self.bracket_suffix_is_index(expr) => {
                let receiver_reason = if self.indirect_index_base(callee).is_some() {
                    None
                } else {
                    self.not_assignable_reason(callee)
                };
                receiver_reason.or_else(|| {
                    args.first().and_then(|arg| arg.expr.as_ref()).map_or(
                        Some(PlaceFailure::Storage("index type is not known")),
                        |index| self.index_write_not_assignable_reason(callee, index),
                    )
                })
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr: inner,
            } => self.deref_not_assignable_reason(inner),
            _ => Some(PlaceFailure::Storage("expression is not a place")),
        }
    }

    fn ident_not_assignable_reason(&self, expr: &Expr) -> Option<&'static str> {
        match self.local_use(expr) {
            Some(LocalUse::Local(local_id)) => match self.locals.locals.get(local_id) {
                Some(local) if local.kind == LocalKind::ImmutableBinding => Some("local is let"),
                Some(local) if local.kind == LocalKind::ConstBinding => {
                    Some("const binding has no storage")
                }
                Some(_) => None,
                None => Some("local definition is missing"),
            },
            Some(LocalUse::Static(global_id)) => {
                self.global_not_assignable_reason_global(global_id)
            }
            Some(LocalUse::ModuleValue) => {
                if let Some(global_id) = self.qualified_value(expr) {
                    return self.global_not_assignable_reason_global(global_id);
                }
                match self.value_name(expr) {
                    Some(ValueNameResolution::Def(def_id)) => {
                        self.global_not_assignable_reason(def_id)
                    }
                    _ => Some("module value is unresolved"),
                }
            }
            Some(LocalUse::Module) => Some("module namespace is not assignable"),
            Some(LocalUse::TypePrefix) => Some("type prefix is not a value place"),
            Some(LocalUse::Uncaptured(_)) => Some("closure does not capture this local"),
            Some(LocalUse::Unresolved) | None => Some("name is unresolved"),
        }
    }

    fn global_not_assignable_reason(&self, def_id: DefId) -> Option<&'static str> {
        let Some(def) = self.defs.defs.get(def_id) else {
            return Some("global definition is missing");
        };
        match def.kind {
            DefKind::Global => match self.signatures.globals.get(&def_id) {
                Some(global) if !global.is_mutable => Some("static is immutable"),
                Some(_) => None,
                None => Some("global signature is missing"),
            },
            DefKind::Const => Some("const binding has no storage"),
            DefKind::Function | DefKind::Method => Some("function item is not assignable"),
            _ => Some("definition is not a value place"),
        }
    }

    fn global_not_assignable_reason_global(
        &self,
        global_id: nia_ids::GlobalDefId,
    ) -> Option<&'static str> {
        if global_id.module_id == self.defs.module_id {
            return self.global_not_assignable_reason(global_id.def_id);
        }
        match self.program_signature_scope.global(global_id) {
            Some(global) if !global.signature.is_mutable => Some("static is immutable"),
            Some(_) => None,
            None => Some("function item is not assignable"),
        }
    }

    fn deref_not_assignable_reason(&mut self, expr: &Expr) -> Option<PlaceFailure> {
        let Some(ty) = self.expr_ty(expr) else {
            return Some(PlaceFailure::Storage("pointer type is not known"));
        };
        self.record_trait_provider_demand(ty, TraitId::Builtin(BuiltinTrait::DerefMut), &[]);
        let has_deref = self.current_context_proves_trait_obligation(
            ty,
            TraitId::Builtin(BuiltinTrait::DerefMut),
            Vec::new(),
        );
        match self.interner.get(ty) {
            Some(_) if self.is_error_recovery_ty(ty) => None,
            Some(_) if has_deref => None,
            Some(TyKind::Pointer {
                is_readonly: true, ..
            })
            | Some(TyKind::VolatilePointer {
                is_readonly: true, ..
            }) => Some(PlaceFailure::Storage("pointer is read-only")),
            Some(_) => Some(self.place_trait_failure(ty, BuiltinTrait::DerefMut, Vec::new())),
            None => Some(PlaceFailure::Storage("pointer type is not known")),
        }
    }

    pub(crate) fn check_slice_ref(
        &mut self,
        span: Span,
        lhs: &Expr,
        range: &SliceRange,
        is_readonly: bool,
        expected: Option<InternedTyId>,
    ) -> InternedTyId {
        let lhs_expected = self.literal_array_expected_from_slice_expected(expected);
        let lhs_ty = self.check_expr_with_expected(lhs, lhs_expected);
        let range_ty = self.check_slice_range_bounds(range);
        // Slicing through a pointer or slice is an indirect place: the base
        // need not be a writable place, and the Slice/SliceMut obligation
        // below enforces the pointee's mutability.
        if self.indirect_index_base(lhs).is_none() {
            self.check_reference_target(lhs, "slice target", is_readonly);
        }
        self.slice_result_type_with_context(span, lhs_ty, is_readonly, range_ty)
    }

    pub(crate) fn check_slice_range_bounds(&mut self, range: &SliceRange) -> InternedTyId {
        let expected = self.slice_range_expected_ty(range);
        let usize_ty = self.primitive(PrimitiveTy::Usize);
        if let Some(start) = &range.start {
            let start_ty = self.check_expr_with_expected(start, Some(usize_ty));
            self.expect_expr_type(start, usize_ty, start_ty, "slice range start");
            self.expect_integer(start.span, start_ty, "slice range start");
        }
        if let Some(end) = &range.end {
            let end_ty = self.check_expr_with_expected(end, Some(usize_ty));
            self.expect_expr_type(end, usize_ty, end_ty, "slice range end");
            self.expect_integer(end.span, end_ty, "slice range end");
        }
        expected
    }

    fn slice_range_expected_ty(&mut self, range: &SliceRange) -> InternedTyId {
        let kind = match (range.start.is_some(), range.end.is_some(), range.inclusive) {
            (true, true, false) => RangeTyKind::Exclusive,
            (true, true, true) => RangeTyKind::Inclusive,
            (true, false, false) => RangeTyKind::From,
            (false, true, false) => RangeTyKind::To,
            (false, true, true) => RangeTyKind::ToInclusive,
            (false, false, false) => RangeTyKind::Full,
            (true, false, true) | (false, false, true) => RangeTyKind::Full,
        };
        let bound = (kind != RangeTyKind::Full).then(|| self.primitive(PrimitiveTy::Usize));
        self.interner.intern(TyKind::Range { kind, bound })
    }

    pub(crate) fn slice_result_type(
        &mut self,
        lhs_ty: InternedTyId,
        is_readonly: bool,
    ) -> InternedTyId {
        // Used after the caller has already emitted the source-level error for
        // a bare range index. Pass a default span so trait probing does
        // not add a second, less helpful diagnostic.
        let range_ty = self.interner.intern(TyKind::Range {
            kind: RangeTyKind::Full,
            bound: None,
        });
        self.slice_result_type_with_context(Span::default(), lhs_ty, is_readonly, range_ty)
    }

    fn slice_result_type_with_context(
        &mut self,
        span: Span,
        lhs_ty: InternedTyId,
        is_readonly: bool,
        range_ty: InternedTyId,
    ) -> InternedTyId {
        if self.is_error_recovery_ty(lhs_ty) {
            return self.error();
        }
        if is_readonly {
            if self.current_context_proves_trait_obligation(
                lhs_ty,
                TraitId::Builtin(BuiltinTrait::Slice),
                vec![range_ty],
            ) {
                self.record_builtin_trait_method_ref(
                    BuiltinTraitMethod::Slice,
                    lhs_ty,
                    vec![range_ty],
                );
                let output = self.interner.intern(TyKind::Projection {
                    self_ty: lhs_ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::Slice),
                    trait_args: vec![range_ty],
                    trait_const_args: Vec::new(),
                    name: known::OUTPUT,
                });
                return self.normalize_projection(output);
            }
            if span != Span::default() {
                self.report_trait_bound_not_satisfied(
                    span,
                    lhs_ty,
                    TraitId::Builtin(BuiltinTrait::Slice),
                    &[range_ty],
                    &[],
                );
            }
            return self.error();
        }
        if self.current_context_proves_trait_obligation(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::SliceMut),
            vec![range_ty],
        ) {
            self.record_builtin_trait_method_ref(
                BuiltinTraitMethod::SliceMut,
                lhs_ty,
                vec![range_ty],
            );
            let output = self.interner.intern(TyKind::Projection {
                self_ty: lhs_ty,
                trait_id: TraitId::Builtin(BuiltinTrait::SliceMut),
                trait_args: vec![range_ty],
                trait_const_args: Vec::new(),
                name: known::OUTPUT,
            });
            return self.normalize_projection(output);
        }
        if span != Span::default() {
            self.report_trait_bound_not_satisfied(
                span,
                lhs_ty,
                TraitId::Builtin(BuiltinTrait::SliceMut),
                &[range_ty],
                &[],
            );
        }
        self.error()
    }

    pub(crate) fn index_result_type_for_index(
        &mut self,
        span: Span,
        lhs_ty: InternedTyId,
        index_ty: InternedTyId,
    ) -> InternedTyId {
        if self.is_error_recovery_ty(lhs_ty) {
            return self.error();
        }
        let trait_args = vec![index_ty];
        self.record_trait_provider_demand(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::Index),
            &trait_args,
        );
        if !self.current_context_proves_trait_obligation(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::Index),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                span,
                lhs_ty,
                TraitId::Builtin(BuiltinTrait::Index),
                &trait_args,
                &[],
            );
            return self.error();
        }
        self.record_builtin_trait_method_ref(BuiltinTraitMethod::Index, lhs_ty, trait_args.clone());
        let output = self.interner.intern(TyKind::Projection {
            self_ty: lhs_ty,
            trait_id: TraitId::Builtin(BuiltinTrait::Index),
            trait_args,
            trait_const_args: Vec::new(),
            name: known::OUTPUT,
        });
        self.normalize_projection(output)
    }

    pub(crate) fn index_result_type_for_write_index(
        &mut self,
        span: Span,
        lhs_ty: InternedTyId,
        index_ty: InternedTyId,
    ) -> InternedTyId {
        if self.is_error_recovery_ty(lhs_ty) {
            return self.error();
        }
        let trait_args = vec![index_ty];
        if !self.current_context_proves_trait_obligation(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::IndexMut),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                span,
                lhs_ty,
                TraitId::Builtin(BuiltinTrait::IndexMut),
                &trait_args,
                &[],
            );
            return self.error();
        }
        self.record_builtin_trait_method_ref(
            BuiltinTraitMethod::IndexMut,
            lhs_ty,
            trait_args.clone(),
        );
        let output = self.interner.intern(TyKind::Projection {
            self_ty: lhs_ty,
            trait_id: TraitId::Builtin(BuiltinTrait::IndexMut),
            trait_args,
            trait_const_args: Vec::new(),
            name: known::OUTPUT,
        });
        self.normalize_projection(output)
    }

    pub(crate) fn check_index_expr_for_trait(
        &mut self,
        lhs_ty: InternedTyId,
        trait_id: BuiltinTrait,
        index: &Expr,
    ) -> InternedTyId {
        match self.index_literal_expected_type(lhs_ty, trait_id, index) {
            IndexLiteralExpectedType::Known(index_expected) => {
                let index_ty = self.check_expr_with_expected(index, Some(index_expected));
                self.expect_expr_type(index, index_expected, index_ty, "index");
                index_ty
            }
            IndexLiteralExpectedType::Ambiguous => {
                self.check_expr(index);
                let trait_name = self.builtin_trait_ty_name(trait_id, &[]);
                let summary = format!(
                    "ambiguous index literal type for {trait_name}; add a literal suffix or type annotation"
                );
                self.diagnostics.push(
                    {
                        let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                        .primary(index.span, summary)
                        .note(format!(
                            "the receiver has type `{}` and more than one integer index type is available",
                            self.ty_name(lhs_ty)
                        ))
                        .help("add an index suffix such as `0usize`, or annotate the index expression with the intended integer type");
                        let replacement = match &index.kind {
                            ExprKind::Integer(text) => Some(format!("{text}usize")),
                            ExprKind::Unary {
                                op: UnaryOp::Neg,
                                expr,
                            } => match &expr.kind {
                                ExprKind::Integer(text) => Some(format!("-{text}usize")),
                                _ => None,
                            },
                            _ => None,
                        };
                        if let Some(replacement) = replacement {
                            diagnostic = diagnostic.suggestion(
                                index.span,
                                replacement,
                                "make the index type explicit",
                                SuggestionApplicability::MaybeIncorrect,
                            );
                        }
                        diagnostic.finish()
                    },
                );
                self.error()
            }
            IndexLiteralExpectedType::Unknown => self.check_expr(index),
        }
    }

    fn index_literal_expected_type(
        &mut self,
        lhs_ty: InternedTyId,
        trait_id: BuiltinTrait,
        index: &Expr,
    ) -> IndexLiteralExpectedType {
        if self.numeric_literal_has_suffix(index) || !self.is_numeric_literal_expr(index) {
            return IndexLiteralExpectedType::Unknown;
        }
        let candidates = self.visible_trait_arg_candidates(lhs_ty, TraitId::Builtin(trait_id));
        let mut index_candidates = Vec::new();
        for (candidate, _) in candidates {
            let [index_ty] = candidate.as_slice() else {
                continue;
            };
            let index_ty = self.normalization.normalize(*index_ty);
            if self.is_integer(index_ty)
                && !index_candidates.iter().any(|existing| {
                    self.types_equivalent_without_projection_resolution(*existing, index_ty)
                })
            {
                index_candidates.push(index_ty);
            }
        }
        match index_candidates.as_slice() {
            [index_ty] => IndexLiteralExpectedType::Known(*index_ty),
            [] => IndexLiteralExpectedType::Unknown,
            _ => IndexLiteralExpectedType::Ambiguous,
        }
    }

    fn index_write_not_assignable_reason(
        &mut self,
        lhs: &Expr,
        index: &Expr,
    ) -> Option<PlaceFailure> {
        let Some(lhs_ty) = self.expr_ty(lhs) else {
            return Some(PlaceFailure::Storage("index base type is not known"));
        };
        let Some(index_ty) = self.expr_ty(index) else {
            return Some(PlaceFailure::Storage("index type is not known"));
        };
        self.record_trait_provider_demand(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::IndexMut),
            &[index_ty],
        );
        let has_index = self.current_context_proves_trait_obligation(
            lhs_ty,
            TraitId::Builtin(BuiltinTrait::IndexMut),
            vec![index_ty],
        );
        match self.interner.get(self.normalization.normalize(lhs_ty)) {
            Some(_) if self.is_error_recovery_ty(lhs_ty) => None,
            Some(_) if has_index => None,
            Some(TyKind::Pointer {
                is_readonly: true, ..
            })
            | Some(TyKind::VolatilePointer {
                is_readonly: true, ..
            }) => Some(PlaceFailure::Storage("pointer is read-only")),
            Some(TyKind::Slice {
                is_readonly: true, ..
            }) => Some(PlaceFailure::Storage("slice is read-only")),
            _ => Some(self.place_trait_failure(lhs_ty, BuiltinTrait::IndexMut, vec![index_ty])),
        }
    }

    pub(crate) fn deref_result_type(&mut self, span: Span, ty: InternedTyId) -> InternedTyId {
        let has_deref = self.current_context_proves_trait_obligation(
            ty,
            TraitId::Builtin(BuiltinTrait::Deref),
            Vec::new(),
        );
        if self.is_error_recovery_ty(ty) {
            return self.error();
        }
        match self.expect_ty_kind(ty) {
            TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. }
                if matches!(
                    self.interner.get(self.normalization.normalize(*elem)),
                    Some(TyKind::Opaque)
                ) =>
            {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    span,
                    "cannot dereference `&opaque`",
                ));
                self.error()
            }
            _ if has_deref => {
                self.record_builtin_trait_method_ref(BuiltinTraitMethod::Deref, ty, Vec::new());
                let target = self.interner.intern(TyKind::Projection {
                    self_ty: ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::Deref),
                    trait_args: Vec::new(),
                    trait_const_args: Vec::new(),
                    name: known::TARGET,
                });
                self.normalize_projection(target)
            }
            _ => {
                self.report_trait_bound_not_satisfied(
                    span,
                    ty,
                    TraitId::Builtin(BuiltinTrait::Deref),
                    &[],
                    &[],
                );
                self.error()
            }
        }
    }

    pub(crate) fn deref_result_type_for_write(
        &mut self,
        span: Span,
        ty: InternedTyId,
    ) -> InternedTyId {
        let has_deref = self.current_context_proves_trait_obligation(
            ty,
            TraitId::Builtin(BuiltinTrait::DerefMut),
            Vec::new(),
        );
        if self.is_error_recovery_ty(ty) {
            return self.error();
        }
        match self.expect_ty_kind(ty) {
            TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. }
                if matches!(
                    self.interner.get(self.normalization.normalize(*elem)),
                    Some(TyKind::Opaque)
                ) =>
            {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    span,
                    "cannot dereference `&opaque`",
                ));
                self.error()
            }
            _ if has_deref => {
                self.record_builtin_trait_method_ref(BuiltinTraitMethod::DerefMut, ty, Vec::new());
                let target = self.interner.intern(TyKind::Projection {
                    self_ty: ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::DerefMut),
                    trait_args: Vec::new(),
                    trait_const_args: Vec::new(),
                    name: known::TARGET,
                });
                self.normalize_projection(target)
            }
            _ => self.deref_result_type(span, ty),
        }
    }

    pub(crate) fn is_place_expr(&mut self, expr: &Expr) -> bool {
        if self.qualified_value(expr).is_some() {
            return true;
        }
        match &expr.kind {
            ExprKind::Ident(_) | ExprKind::SelfValue => matches!(
                self.local_use(expr),
                Some(LocalUse::Local(_) | LocalUse::ModuleValue)
            ),
            ExprKind::Field { lhs, .. } | ExprKind::TupleField { lhs, .. } => {
                self.is_place_expr(lhs)
            }
            ExprKind::Index {
                lhs,
                index: IndexArg::Expr(_),
            } => self.indirect_index_base(lhs).is_some() || self.is_place_expr(lhs),
            ExprKind::BracketSuffix { callee, .. } if self.bracket_suffix_is_index(expr) => {
                self.indirect_index_base(callee).is_some() || self.is_place_expr(callee)
            }
            ExprKind::Unary {
                op: UnaryOp::Deref, ..
            } => true,
            _ => false,
        }
    }

    fn bracket_suffix_is_index(&self, expr: &Expr) -> bool {
        matches!(
            self.bracket_suffix_resolution(expr),
            Some(BracketSuffixResolution::Index)
        )
    }

    pub(crate) fn indirect_index_base(&mut self, expr: &Expr) -> Option<bool> {
        let ty = self.expr_ty(expr)?;
        match self.interner.get(self.normalization.normalize(ty)) {
            Some(TyKind::Pointer { is_readonly, .. })
            | Some(TyKind::VolatilePointer { is_readonly, .. })
            | Some(TyKind::Slice { is_readonly, .. }) => Some(*is_readonly),
            _ => None,
        }
    }
}

enum IndexLiteralExpectedType {
    Known(InternedTyId),
    Ambiguous,
    Unknown,
}
