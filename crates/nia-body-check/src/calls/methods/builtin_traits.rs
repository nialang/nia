// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

struct BuiltinAssociatedPlaceMethodCall<'a> {
    span: Span,
    node_key: &'a nia_node_id::VersionedNodeKey,
    target_ty: InternedTyId,
    name: &'a SymbolId,
    method: BuiltinTraitMethod,
    args: &'a [Expr],
    expected: Option<InternedTyId>,
}

struct BuiltinAssociatedIntrinsicMethodCall<'a> {
    span: Span,
    node_key: &'a nia_node_id::VersionedNodeKey,
    target_ty: InternedTyId,
    name: &'a SymbolId,
    method: BuiltinTraitMethod,
    intrinsic: BuiltinMethod,
    args: &'a [Expr],
    expected: Option<InternedTyId>,
}

impl<'a> BodyChecker<'a> {
    pub(super) fn editor_builtin_receiver_method(
        &mut self,
        receiver: &Expr,
        resolution: &MethodReceiverResolution,
        actual: InternedTyId,
        name: SymbolId,
    ) -> bool {
        let Some(method) = crate::symbols::builtin_trait_method_symbol(name) else {
            return false;
        };
        let trait_id = method.trait_id();
        if !matches!(
            method,
            BuiltinTraitMethod::IterableIter | BuiltinTraitMethod::IteratorNext
        ) || (method.receiver_kind() == ReceiverKind::Ref
            && !self.editor_receiver_accepts_kind(receiver, actual, ReceiverKind::Ref))
        {
            return false;
        }
        let ty = resolution.receiver_ty;
        let trait_id = TraitId::Builtin(trait_id);
        self.record_trait_provider_demand(ty, trait_id, &[]);
        self.current_context_proves_trait_obligation(ty, trait_id, Vec::new())
    }

    pub(in crate::calls::methods) fn builtin_trait_method_signature_for_inference(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Option<(Vec<InternedTyId>, InternedTyId)> {
        let method = crate::symbols::builtin_trait_method_symbol(*name)?;
        match method {
            BuiltinTraitMethod::IterableIter => {
                let iter = self.interner.intern(TyKind::Projection {
                    self_ty: receiver_ty,
                    trait_id: TraitId::Builtin(BuiltinTrait::Iterable),
                    trait_args: Vec::new(),
                    trait_const_args: Vec::new(),
                    name: known::ITER,
                });
                let iter = self
                    .resolve_associated_type_projection(
                        receiver_ty,
                        TraitId::Builtin(BuiltinTrait::Iterable),
                        &[],
                        &[],
                        &known::ITER,
                    )
                    .unwrap_or(iter);
                Some((Vec::new(), iter))
            }
            _ => None,
        }
    }

    pub(in crate::calls::methods) fn check_builtin_trait_method_call_with_receiver_ty(
        &mut self,
        call: &MethodCall<'_>,
    ) -> Option<InternedTyId> {
        let method = crate::symbols::builtin_trait_method_symbol(*call.name)?;
        if call.type_args.is_some() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                "builtin trait methods do not take method generic arguments",
            ));
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if method == BuiltinTraitMethod::IterableIter {
            self.record_trait_provider_demand(
                call.receiver_ty,
                TraitId::Builtin(BuiltinTrait::Iterable),
                &[],
            );
        }
        if method.is_place_method() {
            return self.check_builtin_trait_place_method_call_with_receiver_ty(
                call,
                method.trait_id(),
                method,
            );
        }
        if let Some(intrinsic) = builtin_intrinsic_method(method) {
            return self.check_builtin_intrinsic_trait_method_call_with_receiver_ty(
                call,
                method.trait_id(),
                method,
                intrinsic,
            );
        }
        if method == BuiltinTraitMethod::IntoError {
            return self.check_builtin_into_error_method_call(call);
        }
        let op = BuiltinOperatorOp::from_method(method)?;
        let trait_id = method.trait_id();
        let Some(trait_args) = self.check_builtin_trait_method_value_args(
            call.span,
            trait_id,
            method,
            call.receiver_ty,
            call.args,
        ) else {
            return Some(self.error());
        };
        if !self.current_context_proves_trait_obligation(
            call.receiver_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                call.span,
                call.receiver_ty,
                TraitId::Builtin(trait_id),
                &trait_args,
                &[],
            );
            return Some(self.error());
        }
        let output =
            self.builtin_trait_method_output(call.receiver_ty, trait_id, trait_args.clone());
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinTraitMethod {
                trait_id,
                op,
                self_ty: call.receiver_ty,
                trait_args,
            },
        );
        Some(output)
    }

    fn check_builtin_into_error_method_call(
        &mut self,
        call: &MethodCall<'_>,
    ) -> Option<InternedTyId> {
        // The target error type may be inferred from a later field access or
        // other surrounding use. Discover implementations for this source
        // type first so that such calls do not depend on an unrelated import
        // having loaded the conversion provider already.
        self.record_trait_provider_demand(
            call.receiver_ty,
            TraitId::Builtin(BuiltinTrait::IntoError),
            &[],
        );
        let target_ty = call.expected.or_else(|| {
            self.unique_visible_builtin_trait_arg_candidate(
                call.receiver_ty,
                BuiltinTrait::IntoError,
            )
        });
        let Some(target_ty) = target_ty else {
            self.report_unknown_into_error_target(call);
            return Some(self.error());
        };
        let trait_args = vec![target_ty];
        self.record_trait_provider_demand(
            call.receiver_ty,
            TraitId::Builtin(BuiltinTrait::IntoError),
            &trait_args,
        );
        if !self.current_context_proves_trait_obligation(
            call.receiver_ty,
            TraitId::Builtin(BuiltinTrait::IntoError),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                call.span,
                call.receiver_ty,
                TraitId::Builtin(BuiltinTrait::IntoError),
                &trait_args,
                &[],
            );
            return Some(self.error());
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinTraitMethodCall {
                trait_id: BuiltinTrait::IntoError,
                method: BuiltinTraitMethod::IntoError,
                self_ty: call.receiver_ty,
                trait_args,
            },
        );
        Some(target_ty)
    }

    /// Reports an `intoError` call whose target type nothing determines:
    /// no expected type, and not exactly one conversion from the receiver.
    fn report_unknown_into_error_target(&mut self, call: &MethodCall<'_>) {
        let source = self.ty_name(call.receiver_ty);
        let targets = self
            .visible_trait_arg_candidates(
                call.receiver_ty,
                TraitId::Builtin(BuiltinTrait::IntoError),
            )
            .into_iter()
            .filter_map(|(args, _)| {
                args.first()
                    .map(|target| format!("`{}`", self.ty_name(*target)))
            })
            .collect::<Vec<_>>();
        let mut diagnostic = Diagnostic::user_error(
            codes::TYPE_CHECK,
            format!("cannot infer the type `{source}` converts into"),
        )
        .primary(call.span, "this `intoError` call has no target type");
        diagnostic = if targets.is_empty() {
            diagnostic.note(format!("`{source}` implements `IntoError` for no type"))
        } else {
            diagnostic.note(format!(
                "`{source}` converts into each of {}",
                targets.join(", ")
            ))
        };
        self.diagnostics.push(
            diagnostic
                .help("give the result an expected type, as in `let target: Target = value.intoError();`")
                .finish(),
        );
    }

    pub(in crate::calls::methods) fn check_builtin_trait_associated_method_call(
        &mut self,
        expr: &Expr,
        target_ty: InternedTyId,
        name: &SymbolId,
        method_type_args: Option<&[BracketArg]>,
        args: &[Expr],
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let span = expr.span;
        let method = crate::symbols::builtin_trait_method_symbol(*name)?;
        if method_type_args.is_some() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                span,
                "builtin trait methods do not take method generic arguments",
            ));
            for arg in args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if method.is_place_method() {
            return self.check_builtin_trait_associated_place_method_call(
                BuiltinAssociatedPlaceMethodCall {
                    span,
                    node_key: &expr.node_key,
                    target_ty,
                    name,
                    method,
                    args,
                    expected,
                },
            );
        }
        if let Some(intrinsic) = builtin_intrinsic_method(method) {
            return self.check_builtin_intrinsic_trait_associated_method_call(
                BuiltinAssociatedIntrinsicMethodCall {
                    span,
                    node_key: &expr.node_key,
                    target_ty,
                    name,
                    method,
                    intrinsic,
                    args,
                    expected,
                },
            );
        }
        let op = BuiltinOperatorOp::from_method(method)?;
        let trait_id = method.trait_id();
        let Some((receiver, value_args)) = args.split_first() else {
            let name = self.symbol_name(*name);
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                span,
                format!("receiver method `{name}` requires a receiver argument"),
            ));
            return Some(self.error());
        };
        let receiver_ty = self.check_expr_with_expected(receiver, Some(target_ty));
        self.expect_expr_type(receiver, target_ty, receiver_ty, "receiver argument");
        let Some(trait_args) = self
            .check_builtin_trait_method_value_args(span, trait_id, method, target_ty, value_args)
        else {
            return Some(self.error());
        };
        if !self.current_context_proves_trait_obligation(
            target_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                span,
                target_ty,
                TraitId::Builtin(trait_id),
                &trait_args,
                &[],
            );
        }
        let output = self.builtin_trait_method_output(target_ty, trait_id, trait_args.clone());
        if let Some(expected) = expected {
            self.expect_type(span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            span,
            &expr.node_key,
            ResolvedCall::BuiltinTraitMethod {
                trait_id,
                op,
                self_ty: target_ty,
                trait_args,
            },
        );
        Some(output)
    }

    fn check_builtin_intrinsic_trait_method_call_with_receiver_ty(
        &mut self,
        call: &MethodCall<'_>,
        trait_id: BuiltinTrait,
        method: BuiltinTraitMethod,
        intrinsic: BuiltinMethod,
    ) -> Option<InternedTyId> {
        let Some(trait_args) = self.check_builtin_trait_method_value_args(
            call.span,
            trait_id,
            method,
            call.receiver_ty,
            call.args,
        ) else {
            return Some(self.error());
        };
        if matches!(method.receiver_kind(), ReceiverKind::Ref) {
            self.check_receiver_match(call.receiver, call.actual_receiver_ty, ReceiverKind::Ref);
        }
        if !self.current_context_proves_trait_obligation(
            call.receiver_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                call.span,
                call.receiver_ty,
                TraitId::Builtin(trait_id),
                &trait_args,
                &[],
            );
            return Some(self.error());
        }
        let output = self.builtin_trait_method_output(call.receiver_ty, trait_id, trait_args);
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinMethod {
                method: intrinsic,
                self_ty: call.receiver_ty,
            },
        );
        Some(output)
    }

    fn check_builtin_intrinsic_trait_associated_method_call(
        &mut self,
        call: BuiltinAssociatedIntrinsicMethodCall<'_>,
    ) -> Option<InternedTyId> {
        let trait_id = call.method.trait_id();
        let Some((receiver, value_args)) = call.args.split_first() else {
            let name = self.symbol_name(*call.name);
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                format!("receiver method `{name}` requires a receiver argument"),
            ));
            return Some(self.error());
        };
        let receiver_ty = self.check_expr_with_expected(receiver, Some(call.target_ty));
        self.expect_expr_type(receiver, call.target_ty, receiver_ty, "receiver argument");
        if matches!(call.method.receiver_kind(), ReceiverKind::Ref) {
            self.check_receiver_match(receiver, call.target_ty, ReceiverKind::Ref);
        }
        let Some(trait_args) = self.check_builtin_trait_method_value_args(
            call.span,
            trait_id,
            call.method,
            call.target_ty,
            value_args,
        ) else {
            return Some(self.error());
        };
        if !self.current_context_proves_trait_obligation(
            call.target_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                call.span,
                call.target_ty,
                TraitId::Builtin(trait_id),
                &trait_args,
                &[],
            );
        }
        let output = self.builtin_trait_method_output(call.target_ty, trait_id, trait_args);
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinMethod {
                method: call.intrinsic,
                self_ty: call.target_ty,
            },
        );
        Some(output)
    }

    fn check_builtin_trait_place_method_call_with_receiver_ty(
        &mut self,
        call: &MethodCall<'_>,
        trait_id: BuiltinTrait,
        method: BuiltinTraitMethod,
    ) -> Option<InternedTyId> {
        let Some(trait_args) = self
            .check_builtin_trait_place_method_value_args(call.span, trait_id, method, call.args)
        else {
            return Some(self.error());
        };
        if matches!(method.receiver_kind(), ReceiverKind::Ref) {
            self.check_receiver_match(call.receiver, call.actual_receiver_ty, ReceiverKind::Ref);
        }
        let self_ty = if matches!(trait_id, BuiltinTrait::Iterator) {
            self.trait_receiver_self_ty(call.receiver_ty)
                .unwrap_or(call.receiver_ty)
        } else {
            call.receiver_ty
        };
        if !self.current_context_proves_trait_obligation(
            self_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            return None;
        }
        let output = self.builtin_trait_place_method_output(self_ty, trait_id, trait_args.clone());
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinTraitMethodCall {
                trait_id,
                method,
                self_ty,
                trait_args,
            },
        );
        Some(output)
    }

    fn check_builtin_trait_associated_place_method_call(
        &mut self,
        call: BuiltinAssociatedPlaceMethodCall<'_>,
    ) -> Option<InternedTyId> {
        let trait_id = call.method.trait_id();
        let Some((receiver, value_args)) = call.args.split_first() else {
            let name = self.symbol_name(*call.name);
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                format!("receiver method `{name}` requires a receiver argument"),
            ));
            return Some(self.error());
        };
        let Some(trait_args) = self.check_builtin_trait_place_method_value_args(
            call.span,
            trait_id,
            call.method,
            value_args,
        ) else {
            return Some(self.error());
        };
        let receiver_ty = self.check_expr_with_expected(receiver, Some(call.target_ty));
        self.expect_expr_type(receiver, call.target_ty, receiver_ty, "receiver argument");
        if matches!(call.method.receiver_kind(), ReceiverKind::Ref) {
            self.check_receiver_match(receiver, call.target_ty, ReceiverKind::Ref);
        }
        if !self.current_context_proves_trait_obligation(
            call.target_ty,
            TraitId::Builtin(trait_id),
            trait_args.clone(),
        ) {
            self.report_trait_bound_not_satisfied(
                call.span,
                call.target_ty,
                TraitId::Builtin(trait_id),
                &trait_args,
                &[],
            );
        }
        let output =
            self.builtin_trait_place_method_output(call.target_ty, trait_id, trait_args.clone());
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "builtin trait method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinTraitMethodCall {
                trait_id,
                method: call.method,
                self_ty: call.target_ty,
                trait_args,
            },
        );
        Some(output)
    }

    fn check_builtin_trait_place_method_value_args(
        &mut self,
        span: Span,
        trait_id: BuiltinTrait,
        method: BuiltinTraitMethod,
        args: &[Expr],
    ) -> Option<Vec<InternedTyId>> {
        let value_param_count = method.param_count().saturating_sub(1);
        self.check_call_arg_count(span, args.len(), value_param_count, false);
        if args.len() != value_param_count {
            for arg in args {
                self.check_expr(arg);
            }
            return None;
        }
        match trait_id {
            BuiltinTrait::Slice | BuiltinTrait::SliceMut => {
                let range = args.first()?;
                let range_ty = self.check_expr(range);
                Some(vec![range_ty])
            }
            _ => {
                for arg in args {
                    self.check_expr(arg);
                }
                Some(Vec::new())
            }
        }
    }

    fn check_builtin_trait_method_value_args(
        &mut self,
        span: Span,
        trait_id: BuiltinTrait,
        method: BuiltinTraitMethod,
        self_ty: InternedTyId,
        args: &[Expr],
    ) -> Option<Vec<InternedTyId>> {
        let value_param_count = method.param_count().saturating_sub(1);
        self.check_call_arg_count(span, args.len(), value_param_count, false);
        if args.len() != value_param_count {
            for arg in args {
                self.check_expr(arg);
            }
            return None;
        }
        match method.param_count() {
            1 => Some(Vec::new()),
            2 => {
                let rhs = args.first()?;
                let rhs_expected = self
                    .unique_visible_builtin_trait_arg_candidate(self_ty, trait_id)
                    .or_else(|| self.is_numeric_literal_expr(rhs).then_some(self_ty));
                let rhs_ty = self.check_expr_with_expected(rhs, rhs_expected);
                if let Some(expected) = rhs_expected {
                    self.expect_expr_type(rhs, expected, rhs_ty, "call argument 1");
                }
                let rhs_ty = self.expr_ty(rhs).unwrap_or(rhs_ty);
                Some(vec![rhs_ty])
            }
            _ => {
                for arg in args {
                    self.check_expr(arg);
                }
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TYPE_CHECK,
                    span,
                    format!(
                        "builtin trait method `{}` has unsupported arity",
                        method.name()
                    ),
                ));
                None
            }
        }
        .map(|trait_args| {
            if matches!(
                trait_id,
                BuiltinTrait::Neg | BuiltinTrait::Not | BuiltinTrait::BitNot
            ) {
                Vec::new()
            } else {
                trait_args
            }
        })
    }

    fn unique_visible_builtin_trait_arg_candidate(
        &mut self,
        self_ty: InternedTyId,
        trait_id: BuiltinTrait,
    ) -> Option<InternedTyId> {
        let candidates = self.visible_trait_arg_candidates(self_ty, TraitId::Builtin(trait_id));
        let [candidate] = candidates.as_slice() else {
            return None;
        };
        let [arg] = candidate.0.as_slice() else {
            return None;
        };
        Some(*arg)
    }

    fn builtin_trait_method_output(
        &mut self,
        self_ty: InternedTyId,
        trait_id: BuiltinTrait,
        trait_args: Vec<InternedTyId>,
    ) -> InternedTyId {
        if matches!(trait_id, BuiltinTrait::IntoError) {
            return trait_args
                .into_iter()
                .next()
                .unwrap_or_else(|| self.error());
        }
        if matches!(trait_id, BuiltinTrait::Iterable) {
            let iter = self.interner.intern(TyKind::Projection {
                self_ty,
                trait_id: TraitId::Builtin(trait_id),
                trait_args: Vec::new(),
                trait_const_args: Vec::new(),
                name: known::ITER,
            });
            return self.normalize_projection(iter);
        }
        if matches!(
            trait_id,
            BuiltinTrait::Not | BuiltinTrait::Eq | BuiltinTrait::Ord
        ) {
            return self
                .vector_bool_mask(self_ty)
                .unwrap_or_else(|| self.bool());
        }
        let output = self.interner.intern(TyKind::Projection {
            self_ty,
            trait_id: TraitId::Builtin(trait_id),
            trait_args,
            trait_const_args: Vec::new(),
            name: known::OUTPUT,
        });
        self.normalize_projection(output)
    }

    fn builtin_trait_place_method_output(
        &mut self,
        self_ty: InternedTyId,
        trait_id: BuiltinTrait,
        trait_args: Vec<InternedTyId>,
    ) -> InternedTyId {
        match trait_id {
            BuiltinTrait::Slice | BuiltinTrait::SliceMut => {
                let output = self.interner.intern(TyKind::Projection {
                    self_ty,
                    trait_id: TraitId::Builtin(trait_id),
                    trait_args,
                    trait_const_args: Vec::new(),
                    name: known::OUTPUT,
                });
                self.normalize_projection(output)
            }
            BuiltinTrait::Iterator => {
                let item = self.interner.intern(TyKind::Projection {
                    self_ty,
                    trait_id: TraitId::Builtin(trait_id),
                    trait_args: Vec::new(),
                    trait_const_args: Vec::new(),
                    name: known::ITEM,
                });
                let item = self.normalize_projection(item);
                self.interner.intern(TyKind::Optional { elem: item })
            }
            _ => self.error(),
        }
    }
}

fn builtin_intrinsic_method(method: BuiltinTraitMethod) -> Option<BuiltinMethod> {
    match method {
        BuiltinTraitMethod::IterableIter => Some(BuiltinMethod::Iter),
        _ => None,
    }
}
