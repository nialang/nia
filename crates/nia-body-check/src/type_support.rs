// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::{HashMap, HashSet};

use crate::literals::{
    byte_string_literal_len, float_literal_suffix_ty, float_literal_text,
    has_numeric_literal_suffix, integer_literal_suffix_ty, integer_literal_value,
    numeric_literal_suffix, string_literal_char_len,
};
use crate::{BodyChecker, BodyTypeCx};
use nia_ast::{Expr, ExprKind, TypeRef, UnaryOp};
use nia_defs::{DefId, DefKind};
use nia_diagnostic::{Diagnostic, TraitObligationExplanationKind, codes, explain_trait_obligation};
use nia_hash::FastHashMap;
use nia_ids::{GlobalConstExprId, InternedTyId};
use nia_sema_ir::{
    AddressOfCoercion, ClosureCallableViewCoercion, FunctionItemToPointerCoercion,
    FunctionPointerToCallableCoercion, MutableToReadonlyCoercion, PointerArrayToSliceCoercion,
};
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap, symbol_text_or_unresolved};
use nia_trait_solve::TraitSolverContext;
use nia_ty::{
    ArrayLenTy, AssociatedTypeBindingTy, ConstGenericArg, ConstGenericValue, IntConst, PrimitiveTy,
    TraitId, TyKind,
};

pub(crate) fn trait_obligation_explanation_kind(
    failure: nia_trait_solve::TraitObligationFailure,
) -> TraitObligationExplanationKind {
    match failure {
        nia_trait_solve::TraitObligationFailure::NoImplementation => {
            TraitObligationExplanationKind::NoImplementation
        }
        nia_trait_solve::TraitObligationFailure::NotVisible => {
            TraitObligationExplanationKind::NotVisible
        }
        nia_trait_solve::TraitObligationFailure::Ambiguous => {
            TraitObligationExplanationKind::Ambiguous
        }
        nia_trait_solve::TraitObligationFailure::AdditionalConstraint => {
            TraitObligationExplanationKind::AdditionalConstraint
        }
        nia_trait_solve::TraitObligationFailure::AssociatedTypeMissing { .. } => {
            TraitObligationExplanationKind::AssociatedTypeMissing
        }
        nia_trait_solve::TraitObligationFailure::AssociatedTypeMismatch { .. } => {
            TraitObligationExplanationKind::AssociatedTypeMismatch
        }
    }
}

static ERROR_TY_KIND: TyKind = TyKind::Error;

pub(crate) fn type_kind_or_error<'a>(interner: &'a BodyTypeCx<'_>, ty: InternedTyId) -> &'a TyKind {
    interner.get(ty).unwrap_or(&ERROR_TY_KIND)
}

#[derive(Debug, Clone)]
struct ProjectionNormalizationKey {
    self_ty: InternedTyId,
    trait_id: TraitId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
    name: SymbolId,
}

impl<'a> BodyChecker<'a> {
    /// A canonical expected type may use declaration-bound parameters of the
    /// calling body, including `Self` in a method. These are rigid types, not
    /// fresh unknowns belonging to a generic callee.
    pub(crate) fn type_is_bound_in_body(&self, ty: InternedTyId) -> bool {
        let mut types = HashSet::new();
        let mut consts = HashSet::new();
        let mut self_is_bound = false;
        let mut owner = self.current_def_id.map(|id| id.def_id);
        while let Some(id) = owner {
            let Some(def) = self.defs.defs.get(id) else {
                break;
            };
            self_is_bound |= matches!(
                def.kind,
                DefKind::Method | DefKind::TraitMethod | DefKind::Trait
            );
            for param in &def.generic_params {
                match param.kind {
                    nia_ast::GenericParamKind::Type => {
                        types.insert(param.name);
                    }
                    nia_ast::GenericParamKind::Const { .. } => {
                        consts.insert(param.name);
                    }
                }
            }
            owner = def.parent;
        }
        self.type_parameters_are_bound(
            ty,
            |name| types.contains(&name),
            |name| consts.contains(&name),
            self_is_bound,
        )
    }

    /// Contextual types may contain rigid parameters of the calling body.
    /// Only parameters still unresolved for this particular inference context
    /// must be excluded; a blanket generic-type check loses valid contexts.
    pub(crate) fn type_parameters_are_bound(
        &self,
        ty: InternedTyId,
        type_is_bound: impl Fn(SymbolId) -> bool,
        const_is_bound: impl Fn(SymbolId) -> bool,
        self_is_bound: bool,
    ) -> bool {
        let mut pending = vec![self.normalization.normalize(ty)];
        let mut visited = HashSet::new();
        while let Some(current) = pending.pop() {
            if !visited.insert(current) {
                continue;
            }
            let Some(kind) = self.interner.get(current) else {
                return false;
            };
            if !self_is_bound && matches!(kind, TyKind::SelfParam) {
                return false;
            }
            let mut types_bound = true;
            let mut consts_bound = true;
            kind.visit_generic_parameters(
                |name| types_bound &= type_is_bound(name),
                |name| consts_bound &= const_is_bound(name),
            );
            if !types_bound || !consts_bound {
                return false;
            }
            kind.visit_referenced_types(|child| pending.push(self.normalization.normalize(child)));
        }
        true
    }

    pub(crate) fn check_contextual_expr(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
    ) -> Option<InternedTyId> {
        if !matches!(
            expr.kind,
            ExprKind::Qualified { .. } | ExprKind::OmittedMember { .. }
        ) {
            return None;
        }
        let actual = self.check_enum_constructor_callable(expr, expected)?;
        Some(
            self.adapt_expr_to_expected_type(expr, expected, actual, false, false)
                .unwrap_or(actual),
        )
    }

    pub(crate) fn adapt_expr_to_expected_type(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
        allow_auto_address: bool,
        allow_implicit_views: bool,
    ) -> Option<InternedTyId> {
        if allow_auto_address
            && let Some(target_ty) = self.coerce_auto_function_item_pointer(expr, expected, actual)
        {
            if target_ty != expected
                && let Some(callable_ty) =
                    self.coerce_function_pointer_to_callable(expected, target_ty)
            {
                self.record_function_pointer_to_callable_coercion(
                    expr,
                    FunctionPointerToCallableCoercion {
                        function_ty: target_ty,
                        callable_ty,
                    },
                );
                return Some(callable_ty);
            }
            return Some(target_ty);
        }
        if allow_auto_address
            && let Some(target_ty) = self.coerce_closure_function_pointer(expr, expected, actual)
        {
            return Some(target_ty);
        }
        if allow_auto_address
            && let Some(target_ty) = self.coerce_auto_address(expr, expected, actual)
        {
            return Some(target_ty);
        }
        if allow_implicit_views
            && let Some(target_ty) = self.coerce_auto_closure_callable_view(expr, expected, actual)
        {
            return Some(target_ty);
        }
        if let Some(target_ty) = self.coerce_pointer_array_to_slice(expr, expected, actual) {
            return Some(target_ty);
        }
        if let Some(target_ty) = self.coerce_mutable_pointer_to_readonly(expected, actual) {
            self.record_mutable_to_readonly_coercion(
                expr,
                MutableToReadonlyCoercion {
                    source_ty: actual,
                    target_ty,
                },
            );
            return Some(target_ty);
        }
        if matches!(
            expr.kind,
            ExprKind::Unary {
                op: UnaryOp::Ref | UnaryOp::RefReadOnly,
                ..
            }
        ) && let Some(target_ty) = self.coerce_closure_pointer_to_callable(expected, actual)
        {
            return Some(target_ty);
        }
        if let Some(target_ty) = self.coerce_function_pointer_to_callable(expected, actual) {
            let function_ty = self.normalize_aliases_in_type(actual);
            self.record_function_pointer_to_callable_coercion(
                expr,
                FunctionPointerToCallableCoercion {
                    function_ty,
                    callable_ty: target_ty,
                },
            );
            return Some(target_ty);
        }
        if let Some(target_ty) = self.coerce_trait_object_to_supertrait(expr, expected, actual) {
            return Some(target_ty);
        }
        if let Some(target_ty) =
            self.coerce_pointer_array_to_slice_trait_object(expr, expected, actual)
        {
            return Some(target_ty);
        }
        if let Some(target_ty) = self.coerce_pointer_to_trait_object(expr, expected, actual) {
            return Some(target_ty);
        }
        if allow_auto_address
            && let Some(target_ty) =
                self.coerce_auto_address_to_trait_object(expr, expected, actual)
        {
            return Some(target_ty);
        }
        self.materialize_inferred_array_type(expected, actual)
    }

    /// Converts a statically known function item to a thin pointer when the
    /// surrounding context already requires the pointer type. A bare function
    /// item remains a zero-sized direct-call value when no such context exists.
    pub(crate) fn coerce_auto_function_item_pointer(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalize_aliases_in_type(expected);
        let actual = self.normalize_aliases_in_type(actual);
        let expected_pointer = match self.interner.get(expected).cloned() {
            Some(TyKind::FunctionPointer { .. }) => expected,
            Some(TyKind::Callable {
                params,
                return_type,
                ..
            }) => self.interner.intern(TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic: false,
                abi: nia_ty::FunctionPointerAbi::Nia,
            }),
            _ => return None,
        };
        let Some(TyKind::FunctionPointer {
            params: expected_params,
            return_type: expected_return,
            is_variadic: expected_variadic,
            abi: expected_abi,
        }) = self.interner.get(expected_pointer).cloned()
        else {
            return None;
        };
        let Some(TyKind::FunctionItem {
            def_id,
            params: actual_params,
            return_type: actual_return,
            is_variadic: actual_variadic,
            ..
        }) = self.interner.get(actual).cloned()
        else {
            return None;
        };
        let resolved = self.resolved_function_signature(def_id)?;
        if self.function_tracks_caller(def_id) {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                expr.span,
                "tracked-caller functions cannot be used as ordinary function pointers or callable values",
            ));
            return Some(self.error());
        }
        let actual_abi = if resolved.signature.is_extern {
            nia_ty::FunctionPointerAbi::C
        } else {
            nia_ty::FunctionPointerAbi::Nia
        };
        if actual_abi != expected_abi
            || actual_variadic != expected_variadic
            || expected_params.len() != actual_params.len()
            || !expected_params
                .iter()
                .zip(actual_params)
                .all(|(expected, actual)| self.types_match(*expected, actual))
            || !self.types_match(expected_return, actual_return)
        {
            return None;
        }
        self.record_function_item_to_pointer_coercion(
            expr,
            FunctionItemToPointerCoercion {
                function_ty: actual,
                pointer_ty: expected_pointer,
            },
        );
        Some(expected_pointer)
    }

    pub(crate) fn coerce_closure_function_pointer(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalize_aliases_in_type(expected);
        let actual = self.normalize_aliases_in_type(actual);
        match self.closure_to_function_pointer(expected, actual) {
            crate::callable_views::ClosureFunctionPointerCoercion::Compatible => {}
            crate::callable_views::ClosureFunctionPointerCoercion::Capturing { capture_count } => {
                let summary = "capturing closures cannot be converted to thin function pointers";
                self.diagnostics.push(
                    Diagnostic::user_error(codes::TYPE_CHECK, summary)
                        .primary(expr.span, summary)
                        .note(format!(
                            "this closure captures {capture_count} value(s), but a thin function pointer has no environment storage"
                        ))
                        .help("use a callable view such as `&Fun(...)` to retain the closure environment")
                        .finish(),
                );
                return Some(self.error());
            }
            crate::callable_views::ClosureFunctionPointerCoercion::Mismatch => return None,
        }
        let Some(TyKind::ClosureState { closure_id, .. }) = self.interner.get(actual).cloned()
        else {
            return None;
        };
        self.record_closure_to_function_pointer_coercion(
            expr,
            nia_sema_ir::ClosureToFunctionPointerCoercion {
                closure_id,
                closure_ty: actual,
                pointer_ty: expected,
            },
        );
        Some(expected)
    }

    pub(crate) fn expected_literal_type_for_auto_address(
        &mut self,
        expr: &Expr,
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let expected = expected?;
        if !matches!(expr.kind, ExprKind::ArrayLiteral { .. }) {
            return Some(expected);
        }
        let expected = self.normalization.normalize(expected);
        match self.interner.get(expected).cloned() {
            Some(TyKind::Pointer { elem, .. }) => {
                let elem = self.normalization.normalize(elem);
                match self.interner.get(elem).cloned() {
                    Some(TyKind::Array { .. }) => Some(elem),
                    Some(TyKind::Slice { elem, .. }) => Some(self.interner.intern(TyKind::Array {
                        len: ArrayLenTy::Infer,
                        elem,
                    })),
                    _ => Some(expected),
                }
            }
            Some(TyKind::Slice { elem, .. }) => Some(self.interner.intern(TyKind::Array {
                len: ArrayLenTy::Infer,
                elem,
            })),
            _ => Some(expected),
        }
    }

    pub(crate) fn coerce_auto_address(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalization.normalize(expected);
        let actual = self.normalization.normalize(actual);
        let expected_kind = self.interner.get(expected)?.clone();
        let expected_elem_kind = match &expected_kind {
            TyKind::Pointer { elem, .. } => Some(
                self.interner
                    .get(self.normalization.normalize(*elem))?
                    .clone(),
            ),
            _ => None,
        };
        let actual_kind = self.interner.get(actual)?.clone();
        let plan = nia_sema::classify_implicit_address(
            &expected_kind,
            expected_elem_kind.as_ref(),
            actual,
            &actual_kind,
            |left, right| self.types_match(left, right),
        )?;
        let address_is_readonly = match plan {
            nia_sema::ImplicitAddressPlan::Direct {
                pointer_is_readonly,
            } => pointer_is_readonly,
            nia_sema::ImplicitAddressPlan::ArrayToSlice {
                pointer_is_readonly,
                ..
            } => pointer_is_readonly,
        };
        if !self.can_form_implicit_address(expr, actual, address_is_readonly) {
            return None;
        }
        let (is_readonly, slice_readonly) = match plan {
            nia_sema::ImplicitAddressPlan::Direct {
                pointer_is_readonly,
            } => {
                self.record_address_of_coercion(
                    expr,
                    AddressOfCoercion {
                        source_ty: actual,
                        target_ty: expected,
                        is_readonly: pointer_is_readonly,
                    },
                );
                return Some(expected);
            }
            nia_sema::ImplicitAddressPlan::ArrayToSlice {
                pointer_is_readonly,
                slice_is_readonly,
            } => (pointer_is_readonly, slice_is_readonly),
        };
        let TyKind::Array { .. } = actual_kind else {
            return None;
        };
        let pointer_ty = self.interner.intern(TyKind::Pointer {
            is_readonly,
            elem: actual,
        });
        self.record_address_of_coercion(
            expr,
            AddressOfCoercion {
                source_ty: actual,
                target_ty: pointer_ty,
                is_readonly,
            },
        );
        self.record_pointer_array_to_slice_node_coercion(
            expr,
            PointerArrayToSliceCoercion {
                pointer_ty,
                array_ty: actual,
                slice_ty: expected,
                is_readonly: slice_readonly,
            },
        );
        Some(expected)
    }

    pub(crate) fn can_form_implicit_address(
        &mut self,
        expr: &Expr,
        actual: InternedTyId,
        is_readonly: bool,
    ) -> bool {
        if !is_readonly {
            self.is_place_expr(expr) && self.not_assignable_reason(expr).is_none()
        } else if self.is_place_expr(expr) {
            self.not_addressable_reason(expr).is_none()
        } else {
            self.not_materializable_reason(Some(actual)).is_none()
        }
    }

    pub(crate) fn coerce_auto_closure_callable_view(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalization.normalize(expected);
        let actual = self.normalization.normalize(actual);
        let Some(TyKind::ClosureState { closure_id, .. }) = self.interner.get(actual).cloned()
        else {
            return None;
        };
        let Some(TyKind::Callable { is_readonly, .. }) = self.interner.get(expected).cloned()
        else {
            return None;
        };
        if is_readonly {
            if self.is_place_expr(expr) {
                if self.not_addressable_reason(expr).is_some() {
                    return None;
                }
            } else if self.not_materializable_reason(Some(actual)).is_some() {
                return None;
            }
        } else if !self.is_place_expr(expr) || self.not_assignable_reason(expr).is_some() {
            return None;
        }
        let state_ty = self.interner.intern(TyKind::Pointer {
            is_readonly,
            elem: actual,
        });
        self.coerce_closure_pointer_to_callable(expected, state_ty)?;
        self.record_closure_callable_view_coercion(
            expr,
            ClosureCallableViewCoercion {
                closure_id,
                source_ty: actual,
                state_ty,
                target_ty: expected,
                is_readonly,
            },
        );
        Some(expected)
    }

    /// The type of tuple field `index` read through `lhs_ty`, a tuple or
    /// tuple struct or a pointer to one, or `None` when there is no such
    /// field. It reports nothing; see [`Self::tuple_field_type`].
    pub(crate) fn tuple_field_type_for_inference(
        &mut self,
        lhs_ty: InternedTyId,
        index: usize,
    ) -> Option<InternedTyId> {
        match self
            .interner
            .get(self.normalization.normalize(lhs_ty))
            .cloned()?
        {
            TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. } => {
                self.tuple_field_type_for_inference(elem, index)
            }
            TyKind::Tuple(elems) => elems.get(index).copied(),
            TyKind::Nominal { def_id, .. } => {
                let resolved = self.resolved_struct_signature(def_id)?;
                if !resolved.signature.is_tuple {
                    return None;
                }
                let name = resolved.signature.fields.get(index)?.name;
                self.field_ty_for_aggregate_ty(lhs_ty, &name)
            }
            _ => None,
        }
    }

    pub(crate) fn tuple_field_type(
        &mut self,
        span: Span,
        lhs_ty: InternedTyId,
        index: usize,
    ) -> InternedTyId {
        match self
            .interner
            .get(self.normalization.normalize(lhs_ty))
            .cloned()
        {
            Some(TyKind::Pointer { elem, .. }) | Some(TyKind::VolatilePointer { elem, .. }) => {
                self.tuple_field_type(span, elem, index)
            }
            Some(TyKind::Tuple(elems)) => elems.get(index).copied().unwrap_or_else(|| {
                let arity = elems.len();
                let summary = format!(
                    "tuple field index {index} is out of bounds for tuple of arity {arity}"
                );
                let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                    .primary(span, summary)
                    .note(format!(
                        "this tuple has {arity} field(s), indexed from zero"
                    ));
                diagnostic = diagnostic.help(tuple_index_help(arity));
                self.diagnostics.push(diagnostic.finish());
                self.error()
            }),
            Some(TyKind::Nominal { def_id, .. }) => {
                let Some(resolved) = self.resolved_struct_signature(def_id) else {
                    let summary = format!(
                        "cannot project tuple field .{index} from {}",
                        self.ty_name(lhs_ty)
                    );
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                            .primary(span, summary)
                            .note("the receiver is not a resolved tuple-struct type")
                            .help("use a named field, or access a tuple-struct field within its declaration")
                            .finish(),
                    );
                    return self.error();
                };
                if !resolved.signature.is_tuple {
                    let summary = format!(
                        "cannot project tuple field .{index} from {}",
                        self.ty_name(lhs_ty)
                    );
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                            .primary(span, summary)
                            .note("the receiver is a named-field struct, not a tuple struct")
                            .help("use the struct's named field instead of a numeric tuple index")
                            .finish(),
                    );
                    return self.error();
                }
                let arity = resolved.signature.fields.len();
                let Some(field) = resolved.signature.fields.get(index) else {
                    let summary = format!(
                        "tuple field index {index} is out of bounds for tuple struct of arity {arity}"
                    );
                    let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                        .primary(span, summary)
                        .note(format!(
                            "this tuple struct has {arity} field(s), indexed from zero"
                        ));
                    diagnostic = diagnostic.help(tuple_index_help(arity));
                    self.diagnostics.push(diagnostic.finish());
                    return self.error();
                };
                self.field_ty_for_aggregate_ty(lhs_ty, &field.name)
                    .unwrap_or_else(|| self.error())
            }
            _ if self.is_error_recovery_ty(lhs_ty) => self.error(),
            _ => {
                let summary = format!(
                    "cannot project tuple field .{index} from {}",
                    self.ty_name(lhs_ty)
                );
                self.diagnostics.push(
                    Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                        .primary(span, summary)
                        .note("numeric tuple projection requires a tuple or tuple-struct value")
                        .help("use a named field or change the receiver to a tuple value")
                        .finish(),
                );
                self.error()
            }
        }
    }

    pub(crate) fn symbol_name(&self, symbol: SymbolId) -> String {
        symbol_text_or_unresolved(self.symbols, symbol)
    }

    pub(crate) fn expect_ty_kind(&self, ty: InternedTyId) -> &TyKind {
        type_kind_or_error(&self.interner, ty)
    }

    pub(crate) fn is_error_ty(&self, ty: InternedTyId) -> bool {
        matches!(self.interner.get(ty), Some(TyKind::Error))
    }

    /// Returns whether a structural type contains the body checker's recovery
    /// type. Composite expressions keep their shape so independent children
    /// can still be checked, but that shape must not be treated as a valid
    /// semantic value by downstream rules.
    pub(crate) fn is_error_recovery_ty(&self, ty: InternedTyId) -> bool {
        let mut pending = vec![ty];
        let mut seen = HashSet::new();
        while let Some(current) = pending.pop() {
            let current = self.normalization.normalize(current);
            if !seen.insert(current) {
                continue;
            }
            if self.is_error_ty(current) {
                return true;
            }
            if let Some(kind) = self.interner.get(current) {
                kind.visit_referenced_types(|referenced| pending.push(referenced));
            }
        }
        false
    }

    pub(crate) fn non_error_ty(&self, ty: InternedTyId) -> Option<InternedTyId> {
        (!self.is_error_ty(ty)).then_some(ty)
    }

    pub(crate) fn normalize_aliases(&mut self, ty: InternedTyId) -> InternedTyId {
        self.normalization
            .normalized
            .get(&ty)
            .copied()
            .unwrap_or(ty)
    }

    pub(crate) fn optional_elem_ty(&self, ty: InternedTyId) -> Option<InternedTyId> {
        match self.interner.get(ty) {
            Some(TyKind::Optional { elem }) => Some(*elem),
            _ => None,
        }
    }

    pub(crate) fn error_union_parts(
        &self,
        ty: InternedTyId,
    ) -> Option<(InternedTyId, InternedTyId)> {
        match self.interner.get(ty) {
            Some(TyKind::ErrorUnion { error, value }) => Some((*error, *value)),
            _ => None,
        }
    }

    pub(crate) fn normalize_projection(&mut self, ty: InternedTyId) -> InternedTyId {
        self.normalize_projection_inner(ty, &mut Vec::new())
    }

    fn normalize_projection_inner(
        &mut self,
        ty: InternedTyId,
        active_projections: &mut Vec<ProjectionNormalizationKey>,
    ) -> InternedTyId {
        let ty = self.normalize_aliases_in_type(ty);
        match self.interner.get(ty).cloned() {
            Some(TyKind::Tuple(elems)) => {
                let elems = elems
                    .into_iter()
                    .map(|elem| self.normalize_projection_inner(elem, active_projections))
                    .collect();
                self.interner.intern(TyKind::Tuple(elems))
            }
            Some(TyKind::Pointer { is_readonly, elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner.intern(TyKind::Pointer { is_readonly, elem })
            }
            Some(TyKind::VolatilePointer { is_readonly, elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner
                    .intern(TyKind::VolatilePointer { is_readonly, elem })
            }
            Some(TyKind::Slice { is_readonly, elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner.intern(TyKind::Slice { is_readonly, elem })
            }
            Some(TyKind::SlicePointee { elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner.intern(TyKind::SlicePointee { elem })
            }
            Some(TyKind::Array { len, elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner.intern(TyKind::Array { len, elem })
            }
            Some(TyKind::Range { kind, bound }) => {
                let bound =
                    bound.map(|bound| self.normalize_projection_inner(bound, active_projections));
                self.interner.intern(TyKind::Range { kind, bound })
            }
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            }) => {
                let params = params
                    .into_iter()
                    .map(|param| self.normalize_projection_inner(param, active_projections))
                    .collect();
                let return_type = self.normalize_projection_inner(return_type, active_projections);
                self.interner.intern(TyKind::FunctionPointer {
                    params,
                    return_type,
                    is_variadic,
                    abi,
                })
            }
            Some(TyKind::Callable {
                is_readonly,
                params,
                return_type,
            }) => {
                let params = params
                    .into_iter()
                    .map(|param| self.normalize_projection_inner(param, active_projections))
                    .collect();
                let return_type = self.normalize_projection_inner(return_type, active_projections);
                self.interner.intern(TyKind::Callable {
                    is_readonly,
                    params,
                    return_type,
                })
            }
            Some(TyKind::CallablePointee {
                params,
                return_type,
            }) => {
                let params = params
                    .into_iter()
                    .map(|param| self.normalize_projection_inner(param, active_projections))
                    .collect();
                let return_type = self.normalize_projection_inner(return_type, active_projections);
                self.interner.intern(TyKind::CallablePointee {
                    params,
                    return_type,
                })
            }
            Some(TyKind::ClosureState {
                closure_id,
                owner_instance,
                captures,
                params,
                return_type,
            }) => {
                // Concrete callable values can retain associated projections
                // from generic argument inference. Normalize their components
                // just like callable views, including the instance identity,
                // so the state signature and its body locals agree in BIR.
                let captures = captures
                    .into_iter()
                    .map(|ty| self.normalize_projection_inner(ty, active_projections))
                    .collect();
                let params = params
                    .into_iter()
                    .map(|ty| self.normalize_projection_inner(ty, active_projections))
                    .collect();
                let return_type = self.normalize_projection_inner(return_type, active_projections);
                let owner_instance = owner_instance.map(|owner| nia_ty::ClosureOwnerInstance {
                    arg_module_id: owner.arg_module_id,
                    self_arg: owner
                        .self_arg
                        .map(|ty| self.normalize_projection_inner(ty, active_projections)),
                    args: owner
                        .args
                        .into_iter()
                        .map(|ty| self.normalize_projection_inner(ty, active_projections))
                        .collect(),
                    const_args: owner
                        .const_args
                        .into_iter()
                        .map(|mut arg| {
                            arg.map_types(|ty| {
                                self.normalize_projection_inner(ty, active_projections)
                            });
                            arg
                        })
                        .collect(),
                });
                self.interner.intern(TyKind::ClosureState {
                    closure_id,
                    owner_instance,
                    captures,
                    params,
                    return_type,
                })
            }
            Some(TyKind::FunctionItem {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
                params,
                return_type,
                is_variadic,
            }) => {
                let self_arg =
                    self_arg.map(|ty| self.normalize_projection_inner(ty, active_projections));
                let args = args
                    .into_iter()
                    .map(|ty| self.normalize_projection_inner(ty, active_projections))
                    .collect();
                let const_args = const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.normalize_projection_inner(ty, active_projections));
                        arg
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|ty| self.normalize_projection_inner(ty, active_projections))
                    .collect();
                let return_type = self.normalize_projection_inner(return_type, active_projections);
                self.interner.intern(TyKind::FunctionItem {
                    def_id,
                    arg_module_id,
                    self_arg,
                    args,
                    const_args,
                    params,
                    return_type,
                    is_variadic,
                })
            }
            Some(TyKind::Optional { elem }) => {
                let elem = self.normalize_projection_inner(elem, active_projections);
                self.interner.intern(TyKind::Optional { elem })
            }
            Some(TyKind::ErrorUnion { error, value }) => {
                let error = self.normalize_projection_inner(error, active_projections);
                let value = self.normalize_projection_inner(value, active_projections);
                self.interner.intern(TyKind::ErrorUnion { error, value })
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                let args = args
                    .into_iter()
                    .map(|arg| self.normalize_projection_inner(arg, active_projections))
                    .collect();
                self.interner.intern(TyKind::Nominal {
                    def_id,
                    args,
                    const_args,
                })
            }
            Some(TyKind::BuiltinTrait { trait_id, args }) => {
                let args = args
                    .into_iter()
                    .map(|arg| self.normalize_projection_inner(arg, active_projections))
                    .collect();
                self.interner
                    .intern(TyKind::BuiltinTrait { trait_id, args })
            }
            Some(TyKind::BuiltinType(_)) => ty,
            Some(TyKind::TraitObject {
                is_readonly,
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }) => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.normalize_projection_inner(arg, active_projections))
                    .collect();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.normalize_projection_inner(ty, active_projections));
                        arg
                    })
                    .collect();
                let associated_type_bindings = associated_type_bindings
                    .into_iter()
                    .map(|binding| nia_ty::AssociatedTypeBindingTy {
                        trait_id: binding.trait_id,
                        trait_args: binding
                            .trait_args
                            .into_iter()
                            .map(|arg| self.normalize_projection_inner(arg, active_projections))
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .into_iter()
                            .map(|mut arg| {
                                arg.map_types(|ty| {
                                    self.normalize_projection_inner(ty, active_projections)
                                });
                                arg
                            })
                            .collect(),
                        name: binding.name,
                        ty: self.normalize_projection_inner(binding.ty, active_projections),
                    })
                    .collect();
                self.interner.intern(TyKind::TraitObject {
                    is_readonly,
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings,
                })
            }
            Some(TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }) => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.normalize_projection_inner(arg, active_projections))
                    .collect();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.normalize_projection_inner(ty, active_projections));
                        arg
                    })
                    .collect();
                let associated_type_bindings = associated_type_bindings
                    .into_iter()
                    .map(|binding| nia_ty::AssociatedTypeBindingTy {
                        trait_id: binding.trait_id,
                        trait_args: binding
                            .trait_args
                            .into_iter()
                            .map(|arg| self.normalize_projection_inner(arg, active_projections))
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .into_iter()
                            .map(|mut arg| {
                                arg.map_types(|ty| {
                                    self.normalize_projection_inner(ty, active_projections)
                                });
                                arg
                            })
                            .collect(),
                        name: binding.name,
                        ty: self.normalize_projection_inner(binding.ty, active_projections),
                    })
                    .collect();
                self.interner.intern(TyKind::TraitObjectPointee {
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings,
                })
            }
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
                ..
            }) => {
                let self_ty = self.normalize_projection_inner(self_ty, active_projections);
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.normalize_projection_inner(arg, active_projections))
                    .collect::<Vec<_>>();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.normalize_projection_inner(ty, active_projections));
                        arg
                    })
                    .collect::<Vec<_>>();
                let key = ProjectionNormalizationKey {
                    self_ty,
                    trait_id,
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                    name,
                };
                let projection = self.interner.intern(TyKind::Projection {
                    self_ty,
                    trait_id,
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                    name,
                });
                // Projection recursion is path-local. Compare the complete key semantically so
                // equivalent type handles or const spellings cannot reopen the same path.
                if (0..active_projections.len()).any(|index| {
                    let active = active_projections[index].clone();
                    self.projection_normalization_keys_equivalent(&active, &key)
                }) {
                    return projection;
                }
                active_projections.push(key.clone());
                let normalized = self
                    .resolve_associated_type_projection(
                        self_ty,
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        &name,
                    )
                    .map(|resolved| self.normalize_projection_inner(resolved, active_projections))
                    .unwrap_or(projection);
                active_projections.pop();
                normalized
            }
            Some(
                TyKind::Error
                | TyKind::ConstOnly
                | TyKind::Opaque
                | TyKind::Primitive(_)
                | TyKind::Vector { .. }
                | TyKind::GenericParam(_)
                | TyKind::SelfParam,
            )
            | None => ty,
        }
    }

    fn projection_normalization_keys_equivalent(
        &mut self,
        left: &ProjectionNormalizationKey,
        right: &ProjectionNormalizationKey,
    ) -> bool {
        left.name == right.name
            && left.trait_id == right.trait_id
            && left.trait_args.len() == right.trait_args.len()
            && left.trait_const_args.len() == right.trait_const_args.len()
            && self.types_equivalent_without_projection_resolution(left.self_ty, right.self_ty)
            && left
                .trait_args
                .iter()
                .zip(&right.trait_args)
                .all(|(left, right)| {
                    self.types_equivalent_without_projection_resolution(*left, *right)
                })
            && self.const_generic_arg_slices_match(&left.trait_const_args, &right.trait_const_args)
    }

    pub(crate) fn resolve_associated_type_projection(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        trait_const_args: &[ConstGenericArg],
        name: &SymbolId,
    ) -> Option<InternedTyId> {
        let assumptions = self.current_trait_goals();
        let associated_type_assumptions = self.current_associated_type_assumptions();
        let callable_assumptions = self.current_callable_assumptions();
        let const_expr_values = self.const_expr_values_for_trait_solver(trait_const_args);
        let const_expr_value = |id, ty| const_expr_values.get(&(id, ty)).cloned();
        let program_signature_scope = self.program_signature_scope;
        let program_fieldless_enum =
            move |def_id| program_signature_scope.has_fieldless_enum(def_id);
        let context = TraitSolverContext {
            type_store: self.type_store,
            normalization: self.normalization,
            trait_impls: self.program_trait_impls,
            trait_impl_index: self.program_trait_impl_index,
            layouts: Some(self.layouts),
            program_layouts: self.program.layouts,
            type_layout: self.program.type_layout,
            local_module_id: self.defs.module_id,
            local_enums: self.signatures.enums,
            program_fieldless_enum: Some(&program_fieldless_enum),
            const_expr_value: Some(&const_expr_value),
            // Program trait facts already carry the witness scope. Method
            // visibility is a separate capability and may contain no entry
            // for an implementation with only associated types.
            impl_is_visible: None,
        };
        let mut solver = context
            .solver_with_associated_type_assumptions(&assumptions, &associated_type_assumptions)
            .with_callable_assumptions(&callable_assumptions);
        let resolved = match solver.resolve_associated_type(
            self_ty,
            trait_id,
            trait_args,
            trait_const_args,
            name,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.record_internal(error);
                return None;
            }
        };
        // Implementations load on demand, as for a trait obligation: a
        // concrete projection that no loaded implementation defines asks the
        // loader for one, and the next round resolves it. A projection on a
        // generic parameter is the environment's, which no implementation
        // defines.
        if resolved.is_none() && !self.type_contains_generic_param(self_ty) {
            self.record_trait_provider_demand(self_ty, trait_id, trait_args);
        }
        resolved
    }

    pub(crate) fn expect_type(
        &mut self,
        span: Span,
        expected: InternedTyId,
        actual: InternedTyId,
        context: &str,
    ) {
        if self.is_error_recovery_ty(expected)
            || self.is_error_recovery_ty(actual)
            || self.types_match(expected, actual)
        {
            return;
        }
        let expected_name = self.ty_name(expected);
        let actual_name = self.ty_name(actual);
        let summary =
            format!("type mismatch in {context}: expected {expected_name}, got {actual_name}");
        let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
            .primary(span, summary)
            .note(format!(
                "this context requires `{expected_name}`, but the expression produces `{actual_name}`"
            ));
        if let Some((trait_id, trait_args, trait_const_args)) =
            self.trait_object_requirement(expected)
            && let Some(actual_self) = self.trait_object_candidate_self_type(actual)
        {
            let resolution = self.trait_object_explain_implementation(
                actual_self,
                trait_id,
                &trait_args,
                &trait_const_args,
            );
            let failure = match resolution {
                nia_trait_solve::TraitObligationResolution::Failed(failure) => {
                    Some(trait_obligation_explanation_kind(failure))
                }
                nia_trait_solve::TraitObligationResolution::Satisfied(_)
                | nia_trait_solve::TraitObligationResolution::Unavailable => None,
            };
            if let Some(failure) = failure {
                let actual_self_name = self.ty_name(actual_self);
                let trait_name = self.trait_ty_name(trait_id, &trait_args);
                let explanation = explain_trait_obligation(&actual_self_name, &trait_name, failure);
                diagnostic = diagnostic.note(explanation.note).help(explanation.help);
            } else {
                diagnostic = diagnostic.help(
                    "change the expression to the expected type, add an explicit conversion, or adjust the surrounding type annotation",
                );
            }
        } else {
            diagnostic = diagnostic.help(
                "change the expression to the expected type, add an explicit conversion, or adjust the surrounding type annotation",
            );
        }
        self.diagnostics.push(diagnostic.finish());
    }

    /// Returns the trait name required by a pointer-like trait-object type.
    /// This is derived from the lowered type fact rather than from a callsite
    /// spelling, so all argument, aggregate, and return-type mismatches share
    /// the same actionable explanation.
    fn trait_object_requirement(
        &self,
        ty: InternedTyId,
    ) -> Option<(TraitId, Vec<InternedTyId>, Vec<ConstGenericArg>)> {
        let ty = self.normalization.normalize(ty);
        let object = match self.interner.get(ty) {
            Some(TyKind::TraitObject {
                trait_id,
                trait_args,
                trait_const_args,
                ..
            }) => Some((*trait_id, trait_args.clone(), trait_const_args.clone())),
            Some(TyKind::Pointer { elem, .. }) | Some(TyKind::VolatilePointer { elem, .. }) => {
                let elem = self.normalization.normalize(*elem);
                match self.interner.get(elem) {
                    Some(TyKind::TraitObjectPointee {
                        trait_id,
                        trait_args,
                        trait_const_args,
                        ..
                    }) => Some((*trait_id, trait_args.clone(), trait_const_args.clone())),
                    _ => None,
                }
            }
            _ => None,
        }?;
        Some(object)
    }

    fn trait_object_candidate_self_type(&self, ty: InternedTyId) -> Option<InternedTyId> {
        let ty = self.normalization.normalize(ty);
        match self.interner.get(ty) {
            Some(TyKind::Pointer { elem, .. }) | Some(TyKind::VolatilePointer { elem, .. }) => {
                Some(self.normalization.normalize(*elem))
            }
            Some(TyKind::Array { .. }) => None,
            Some(TyKind::Slice { .. }) => None,
            Some(TyKind::Error) => None,
            _ => Some(ty),
        }
    }

    pub(crate) fn expect_expr_type(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
        context: &str,
    ) {
        if has_numeric_literal_suffix(expr) {
            if let Some(primitive) = integer_literal_suffix_ty(expr) {
                let suffix_ty = self.primitive(primitive);
                self.check_integer_literal_range(expr, suffix_ty, "literal suffix");
                if self.types_match(expected, suffix_ty) {
                    self.materialize_literal_expr_type(expr, suffix_ty);
                    return;
                }
            }
            if let Some(primitive) = float_literal_suffix_ty(expr) {
                let suffix_ty = self.primitive(primitive);
                self.check_float_literal_target(expr, suffix_ty, "literal suffix");
                if self.types_match(expected, suffix_ty) {
                    self.materialize_literal_expr_type(expr, suffix_ty);
                    return;
                }
            }
        }
        if let Some(coerced) =
            self.adapt_expr_to_expected_type(expr, expected, actual, false, false)
        {
            self.record_expr_node_type(expr, coerced);
            return;
        }
        if !has_numeric_literal_suffix(expr)
            && self.check_integer_literal_range(expr, expected, context)
        {
            self.materialize_literal_expr_type(expr, expected);
            return;
        }
        if !has_numeric_literal_suffix(expr)
            && self.check_float_literal_target(expr, expected, context)
        {
            self.materialize_literal_expr_type(expr, expected);
            return;
        }
        self.expect_type(expr.span, expected, actual, context);
    }

    pub(crate) fn is_const_only_ty(&self, ty: InternedTyId) -> bool {
        matches!(self.interner.get(ty), Some(TyKind::ConstOnly))
    }

    pub(crate) fn literal_array_expected_from_slice_expected(
        &mut self,
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let expected = self.normalization.normalize(expected?);
        match self.interner.get(expected).cloned() {
            Some(TyKind::Slice { elem, .. }) => Some(self.interner.intern(TyKind::Array {
                len: ArrayLenTy::Infer,
                elem,
            })),
            _ => None,
        }
    }

    pub(crate) fn coerce_pointer_array_to_slice(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalization.normalize(expected);
        let actual = self.normalization.normalize(actual);
        let Some(TyKind::Slice {
            is_readonly: expected_readonly,
            elem: expected_elem,
        }) = self.interner.get(expected).cloned()
        else {
            return None;
        };
        let Some(TyKind::Pointer {
            is_readonly: actual_readonly,
            elem: actual_elem,
        }) = self.interner.get(actual).cloned()
        else {
            return None;
        };
        if !expected_readonly && actual_readonly {
            return None;
        }
        let actual_elem = self.normalization.normalize(actual_elem);
        let Some(TyKind::Array {
            elem: actual_array_elem,
            ..
        }) = self.interner.get(actual_elem).cloned()
        else {
            return None;
        };
        if !self.types_match(expected_elem, actual_array_elem) {
            return None;
        }
        self.record_pointer_array_to_slice_node_coercion(
            expr,
            PointerArrayToSliceCoercion {
                pointer_ty: actual,
                array_ty: actual_elem,
                slice_ty: expected,
                is_readonly: expected_readonly,
            },
        );
        Some(expected)
    }

    pub(crate) fn pointer_array_slice_type(
        &mut self,
        actual: InternedTyId,
    ) -> Option<(InternedTyId, InternedTyId, bool)> {
        let actual = self.normalization.normalize(actual);
        let Some(TyKind::Pointer {
            is_readonly,
            elem: array_ty,
        }) = self.interner.get(actual).cloned()
        else {
            return None;
        };
        let array_ty = self.normalization.normalize(array_ty);
        let Some(TyKind::Array { elem, .. }) = self.interner.get(array_ty).cloned() else {
            return None;
        };
        let slice_ty = self.interner.intern(TyKind::Slice { is_readonly, elem });
        Some((array_ty, slice_ty, is_readonly))
    }

    pub(crate) fn coerce_mutable_pointer_to_readonly(
        &mut self,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        let expected = self.normalization.normalize(expected);
        let actual = self.normalization.normalize(actual);
        match (
            self.interner.get(expected).cloned(),
            self.interner.get(actual).cloned(),
        ) {
            (
                Some(TyKind::Pointer {
                    is_readonly: true,
                    elem: expected_elem,
                }),
                Some(TyKind::Pointer {
                    is_readonly: false,
                    elem: actual_elem,
                }),
            ) if self.types_match(expected_elem, actual_elem) => Some(expected),
            (
                Some(TyKind::VolatilePointer {
                    is_readonly: true,
                    elem: expected_elem,
                }),
                Some(TyKind::VolatilePointer {
                    is_readonly: false,
                    elem: actual_elem,
                }),
            ) if self.types_match(expected_elem, actual_elem) => Some(expected),
            (
                Some(TyKind::Slice {
                    is_readonly: true,
                    elem: expected_elem,
                }),
                Some(TyKind::Slice {
                    is_readonly: false,
                    elem: actual_elem,
                }),
            ) if self.types_match(expected_elem, actual_elem) => Some(expected),
            _ => None,
        }
    }

    pub(crate) fn materialize_literal_expr_type(&mut self, expr: &Expr, ty: InternedTyId) {
        self.record_expr_node_type(expr, ty);
        if let ExprKind::Unary {
            op: UnaryOp::Neg,
            expr: inner,
        } = &expr.kind
        {
            self.record_expr_node_type(inner, ty);
        }
    }

    pub(crate) fn check_integer_literal_range(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        context: &str,
    ) -> bool {
        let expected = self.normalization.normalize(expected);
        let Some(TyKind::Primitive(primitive)) = self.interner.get(expected).cloned() else {
            return false;
        };
        if !primitive.is_integer() {
            return false;
        }
        // Contextual typing, operator checking, and the enclosing assignment
        // can validate the same literal. Own that validation by source node
        // and destination type, including literals too large to parse as u128.
        if !matches!(expr.kind, ExprKind::Integer(_))
            && !matches!(&expr.kind, ExprKind::Unary { op: UnaryOp::Neg, expr }
                if matches!(expr.kind, ExprKind::Integer(_)))
        {
            return false;
        }
        if !self
            .checked_integer_literals
            .insert((expr.node_key.clone(), primitive))
        {
            return true;
        }
        let Some(value) = integer_literal_value(expr) else {
            let literal = match &expr.kind {
                ExprKind::Integer(text) => Some(text.as_str()),
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr,
                } => match &expr.kind {
                    ExprKind::Integer(text) => Some(text.as_str()),
                    _ => None,
                },
                _ => None,
            };
            let Some(literal) = literal else {
                return false;
            };
            let summary = format!(
                "integer literal `{literal}` is out of range for {} in {context}",
                self.ty_name(expected)
            );
            self.diagnostics.push(
                Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                    .primary(expr.span, summary)
                    .finish(),
            );
            return true;
        };
        if !value.fits_primitive_int(primitive, self.target.pointer_width()) {
            let value_name = value.display();
            let target_name = self.ty_name(expected);
            let summary = format!(
                "integer literal {value_name} is out of range for {target_name} in {context}"
            );
            let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                .primary(expr.span, summary)
                .note(format!(
                    "the literal value `{value_name}` cannot be represented by `{target_name}`"
                ));
            if let Some(wider) = wider_integer_type(primitive) {
                diagnostic = diagnostic.help(format!(
                    "use a value representable by `{target_name}`, or change the literal type to `{wider}`"
                ));
            } else {
                diagnostic = diagnostic.help(format!(
                    "use a value representable by `{target_name}` or adjust the literal value"
                ));
            }
            self.diagnostics.push(diagnostic.finish());
        }
        true
    }

    pub(crate) fn check_integer_literal_enum_backing_range(
        &mut self,
        expr: &Expr,
        expected_enum: InternedTyId,
        context: &str,
    ) -> bool {
        let Some(value) = integer_literal_value(expr) else {
            return false;
        };
        let Some(enum_id) = self.enum_global_def_id(expected_enum) else {
            return false;
        };
        let Some(signature) = self
            .resolved_enum_signature(enum_id)
            .map(|resolved| resolved.signature)
        else {
            return false;
        };
        let backing_type = signature.backing_type;
        let backing_type = self.normalization.normalize(backing_type);
        let Some(TyKind::Primitive(primitive)) = self.interner.get(backing_type) else {
            return false;
        };
        if !primitive.is_integer() {
            return false;
        }
        if !value.fits_primitive_int(*primitive, self.target.pointer_width()) {
            let value_name = value.display();
            let enum_name = self.ty_name(expected_enum);
            let backing_name = self.ty_name(backing_type);
            let summary = format!(
                "integer literal {value_name} is out of range for {enum_name} backing type in {context}"
            );
            let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                .primary(expr.span, summary)
                .note(format!(
                    "`{enum_name}` uses `{backing_name}` as its backing type, which cannot represent `{value_name}`"
                ));
            if let Some(wider) = wider_integer_type(*primitive) {
                diagnostic = diagnostic.help(format!(
                    "use a value representable by `{backing_name}` or widen the enum backing type to `{wider}`"
                ));
            } else {
                diagnostic = diagnostic.help(format!(
                    "use a value representable by the `{backing_name}` backing type"
                ));
            }
            self.diagnostics.push(diagnostic.finish());
        }
        true
    }

    pub(crate) fn check_float_literal_target(
        &mut self,
        expr: &Expr,
        expected: InternedTyId,
        context: &str,
    ) -> bool {
        let Some(text) = float_literal_text(expr) else {
            return false;
        };
        let expected = self.normalization.normalize(expected);
        let Some(TyKind::Primitive(primitive)) = self.interner.get(expected) else {
            return false;
        };
        match primitive {
            PrimitiveTy::F32 => {
                if !nia_literals::eval_f32_literal(text).is_ok_and(f32::is_finite) {
                    let summary =
                        format!("float literal `{text}` is out of range for f32 in {context}");
                    let mut diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                        .primary(expr.span, summary)
                        .note(format!(
                            "the literal is not finite or cannot be represented by `{}`",
                            self.ty_name(expected)
                        ));
                    if nia_literals::eval_float_literal(text).is_ok_and(f64::is_finite) {
                        diagnostic = diagnostic.help(
                            "use an `f64` literal suffix or an `f64` target when the additional range is intended",
                        );
                    } else {
                        diagnostic = diagnostic.help(
                            "reduce the literal magnitude or use a representable finite value",
                        );
                    }
                    self.diagnostics.push(diagnostic.finish());
                }
                true
            }
            PrimitiveTy::F64 => {
                if !nia_literals::eval_float_literal(text).is_ok_and(f64::is_finite) {
                    let summary =
                        format!("float literal `{text}` is out of range for f64 in {context}");
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                            .primary(expr.span, summary)
                            .note(format!(
                                "the literal is not finite or cannot be represented by `{}`",
                                self.ty_name(expected)
                            ))
                            .help(
                                "reduce the literal magnitude or use a representable finite value",
                            )
                            .finish(),
                    );
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn numeric_literal_has_suffix(&self, expr: &Expr) -> bool {
        has_numeric_literal_suffix(expr)
    }

    pub(crate) fn report_invalid_numeric_literal_suffix(&mut self, expr: &Expr, kind: &str) {
        let suffix = numeric_literal_suffix_for_expr(expr).unwrap_or("<missing suffix>");
        let summary = format!("invalid {kind} literal suffix `{suffix}`");
        let valid_suffixes = if kind == "integer" {
            "i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, or usize"
        } else {
            "f32 or f64"
        };
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                .primary(expr.span, summary)
                .note(format!(
                    "`{suffix}` is not a valid {kind} suffix; this literal accepts {valid_suffixes}"
                ))
                .help(format!(
                    "replace `{suffix}` with a supported suffix, or remove the suffix and let the context determine the type"
                ))
                .finish(),
        );
    }

    pub(crate) fn expect_integer(&mut self, span: Span, actual: InternedTyId, context: &str) {
        if self.is_error_recovery_ty(actual) || self.is_integer(actual) {
            return;
        }
        let actual_name = self.ty_name(actual);
        let summary = format!("type mismatch in {context}: expected integer, got {actual_name}");
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                .primary(span, summary)
                .note(format!(
                    "the operation requires an integer value, but this expression has type `{actual_name}`"
                ))
                .help("convert the value to an integer type before using it here")
                .finish(),
        );
    }

    /// Reports a failed trait obligation with the semantic context needed to
    /// repair it. The summary stays compact; the note and help distinguish a
    /// missing implementation from an ordinary type mismatch at the callsite.
    pub(crate) fn report_trait_bound_not_satisfied(
        &mut self,
        span: Span,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
    ) {
        let trait_name = self.trait_ty_name(trait_id, trait_args);
        let failure = match self.current_context_explain_trait_obligation_with_const_args(
            self_ty,
            trait_id,
            trait_args.to_vec(),
            Vec::new(),
        ) {
            nia_trait_solve::TraitObligationResolution::Failed(failure) => {
                Some(trait_obligation_explanation_kind(failure))
            }
            nia_trait_solve::TraitObligationResolution::Satisfied(_) => {
                Some(TraitObligationExplanationKind::Unproven)
            }
            nia_trait_solve::TraitObligationResolution::Unavailable => None,
        };
        if let Some(failure) = failure {
            self.report_trait_bound_not_satisfied_with_failure(span, self_ty, trait_name, failure);
        }
    }

    pub(crate) fn report_trait_bound_not_satisfied_with_solver_failure(
        &mut self,
        span: Span,
        self_ty: InternedTyId,
        trait_name: impl Into<String>,
        failure: nia_trait_solve::TraitObligationFailure,
    ) {
        let failure = trait_obligation_explanation_kind(failure);
        self.report_trait_bound_not_satisfied_with_failure(span, self_ty, trait_name, failure);
    }

    pub(crate) fn report_trait_bound_not_satisfied_named(
        &mut self,
        span: Span,
        self_ty: InternedTyId,
        trait_name: impl Into<String>,
    ) {
        self.report_trait_bound_not_satisfied_with_failure(
            span,
            self_ty,
            trait_name,
            TraitObligationExplanationKind::Unproven,
        );
    }

    pub(crate) fn report_trait_bound_not_satisfied_with_failure(
        &mut self,
        span: Span,
        self_ty: InternedTyId,
        trait_name: impl Into<String>,
        failure: TraitObligationExplanationKind,
    ) {
        let self_name = self.ty_name(self_ty);
        let trait_name = trait_name.into();
        let explanation = explain_trait_obligation(&self_name, &trait_name, failure);
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, explanation.summary.clone())
                .primary(span, explanation.summary)
                .note(explanation.note)
                .help(explanation.help)
                .finish(),
        );
    }

    pub(crate) fn report_associated_type_binding_unresolved(
        &mut self,
        span: Span,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        name: SymbolId,
    ) {
        let trait_name = self.trait_ty_name(trait_id, trait_args);
        let name = self.symbol_name(name);
        let explanation = nia_diagnostic::explain_associated_type_binding(&trait_name, &name, None);
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, explanation.summary.clone())
                .primary(span, explanation.summary)
                .note(explanation.note)
                .help(explanation.help)
                .finish(),
        );
    }

    pub(crate) fn report_associated_type_binding_mismatch(
        &mut self,
        span: Span,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        name: SymbolId,
        expected: InternedTyId,
        actual: InternedTyId,
    ) {
        let trait_name = self.trait_ty_name(trait_id, trait_args);
        let name = self.symbol_name(name);
        let expected_name = self.ty_name(expected);
        let actual_name = self.ty_name(actual);
        let explanation = nia_diagnostic::explain_associated_type_binding(
            &trait_name,
            &name,
            Some((&expected_name, &actual_name)),
        );
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, explanation.summary.clone())
                .primary(span, explanation.summary)
                .note(explanation.note)
                .help(explanation.help)
                .finish(),
        );
    }

    /// Checks source-level type compatibility after alias/projection
    /// normalization. The result is cached by interned pair, except when an
    /// unevaluated const expression occurs anywhere in the type shape. Such a
    /// value may become available later through const evaluation.
    pub(crate) fn types_match(&mut self, expected: InternedTyId, actual: InternedTyId) -> bool {
        if let Some(matches) = self.type_match_cache.get(&(expected, actual)).copied() {
            return matches;
        }
        let matches = self.types_match_normalized(expected, actual);
        if matches || !self.type_match_depends_on_unstable_const(expected, actual) {
            self.type_match_cache.insert((expected, actual), matches);
        }
        matches
    }

    fn type_match_depends_on_unstable_const(
        &self,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> bool {
        self.type_contains_unstable_const(expected, &mut HashSet::new())
            || self.type_contains_unstable_const(actual, &mut HashSet::new())
    }

    fn type_contains_unstable_const(
        &self,
        ty: InternedTyId,
        visited: &mut HashSet<InternedTyId>,
    ) -> bool {
        if !visited.insert(ty) {
            return false;
        }
        match self.interner.get(ty) {
            Some(TyKind::Array { len, elem }) => {
                matches!(len, ArrayLenTy::ConstExpr(_))
                    || self.type_contains_unstable_const(*elem, visited)
            }
            Some(TyKind::Pointer { elem, .. })
            | Some(TyKind::VolatilePointer { elem, .. })
            | Some(TyKind::Slice { elem, .. })
            | Some(TyKind::SlicePointee { elem }) => {
                self.type_contains_unstable_const(*elem, visited)
            }
            Some(TyKind::Optional { elem }) => self.type_contains_unstable_const(*elem, visited),
            Some(TyKind::Tuple(elems)) => elems
                .iter()
                .any(|elem| self.type_contains_unstable_const(*elem, visited)),
            Some(TyKind::ErrorUnion { error, value }) => {
                self.type_contains_unstable_const(*error, visited)
                    || self.type_contains_unstable_const(*value, visited)
            }
            Some(TyKind::Range { bound, .. }) => {
                bound.is_some_and(|bound| self.type_contains_unstable_const(bound, visited))
            }
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                ..
            })
            | Some(TyKind::Callable {
                params,
                return_type,
                ..
            })
            | Some(TyKind::CallablePointee {
                params,
                return_type,
            }) => {
                params
                    .iter()
                    .any(|param| self.type_contains_unstable_const(*param, visited))
                    || self.type_contains_unstable_const(*return_type, visited)
            }
            Some(TyKind::ClosureState {
                owner_instance,
                captures,
                params,
                return_type,
                ..
            }) => {
                owner_instance.as_ref().is_some_and(|owner| {
                    owner
                        .self_arg
                        .is_some_and(|ty| self.type_contains_unstable_const(ty, visited))
                        || owner
                            .args
                            .iter()
                            .any(|ty| self.type_contains_unstable_const(*ty, visited))
                        || owner.const_args.iter().any(|arg| {
                            matches!(arg.value, ConstGenericValue::ConstExpr(_))
                                || arg.any_type(|ty| self.type_contains_unstable_const(ty, visited))
                        })
                }) || captures
                    .iter()
                    .chain(params)
                    .any(|ty| self.type_contains_unstable_const(*ty, visited))
                    || self.type_contains_unstable_const(*return_type, visited)
            }
            Some(TyKind::Nominal {
                args, const_args, ..
            }) => {
                args.iter()
                    .any(|arg| self.type_contains_unstable_const(*arg, visited))
                    || const_args.iter().any(|arg| {
                        matches!(arg.value, ConstGenericValue::ConstExpr(_))
                            || arg.any_type(|ty| self.type_contains_unstable_const(ty, visited))
                    })
            }
            Some(TyKind::BuiltinTrait { args, .. }) => args
                .iter()
                .any(|arg| self.type_contains_unstable_const(*arg, visited)),
            Some(TyKind::TraitObject {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            })
            | Some(TyKind::TraitObjectPointee {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }) => {
                trait_args
                    .iter()
                    .any(|arg| self.type_contains_unstable_const(*arg, visited))
                    || trait_const_args.iter().any(|arg| {
                        matches!(arg.value, ConstGenericValue::ConstExpr(_))
                            || arg.any_type(|ty| self.type_contains_unstable_const(ty, visited))
                    })
                    || associated_type_bindings.iter().any(|binding| {
                        self.type_contains_unstable_const(binding.ty, visited)
                            || binding
                                .trait_args
                                .iter()
                                .any(|arg| self.type_contains_unstable_const(*arg, visited))
                            || binding.trait_const_args.iter().any(|arg| {
                                matches!(arg.value, ConstGenericValue::ConstExpr(_))
                                    || arg.any_type(|ty| {
                                        self.type_contains_unstable_const(ty, visited)
                                    })
                            })
                    })
            }
            Some(TyKind::Projection {
                self_ty,
                trait_args,
                trait_const_args,
                ..
            }) => {
                self.type_contains_unstable_const(*self_ty, visited)
                    || trait_args
                        .iter()
                        .any(|arg| self.type_contains_unstable_const(*arg, visited))
                    || trait_const_args.iter().any(|arg| {
                        matches!(arg.value, ConstGenericValue::ConstExpr(_))
                            || arg.any_type(|ty| self.type_contains_unstable_const(ty, visited))
                    })
            }
            Some(
                TyKind::Primitive(_)
                | TyKind::Opaque
                | TyKind::ConstOnly
                | TyKind::Vector { .. }
                | TyKind::BuiltinType(_)
                | TyKind::GenericParam(_)
                | TyKind::SelfParam
                | TyKind::FunctionItem { .. }
                | TyKind::Error,
            )
            | None => false,
        }
    }

    fn types_match_normalized(&mut self, expected: InternedTyId, actual: InternedTyId) -> bool {
        let expected = self.normalize_aliases_in_type(expected);
        let actual = self.normalize_aliases_in_type(actual);
        let expected = self.normalize_projection(expected);
        let actual = self.normalize_projection(actual);
        if self.is_never(actual) {
            return true;
        }
        if expected == actual {
            return true;
        }
        match (
            self.interner.get(expected).cloned(),
            self.interner.get(actual).cloned(),
        ) {
            (
                Some(TyKind::Pointer {
                    is_readonly: expected_const,
                    elem: expected_elem,
                }),
                Some(TyKind::Pointer {
                    is_readonly: actual_const,
                    elem: actual_elem,
                }),
            )
            | (
                Some(TyKind::VolatilePointer {
                    is_readonly: expected_const,
                    elem: expected_elem,
                }),
                Some(TyKind::VolatilePointer {
                    is_readonly: actual_const,
                    elem: actual_elem,
                }),
            )
            | (
                Some(TyKind::Slice {
                    is_readonly: expected_const,
                    elem: expected_elem,
                }),
                Some(TyKind::Slice {
                    is_readonly: actual_const,
                    elem: actual_elem,
                }),
            ) if expected_const == actual_const => {
                self.types_match_normalized(expected_elem, actual_elem)
            }
            (
                Some(TyKind::SlicePointee {
                    elem: expected_elem,
                }),
                Some(TyKind::SlicePointee { elem: actual_elem }),
            ) => self.types_match_normalized(expected_elem, actual_elem),
            (
                Some(TyKind::Optional {
                    elem: expected_elem,
                }),
                Some(TyKind::Optional { elem: actual_elem }),
            ) => self.types_match_normalized(expected_elem, actual_elem),
            (Some(TyKind::Tuple(expected)), Some(TyKind::Tuple(actual))) => {
                expected.len() == actual.len()
                    && expected
                        .iter()
                        .zip(actual)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, actual))
            }
            (
                Some(TyKind::ErrorUnion {
                    error: expected_error,
                    value: expected_value,
                }),
                Some(TyKind::ErrorUnion {
                    error: actual_error,
                    value: actual_value,
                }),
            ) => {
                self.types_match_normalized(expected_error, actual_error)
                    && self.types_match_normalized(expected_value, actual_value)
            }
            (
                Some(TyKind::Array {
                    len: ArrayLenTy::Infer,
                    elem: expected_elem,
                }),
                Some(TyKind::Array {
                    elem: actual_elem, ..
                }),
            ) if self.types_match_normalized(expected_elem, actual_elem) => true,
            (
                Some(TyKind::Array {
                    len: expected_len,
                    elem: expected_elem,
                }),
                Some(TyKind::Array {
                    len: actual_len,
                    elem: actual_elem,
                }),
            ) if self.types_match_normalized(expected_elem, actual_elem) => {
                // Type equality is used as a predicate by many callers. Array
                // length conversion failures should make the predicate false;
                // the context that produced the malformed length owns the
                // user-facing diagnostic.
                self.array_lengths_equivalent(&expected_len, &actual_len)
            }
            (
                Some(TyKind::Nominal {
                    def_id: expected_def,
                    args: expected_args,
                    const_args: expected_const_args,
                }),
                Some(TyKind::Nominal {
                    def_id: actual_def,
                    args: actual_args,
                    const_args: actual_const_args,
                }),
            ) => {
                expected_def == actual_def
                    && expected_args.len() == actual_args.len()
                    && expected_const_args.len() == actual_const_args.len()
                    && expected_args
                        .iter()
                        .zip(actual_args.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && expected_const_args
                        .iter()
                        .zip(actual_const_args.iter())
                        .all(|(expected, actual)| self.const_generic_args_match(expected, actual))
            }
            (
                Some(TyKind::BuiltinTrait {
                    trait_id: expected_trait,
                    args: expected_args,
                }),
                Some(TyKind::BuiltinTrait {
                    trait_id: actual_trait,
                    args: actual_args,
                }),
            ) => {
                expected_trait == actual_trait
                    && expected_args.len() == actual_args.len()
                    && expected_args
                        .iter()
                        .zip(actual_args)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, actual))
            }
            (
                Some(TyKind::Range {
                    kind: expected_kind,
                    bound: expected_bound,
                }),
                Some(TyKind::Range {
                    kind: actual_kind,
                    bound: actual_bound,
                }),
            ) if expected_kind == actual_kind => match (expected_bound, actual_bound) {
                (Some(expected_bound), Some(actual_bound)) => {
                    self.types_match_normalized(expected_bound, actual_bound)
                }
                (None, None) => true,
                _ => false,
            },
            (
                Some(TyKind::Projection {
                    self_ty: expected_self,
                    trait_id: expected_trait,
                    trait_args: expected_args,
                    trait_const_args: expected_const_args,
                    name: expected_name,
                    ..
                }),
                Some(TyKind::Projection {
                    self_ty: actual_self,
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    name: actual_name,
                    ..
                }),
            ) => {
                expected_trait == actual_trait
                    && expected_name == actual_name
                    && expected_args.len() == actual_args.len()
                    && expected_const_args.len() == actual_const_args.len()
                    && self.types_match_normalized(expected_self, actual_self)
                    && expected_args
                        .iter()
                        .zip(actual_args.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && expected_const_args
                        .iter()
                        .zip(actual_const_args.iter())
                        .all(|(expected, actual)| self.const_generic_args_match(expected, actual))
            }
            (
                Some(TyKind::TraitObject {
                    is_readonly: expected_const,
                    trait_id: expected_trait,
                    trait_args: expected_args,
                    trait_const_args: expected_const_args,
                    associated_type_bindings: expected_bindings,
                }),
                Some(TyKind::TraitObject {
                    is_readonly: actual_const,
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    associated_type_bindings: actual_bindings,
                }),
            ) => {
                expected_const == actual_const
                    && expected_trait == actual_trait
                    && expected_args.len() == actual_args.len()
                    && expected_const_args.len() == actual_const_args.len()
                    && expected_bindings.len() == actual_bindings.len()
                    && expected_args
                        .iter()
                        .zip(actual_args.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && expected_const_args
                        .iter()
                        .zip(actual_const_args.iter())
                        .all(|(expected, actual)| self.const_generic_args_match(expected, actual))
                    && self.associated_type_bindings_match(&expected_bindings, &actual_bindings)
            }
            (
                Some(TyKind::TraitObjectPointee {
                    trait_id: expected_trait,
                    trait_args: expected_args,
                    trait_const_args: expected_const_args,
                    associated_type_bindings: expected_bindings,
                }),
                Some(TyKind::TraitObjectPointee {
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    associated_type_bindings: actual_bindings,
                }),
            ) => {
                expected_trait == actual_trait
                    && expected_args.len() == actual_args.len()
                    && expected_const_args.len() == actual_const_args.len()
                    && expected_bindings.len() == actual_bindings.len()
                    && expected_args
                        .iter()
                        .zip(actual_args)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, actual))
                    && expected_const_args
                        .iter()
                        .zip(actual_const_args.iter())
                        .all(|(expected, actual)| self.const_generic_args_match(expected, actual))
                    && self.associated_type_bindings_match(&expected_bindings, &actual_bindings)
            }
            (
                Some(TyKind::FunctionPointer {
                    params: expected_params,
                    return_type: expected_return,
                    is_variadic: expected_variadic,
                    abi: expected_abi,
                }),
                Some(TyKind::FunctionPointer {
                    params: actual_params,
                    return_type: actual_return,
                    is_variadic: actual_variadic,
                    abi: actual_abi,
                }),
            ) => {
                expected_abi == actual_abi
                    && expected_variadic == actual_variadic
                    && expected_params.len() == actual_params.len()
                    && expected_params
                        .iter()
                        .zip(actual_params.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && self.types_match_normalized(expected_return, actual_return)
            }
            (
                Some(TyKind::Callable {
                    is_readonly: expected_readonly,
                    params: expected_params,
                    return_type: expected_return,
                    ..
                }),
                Some(TyKind::Callable {
                    is_readonly: actual_readonly,
                    params: actual_params,
                    return_type: actual_return,
                    ..
                }),
            ) => {
                expected_readonly == actual_readonly
                    && expected_params.len() == actual_params.len()
                    && expected_params
                        .iter()
                        .zip(actual_params.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && self.types_match_normalized(expected_return, actual_return)
            }
            (
                Some(TyKind::CallablePointee {
                    params: expected_params,
                    return_type: expected_return,
                    ..
                }),
                Some(TyKind::CallablePointee {
                    params: actual_params,
                    return_type: actual_return,
                    ..
                }),
            ) => {
                expected_params.len() == actual_params.len()
                    && expected_params
                        .iter()
                        .zip(actual_params.iter())
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && self.types_match_normalized(expected_return, actual_return)
            }
            (
                Some(TyKind::ClosureState {
                    closure_id: expected_id,
                    owner_instance: expected_owner,
                    captures: expected_captures,
                    params: expected_params,
                    return_type: expected_return,
                    ..
                }),
                Some(TyKind::ClosureState {
                    closure_id: actual_id,
                    owner_instance: actual_owner,
                    captures: actual_captures,
                    params: actual_params,
                    return_type: actual_return,
                    ..
                }),
            ) => {
                expected_id == actual_id
                    && self.closure_owner_instances_match(
                        expected_owner.as_ref(),
                        actual_owner.as_ref(),
                    )
                    && expected_captures.len() == actual_captures.len()
                    && expected_params.len() == actual_params.len()
                    && expected_captures
                        .iter()
                        .zip(actual_captures)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, actual))
                    && expected_params
                        .iter()
                        .zip(actual_params)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, actual))
                    && self.types_match_normalized(expected_return, actual_return)
            }
            _ => false,
        }
    }

    fn closure_owner_instances_match(
        &mut self,
        expected: Option<&nia_ty::ClosureOwnerInstance>,
        actual: Option<&nia_ty::ClosureOwnerInstance>,
    ) -> bool {
        match (expected, actual) {
            (None, None) => true,
            (Some(expected), Some(actual)) => {
                expected.arg_module_id == actual.arg_module_id
                    && expected.args.len() == actual.args.len()
                    && match (expected.self_arg, actual.self_arg) {
                        (Some(expected), Some(actual)) => {
                            self.types_match_normalized(expected, actual)
                        }
                        (None, None) => true,
                        _ => false,
                    }
                    && expected
                        .args
                        .iter()
                        .zip(&actual.args)
                        .all(|(expected, actual)| self.types_match_normalized(*expected, *actual))
                    && self.const_generic_arg_slices_match(&expected.const_args, &actual.const_args)
            }
            _ => false,
        }
    }

    /// Compares associated bindings as an unordered keyed set.
    ///
    /// Trait-object lowering preserves semantic binding identity but may
    /// rebuild every nested type during substitution. Matching by key first
    /// avoids making vector order or interned type identity part of equality.
    fn associated_type_bindings_match(
        &mut self,
        expected: &[AssociatedTypeBindingTy],
        actual: &[AssociatedTypeBindingTy],
    ) -> bool {
        if expected.len() != actual.len() {
            return false;
        }
        let mut used = vec![false; actual.len()];
        expected.iter().all(|expected_binding| {
            let Some(index) = actual
                .iter()
                .enumerate()
                .find_map(|(index, actual_binding)| {
                    (!used[index]
                        && actual_binding.name == expected_binding.name
                        && actual_binding.trait_id == expected_binding.trait_id
                        && actual_binding.trait_args.len() == expected_binding.trait_args.len()
                        && actual_binding.trait_const_args.len()
                            == expected_binding.trait_const_args.len()
                        && actual_binding
                            .trait_args
                            .iter()
                            .zip(expected_binding.trait_args.iter())
                            .all(|(actual, expected)| {
                                self.types_match_normalized(*expected, *actual)
                            })
                        && actual_binding
                            .trait_const_args
                            .iter()
                            .zip(expected_binding.trait_const_args.iter())
                            .all(|(actual, expected)| {
                                self.const_generic_args_match(expected, actual)
                            })
                        && self.types_match_normalized(expected_binding.ty, actual_binding.ty))
                    .then_some(index)
                })
            else {
                return false;
            };
            used[index] = true;
            true
        })
    }

    pub(crate) fn const_generic_args_match(
        &mut self,
        expected: &ConstGenericArg,
        actual: &ConstGenericArg,
    ) -> bool {
        self.types_match(expected.ty, actual.ty)
            && self.const_generic_values_match(expected.ty, &expected.value, &actual.value)
    }

    pub(crate) fn const_generic_arg_slices_match(
        &mut self,
        expected: &[ConstGenericArg],
        actual: &[ConstGenericArg],
    ) -> bool {
        expected.len() == actual.len()
            && expected
                .iter()
                .zip(actual)
                .all(|(expected, actual)| self.const_generic_args_match(expected, actual))
    }

    fn const_generic_values_match(
        &mut self,
        ty: InternedTyId,
        expected: &ConstGenericValue,
        actual: &ConstGenericValue,
    ) -> bool {
        if expected == actual {
            return true;
        }
        match (
            self.resolve_const_generic_value(ty, expected),
            self.resolve_const_generic_value(ty, actual),
        ) {
            (Some(ConstGenericValue::Int(left)), Some(ConstGenericValue::Int(right))) => {
                left.bits() == right.bits()
            }
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }

    fn resolve_const_generic_value(
        &mut self,
        ty: InternedTyId,
        value: &ConstGenericValue,
    ) -> Option<ConstGenericValue> {
        match value {
            ConstGenericValue::ConstExpr(id) => {
                self.const_expr_value_for_trait_solver(id.clone(), ty)
            }
            ConstGenericValue::Computation(_) => {
                let arg = ConstGenericArg {
                    ty,
                    value: value.clone(),
                };
                let result = self
                    .with_typed_const_query(|input| {
                        nia_const_check::evaluate_const_generic_arg(input, &arg)
                    })
                    .ok()?;
                if !result.diagnostics.is_empty() {
                    return None;
                }
                match result.value.ok()? {
                    nia_const_check::ConstValue::Int(value) => Some(ConstGenericValue::Int(value)),
                    nia_const_check::ConstValue::Bool(value) => {
                        Some(ConstGenericValue::Bool(value))
                    }
                    _ => None,
                }
            }
            ConstGenericValue::GenericParam(_) => None,
            ConstGenericValue::Layout { builtin, ty } => self.layout_of(*ty).map(|layout| {
                ConstGenericValue::Int(nia_ty::IntConst::unsigned(
                    layout.builtin_value(*builtin).into(),
                ))
            }),
            ConstGenericValue::Int(_) | ConstGenericValue::Bool(_) | ConstGenericValue::Char(_) => {
                Some(value.clone())
            }
        }
    }

    pub(crate) fn clone_for_type_compare(&self) -> BodyChecker<'a> {
        BodyChecker {
            editor_methods: None,
            failure: self.failure.clone(),
            type_store: self.type_store,
            active_item_tree: self.active_item_tree,
            defs: self.defs,
            program: self.program,
            values: self.values,
            locals: self.locals,
            semantic_uses: self.semantic_uses,
            const_semantic_uses: std::cell::OnceCell::new(),
            type_resolution: self.type_resolution,
            interner: BodyTypeCx::new(self.type_store, self.defs.module_id, self.failure.clone()),
            type_lowering: self.type_lowering,
            signatures: self.signatures,
            const_signatures: self.const_signatures,
            normalization: self.normalization,
            target: self.target,
            cpu_features: self.cpu_features,
            const_eval: self.const_eval,
            const_module: self.const_module,
            layouts: self.layouts,
            extensions: self.extensions.clone(),
            program_extension_methods: self.program_extension_methods,
            program_signature_scope: self.program_signature_scope,
            program_trait_impls: self.program_trait_impls,
            program_trait_impl_index: self.program_trait_impl_index,
            program_const_values: self.program_const_values,
            program_const_array_lengths: self.program_const_array_lengths,
            program_const_module: self.program_const_module,
            source_path: self.source_path,
            source_text: self.source_text,
            source_lines: std::cell::OnceCell::new(),
            symbols: self.symbols,
            extension_methods_by_id: self.extension_methods_by_id.clone(),
            extension_method_lookup_cache: self.extension_method_lookup_cache.clone(),
            callable_extension_methods_by_name: SymbolMap::default(),
            unowned_provider_demands: self.unowned_provider_demands.clone(),
            provider_demands_by_function: self.provider_demands_by_function.clone(),
            node_expr_types: FastHashMap::default(),
            checked_integer_literals: HashSet::new(),
            node_bracket_suffix_resolutions: FastHashMap::default(),
            node_expr_adjustments: FastHashMap::default(),
            node_builtin_values: FastHashMap::default(),
            node_associated_const_projections: FastHashMap::default(),
            node_array_repeat_counts: FastHashMap::default(),
            node_pattern_values: FastHashMap::default(),
            node_omitted_variants: FastHashMap::default(),
            node_resolved_calls: FastHashMap::default(),
            node_function_references: FastHashMap::default(),
            inferred_closures: self.inferred_closures.clone(),
            inferred_local_closures: self.inferred_local_closures.clone(),
            inferred_call_results: self.inferred_call_results.clone(),
            generic_instantiations: Vec::new(),
            function_facts: HashMap::new(),
            function_bodies: HashMap::new(),
            global_inits: HashMap::new(),
            static_init_refs: HashMap::new(),
            local_types: HashMap::new(),
            global_types: HashMap::new(),
            global_type_issues: HashMap::new(),
            body_check_rejections: Default::default(),
            const_types: HashMap::new(),
            method_receiver_kinds: HashMap::new(),
            traits_by_method_name: SymbolMap::default(),
            local_and_witness_traits_by_method: self.local_and_witness_traits_by_method.clone(),
            trait_impls_by_trait: FastHashMap::default(),
            def_trait_obligations_cache: FastHashMap::default(),
            trait_obligation_resolution_cache: FastHashMap::default(),
            dynamic_normalized_types: FastHashMap::default(),
            type_match_cache: FastHashMap::default(),
            diagnostics: Vec::new(),
            diagnostic_owners: Vec::new(),
            timing: self.timing,
            timing_module_id: self.timing_module_id,
            current_return: self.current_return,
            current_def_id: self.current_def_id,
            current_global_def_id: None,
            current_naked: self.current_naked,
            closure_ordinals: self.closure_ordinals.clone(),
            current_param_locals: self.current_param_locals.clone(),
            local_starts: std::cell::OnceCell::new(),
            const_context_depth: self.const_context_depth,
            body_filter: self.body_filter.clone(),
            flow_summary: None,
            product: self.product,
            checked_functions: self.checked_functions.clone(),
            pending_functions: self.pending_functions.clone(),
            profile: nia_timing::TimingAccumulator::default(),
        }
    }

    pub(crate) fn materialize_inferred_array_type(
        &mut self,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        self.materialize_inferred_array_type_inner(expected, actual)
    }

    fn materialize_inferred_array_type_inner(
        &mut self,
        expected: InternedTyId,
        actual: InternedTyId,
    ) -> Option<InternedTyId> {
        match (
            self.interner.get(expected).cloned(),
            self.interner.get(actual).cloned(),
        ) {
            (
                Some(TyKind::Array {
                    len: ArrayLenTy::Infer,
                    elem: expected_elem,
                }),
                Some(TyKind::Array {
                    elem: actual_elem, ..
                }),
            ) if self.types_match(expected_elem, actual_elem) => Some(actual),
            (
                Some(TyKind::Pointer { is_readonly, elem }),
                Some(TyKind::Pointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }),
            ) if is_readonly == actual_readonly => {
                let elem = self.materialize_inferred_array_type_inner(elem, actual_elem)?;
                Some(self.interner.intern(TyKind::Pointer { is_readonly, elem }))
            }
            (
                Some(TyKind::VolatilePointer { is_readonly, elem }),
                Some(TyKind::VolatilePointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }),
            ) if is_readonly == actual_readonly => {
                let elem = self.materialize_inferred_array_type_inner(elem, actual_elem)?;
                Some(
                    self.interner
                        .intern(TyKind::VolatilePointer { is_readonly, elem }),
                )
            }
            (
                Some(TyKind::Slice { is_readonly, elem }),
                Some(TyKind::Slice {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }),
            ) if is_readonly == actual_readonly => {
                let elem = self.materialize_inferred_array_type_inner(elem, actual_elem)?;
                Some(self.interner.intern(TyKind::Slice { is_readonly, elem }))
            }
            (
                Some(TyKind::SlicePointee { elem }),
                Some(TyKind::SlicePointee { elem: actual_elem }),
            ) => {
                let elem = self.materialize_inferred_array_type_inner(elem, actual_elem)?;
                Some(self.interner.intern(TyKind::SlicePointee { elem }))
            }
            (
                Some(TyKind::Range { kind, bound }),
                Some(TyKind::Range {
                    kind: actual_kind,
                    bound: actual_bound,
                }),
            ) if kind == actual_kind => match (bound, actual_bound) {
                (Some(bound), Some(actual_bound)) => {
                    let bound = self.materialize_inferred_array_type_inner(bound, actual_bound)?;
                    Some(self.interner.intern(TyKind::Range {
                        kind,
                        bound: Some(bound),
                    }))
                }
                (None, None) => Some(expected),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn def_id_for_node(
        &mut self,
        node_key: &nia_node_id::VersionedNodeKey,
        _span: Span,
        expected: DefKind,
    ) -> Option<DefId> {
        let def_id = self.defs.def_nodes.get(node_key)?;
        let def = self.defs.defs.get(def_id)?;
        if def.kind == expected {
            Some(def_id)
        } else {
            None
        }
    }

    pub(crate) fn ty_for_type(&mut self, ty: &TypeRef) -> InternedTyId {
        self.type_lowering
            .ty_for_key(&ty.node_key)
            .unwrap_or_else(|| self.error())
    }

    pub(crate) fn layout_of(&self, ty: InternedTyId) -> Option<nia_layout::TypeLayout> {
        let ty = self.normalization.normalize(ty);
        self.layouts
            .get()
            .and_then(|layouts| layouts.types.get(&ty))
            .cloned()
            .or_else(|| self.nominal_layout_of(ty))
    }

    fn nominal_layout_of(&self, ty: InternedTyId) -> Option<nia_layout::TypeLayout> {
        let kind = self.interner.get(ty)?;
        let TyKind::Nominal {
            def_id,
            args,
            const_args,
        } = kind
        else {
            return None;
        };
        if def_id.module_id == self.defs.module_id {
            return self
                .layouts
                .get()?
                .nominal_type_layout_with_const_args(*def_id, args, const_args);
        }
        let layouts = (self.program.layouts?)(def_id.module_id)?;
        layouts.nominal_type_layout_with_const_args(*def_id, args, const_args)
    }

    pub(crate) fn array_len_value(&self, len: &ArrayLenTy) -> Result<u64, String> {
        match len {
            ArrayLenTy::ConstValue(value) => Ok(*value),
            ArrayLenTy::Computation(expr) => self.computed_array_len_value(expr),
            ArrayLenTy::ConstExpr(id) => self
                .array_len_const_expr_value(id.clone())
                .ok_or_else(|| "array length was not evaluated by const".to_string()),
            ArrayLenTy::Builtin { builtin, ty } => {
                let Some(layout) = self.layout_of(*ty) else {
                    return Err(format!(
                        "cannot compute layout for array length builtin `@{}`",
                        builtin.name()
                    ));
                };
                Ok(layout.builtin_value(*builtin))
            }
            ArrayLenTy::Infer => Err("array length is not concrete".to_string()),
            ArrayLenTy::GenericParam(name) => Err(format!(
                "array length const generic `{}` is not substituted",
                self.symbol_name(*name)
            )),
        }
    }

    /// Whether two array lengths denote the same `usize`. Lengths compare
    /// symbolically in a generic body: a const parameter equals itself and a
    /// layout query equals the same query of an equivalent type, while a
    /// value and a symbol are different lengths even if some instance makes
    /// them equal. Values, including evaluated const expressions, compare by
    /// value.
    pub(crate) fn array_lengths_equivalent(
        &mut self,
        left: &ArrayLenTy,
        right: &ArrayLenTy,
    ) -> bool {
        if left == right {
            return true;
        }
        match (left, right) {
            (
                ArrayLenTy::Builtin {
                    builtin: left_builtin,
                    ty: left_ty,
                },
                ArrayLenTy::Builtin {
                    builtin: right_builtin,
                    ty: right_ty,
                },
            ) if left_builtin == right_builtin
                && self.types_equivalent_without_projection_resolution(*left_ty, *right_ty) =>
            {
                true
            }
            (ArrayLenTy::Computation(left), ArrayLenTy::Computation(right))
                if left.equivalent(right, &mut |l, r| {
                    self.types_equivalent_without_projection_resolution(l, r)
                }) =>
            {
                true
            }
            (ArrayLenTy::Infer, _) | (_, ArrayLenTy::Infer) => false,
            (ArrayLenTy::GenericParam(_), _) | (_, ArrayLenTy::GenericParam(_)) => false,
            _ => self
                .array_len_value_for_match(left)
                .zip(self.array_len_value_for_match(right))
                .is_some_and(|(left, right)| left == right),
        }
    }

    fn array_len_value_for_match(&mut self, len: &ArrayLenTy) -> Option<u64> {
        match len {
            ArrayLenTy::ConstValue(value) => Some(*value),
            ArrayLenTy::Computation(expr) => self.computed_array_len_value(expr).ok(),
            ArrayLenTy::ConstExpr(id) => {
                if let Some(value) = self.array_len_const_expr_value(id.clone()) {
                    return Some(value);
                }
                let usize_ty = self.primitive(PrimitiveTy::Usize);
                match self.const_expr_value_for_trait_solver(id.clone(), usize_ty)? {
                    ConstGenericValue::Int(value) => u64::try_from(value.bits()).ok(),
                    ConstGenericValue::Computation(_)
                    | ConstGenericValue::Bool(_)
                    | ConstGenericValue::Char(_)
                    | ConstGenericValue::GenericParam(_)
                    | ConstGenericValue::ConstExpr(_)
                    | ConstGenericValue::Layout { .. } => None,
                }
            }
            ArrayLenTy::Builtin { .. } => self.array_len_value(len).ok(),
            ArrayLenTy::Infer | ArrayLenTy::GenericParam(_) => None,
        }
    }

    pub(crate) fn ty_name(&self, ty: InternedTyId) -> String {
        match self.interner.get(ty) {
            Some(TyKind::Opaque) => "opaque".to_string(),
            Some(TyKind::Tuple(elems)) if elems.is_empty() => "()".to_string(),
            Some(TyKind::Tuple(elems)) => {
                let names = elems
                    .iter()
                    .map(|elem| self.ty_name(*elem))
                    .collect::<Vec<_>>();
                if names.len() == 1 {
                    format!("({},)", names[0])
                } else {
                    format!("({})", names.join(", "))
                }
            }
            Some(TyKind::Primitive(primitive)) => primitive.name().to_string(),
            Some(TyKind::Vector { elem, lanes }) => format!("{}x{lanes}", elem.name()),
            Some(TyKind::Pointer { is_readonly, elem }) => {
                let mut_part = if *is_readonly { "" } else { "mut " };
                format!("&{mut_part}{}", self.ty_name(*elem))
            }
            Some(TyKind::VolatilePointer { is_readonly, elem }) => {
                let mut_part = if *is_readonly { "" } else { "mut " };
                format!("^{mut_part}{}", self.ty_name(*elem))
            }
            Some(TyKind::Slice { is_readonly, elem }) => {
                let mut_part = if *is_readonly { "" } else { "mut " };
                format!("&{mut_part}[{}]", self.ty_name(*elem))
            }
            Some(TyKind::SlicePointee { elem }) => format!("[{}]", self.ty_name(*elem)),
            Some(TyKind::Array { len, elem }) => {
                format!("[{}; {}]", self.ty_name(*elem), self.array_len_name(len))
            }
            Some(TyKind::Range { kind, bound }) => self.range_ty_name(*kind, *bound),
            Some(TyKind::Optional { elem }) => format!("?{}", self.ty_name(*elem)),
            Some(TyKind::ErrorUnion { error, value }) => {
                format!("{}!{}", self.ty_name(*error), self.ty_name(*value))
            }
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            }) => {
                let mut params = params
                    .iter()
                    .map(|param| self.ty_name(*param))
                    .collect::<Vec<_>>();
                if *is_variadic {
                    params.push("...".to_string());
                }
                let return_part = if self.is_unit(*return_type) {
                    String::new()
                } else {
                    format!(" {}", self.ty_name(*return_type))
                };
                let prefix = if matches!(abi, nia_ty::FunctionPointerAbi::C) {
                    "&extern fun"
                } else {
                    "&fun"
                };
                format!("{prefix}({}){return_part}", params.join(", "))
            }
            Some(TyKind::Callable {
                is_readonly,
                params,
                return_type,
            }) => {
                let params = params
                    .iter()
                    .map(|param| self.ty_name(*param))
                    .collect::<Vec<_>>();
                let return_part = if self.is_unit(*return_type) {
                    String::new()
                } else {
                    format!(" {}", self.ty_name(*return_type))
                };
                let mut_part = if *is_readonly { "" } else { "mut " };
                format!("&{mut_part}Fun({}){return_part}", params.join(", "))
            }
            Some(TyKind::CallablePointee {
                params,
                return_type,
            }) => {
                let params = params
                    .iter()
                    .map(|param| self.ty_name(*param))
                    .collect::<Vec<_>>();
                let return_part = if self.is_unit(*return_type) {
                    String::new()
                } else {
                    format!(" {}", self.ty_name(*return_type))
                };
                format!("Fun({}){return_part}", params.join(", "))
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => self.nominal_ty_name_with_consts(*def_id, args, const_args),
            Some(TyKind::BuiltinTrait { trait_id, args }) => {
                self.builtin_trait_ty_name(*trait_id, args)
            }
            Some(TyKind::BuiltinType(builtin)) => builtin.name().to_string(),
            Some(TyKind::TraitObject {
                is_readonly,
                trait_id,
                trait_args,
                associated_type_bindings,
                ..
            }) => self.trait_object_ty_name(
                *is_readonly,
                *trait_id,
                trait_args,
                associated_type_bindings,
            ),
            Some(TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                associated_type_bindings,
                ..
            }) => self.trait_pointee_ty_name(*trait_id, trait_args, associated_type_bindings),
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                name,
                ..
            }) => {
                let self_ty = self.ty_name(*self_ty);
                let trait_name = self.trait_ty_name(*trait_id, trait_args);
                let name = self.symbol_name(*name);
                format!("[{self_ty} as {trait_name}]::{name}")
            }
            Some(TyKind::GenericParam(name)) => self.symbol_name(*name),
            Some(TyKind::SelfParam) => "Self".to_string(),
            Some(TyKind::ConstOnly) => "<const-only value>".to_string(),
            Some(TyKind::Error) => "<error type>".to_string(),
            Some(TyKind::FunctionItem { def_id, .. }) => format!("<function {}>", def_id.def_id.0),
            Some(TyKind::ClosureState { closure_id, .. }) => format!(
                "<closure #{}:{}>",
                closure_id.owner.def_id.0, closure_id.ordinal
            ),
            None => "<unknown type>".to_string(),
        }
    }

    fn range_ty_name(&self, kind: nia_ty::RangeTyKind, bound: Option<InternedTyId>) -> String {
        match (kind, bound) {
            (nia_ty::RangeTyKind::Exclusive, Some(bound)) => {
                format!("{}..{}", self.ty_name(bound), self.ty_name(bound))
            }
            (nia_ty::RangeTyKind::Inclusive, Some(bound)) => {
                format!("{}..={}", self.ty_name(bound), self.ty_name(bound))
            }
            (nia_ty::RangeTyKind::From, Some(bound)) => format!("{}..", self.ty_name(bound)),
            (nia_ty::RangeTyKind::To, Some(bound)) => format!("..{}", self.ty_name(bound)),
            (nia_ty::RangeTyKind::ToInclusive, Some(bound)) => {
                format!("..={}", self.ty_name(bound))
            }
            (nia_ty::RangeTyKind::Full, None) => "..".to_string(),
            _ => "<invalid range type>".to_string(),
        }
    }

    /// A length in prose: an expression is quoted, a name or number is not.
    pub(crate) fn quoted_array_len_name(&self, len: &ArrayLenTy) -> String {
        let name = self.array_len_name(len);
        match len {
            ArrayLenTy::Computation(_) | ArrayLenTy::ConstExpr(_)
                if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                format!("`{name}`")
            }
            _ => name,
        }
    }

    pub(crate) fn array_len_name(&self, len: &ArrayLenTy) -> String {
        match len {
            ArrayLenTy::Infer => "_".to_string(),
            ArrayLenTy::Computation(expr) => self.const_arg_name(&ConstGenericArg {
                ty: self.interner.primitive(PrimitiveTy::Usize),
                value: ConstGenericValue::Computation(expr.clone()),
            }),
            ArrayLenTy::GenericParam(name) => self.symbol_name(*name),
            ArrayLenTy::ConstValue(value) => value.to_string(),
            ArrayLenTy::ConstExpr(id) => self
                .array_len_const_expr_value(id.clone())
                .map(|value| value.to_string())
                .or_else(|| self.const_expr_site_text(id))
                .unwrap_or_else(|| "<unevaluated const value>".to_string()),
            ArrayLenTy::Builtin { builtin, ty } => {
                format!("@{}[{}]()", builtin.name(), self.ty_name(*ty))
            }
        }
    }

    pub(crate) fn array_len_const_expr_value(&self, id: GlobalConstExprId) -> Option<u64> {
        if id.module_id == self.defs.module_id {
            return self.const_eval.array_lengths.get(&id).copied();
        }
        (self.program_const_array_lengths)(id.module_id)
            .and_then(|array_lengths| array_lengths.values.get(&id).copied())
    }

    pub(crate) fn const_expr_values_for_trait_solver(
        &mut self,
        args: &[ConstGenericArg],
    ) -> HashMap<(GlobalConstExprId, InternedTyId), ConstGenericValue> {
        let mut values = HashMap::new();
        for arg in args {
            self.collect_const_expr_values_for_trait_solver(arg, &mut values);
        }
        values
    }

    pub(crate) fn collect_const_expr_values_for_trait_solver(
        &mut self,
        arg: &ConstGenericArg,
        values: &mut HashMap<(GlobalConstExprId, InternedTyId), ConstGenericValue>,
    ) {
        if let ConstGenericValue::ConstExpr(id) = &arg.value
            && let Some(value) = self.const_expr_value_for_trait_solver(id.clone(), arg.ty)
        {
            values.insert((id.clone(), arg.ty), value);
        }
    }

    pub(crate) fn const_expr_value_for_trait_solver(
        &mut self,
        id: GlobalConstExprId,
        ty: InternedTyId,
    ) -> Option<ConstGenericValue> {
        if let Some(value) = self.array_len_const_expr_value(id.clone()) {
            return Some(ConstGenericValue::Int(IntConst::unsigned(value.into())));
        }
        if id.module_id != self.defs.module_id {
            return None;
        }
        let expr = self.type_lowering.const_exprs.get(&id)?;
        let mut checker = self.clone_for_type_compare();
        // Keep open expressions symbolic while preparing trait-solver facts.
        // Evaluating (for example) `N + 1` asks the solver to prove `Add`,
        // which rebuilds these same facts and would recursively evaluate the
        // expression forever. The const classifier already knows how to
        // residualize typed computations, layout queries, and const calls;
        // closed expressions still fall through to ordinary evaluation.
        if let Ok(Some(arg)) = checker.symbolic_const_expr(expr, Some(ty)) {
            if !checker.types_match(ty, arg.ty) {
                return None;
            }
            return Some(arg.value);
        }
        checker.eval_const_generic_expr(expr, ty)
    }

    pub(crate) fn nominal_ty_name(
        &self,
        def_id: nia_ids::GlobalDefId,
        args: &[InternedTyId],
    ) -> String {
        self.nominal_ty_name_with_consts(def_id, args, &[])
    }

    /// A nominal type's name with its arguments in declaration order, type
    /// and const alike: `Holder[4]`, `Buffer[i32, N + 1]`.
    pub(crate) fn nominal_ty_name_with_consts(
        &self,
        def_id: nia_ids::GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> String {
        let base = self
            .defs_for_module(def_id.module_id)
            .and_then(|defs| {
                defs.as_ref()
                    .defs
                    .get(def_id.def_id)
                    .map(|def| self.symbol_name(def.name))
            })
            .unwrap_or_else(|| "<unknown type>".to_string());
        if args.is_empty() && const_args.is_empty() {
            return base;
        }
        let mut types = args.iter().map(|arg| self.ty_name(*arg));
        let mut consts = const_args.iter().map(|arg| self.const_arg_name(arg));
        let mut rendered = Vec::new();
        if let Some(params) = self.nominal_generic_params(def_id) {
            for param in params {
                let next = match param.kind {
                    nia_item_signatures::GenericParamSignatureKind::Type => types.next(),
                    nia_item_signatures::GenericParamSignatureKind::Const { .. } => consts.next(),
                };
                rendered.extend(next);
            }
        }
        rendered.extend(types);
        rendered.extend(consts);
        format!("{base}[{}]", rendered.join(", "))
    }

    /// The generic parameters of a struct, union or enum, in declaration order.
    fn nominal_generic_params(
        &self,
        def_id: nia_ids::GlobalDefId,
    ) -> Option<Vec<nia_item_signatures::GenericParamSignature>> {
        if def_id.module_id == self.defs.module_id {
            let local = def_id.def_id;
            return self
                .signatures
                .structs
                .get(&local)
                .map(|signature| signature.generic_params.clone())
                .or_else(|| {
                    self.signatures
                        .unions
                        .get(&local)
                        .map(|signature| signature.generic_params.clone())
                })
                .or_else(|| {
                    self.signatures
                        .enums
                        .get(&local)
                        .map(|signature| signature.generic_params.clone())
                });
        }
        let scope = &self.program_signature_scope;
        scope
            .struct_(def_id)
            .map(|program| program.signature.generic_params)
            .or_else(|| {
                scope
                    .union(def_id)
                    .map(|program| program.signature.generic_params)
            })
            .or_else(|| {
                scope
                    .enum_(def_id)
                    .map(|program| program.signature.generic_params)
            })
    }

    pub(crate) fn trait_ty_name(&self, trait_id: TraitId, args: &[InternedTyId]) -> String {
        match trait_id {
            TraitId::Source(def_id) => self.nominal_ty_name(def_id, args),
            TraitId::Builtin(trait_id) => self.builtin_trait_ty_name(trait_id, args),
        }
    }

    fn trait_object_ty_name(
        &self,
        is_readonly: bool,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        associated_type_bindings: &[nia_ty::AssociatedTypeBindingTy],
    ) -> String {
        let const_part = if is_readonly { "" } else { "mut " };
        let base = match trait_id {
            TraitId::Source(def_id) => self
                .defs_for_module(def_id.module_id)
                .and_then(|defs| {
                    defs.as_ref()
                        .defs
                        .get(def_id.def_id)
                        .map(|def| self.symbol_name(def.name))
                })
                .unwrap_or_else(|| "<unknown trait>".to_string()),
            TraitId::Builtin(trait_id) => trait_id.name().to_string(),
        };
        let mut args = trait_args
            .iter()
            .map(|arg| self.ty_name(*arg))
            .collect::<Vec<_>>();
        args.extend(associated_type_bindings.iter().map(|binding| {
            let name = if let Some(trait_id) = binding.trait_id {
                format!(
                    "[Self as {}]::{}",
                    self.trait_binding_name(trait_id, &binding.trait_args),
                    self.symbol_name(binding.name)
                )
            } else {
                self.symbol_name(binding.name)
            };
            format!("{name} = {}", self.ty_name(binding.ty))
        }));
        if args.is_empty() {
            format!("&{const_part}{base}")
        } else {
            format!("&{const_part}{base}[{}]", args.join(", "))
        }
    }

    fn trait_pointee_ty_name(
        &self,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        associated_type_bindings: &[nia_ty::AssociatedTypeBindingTy],
    ) -> String {
        let base = match trait_id {
            TraitId::Source(def_id) => self
                .defs_for_module(def_id.module_id)
                .and_then(|defs| {
                    defs.as_ref()
                        .defs
                        .get(def_id.def_id)
                        .map(|def| self.symbol_name(def.name))
                })
                .unwrap_or_else(|| "<unknown trait>".to_string()),
            TraitId::Builtin(trait_id) => trait_id.name().to_string(),
        };
        let mut args = trait_args
            .iter()
            .map(|arg| self.ty_name(*arg))
            .collect::<Vec<_>>();
        args.extend(associated_type_bindings.iter().map(|binding| {
            let name = if let Some(trait_id) = binding.trait_id {
                format!(
                    "[Self as {}]::{}",
                    self.trait_binding_name(trait_id, &binding.trait_args),
                    self.symbol_name(binding.name)
                )
            } else {
                self.symbol_name(binding.name)
            };
            format!("{name} = {}", self.ty_name(binding.ty))
        }));
        if args.is_empty() {
            base
        } else {
            format!("{base}[{}]", args.join(", "))
        }
    }

    fn trait_binding_name(&self, trait_id: TraitId, trait_args: &[InternedTyId]) -> String {
        let base = match trait_id {
            TraitId::Source(def_id) => self
                .defs_for_module(def_id.module_id)
                .and_then(|defs| {
                    defs.as_ref()
                        .defs
                        .get(def_id.def_id)
                        .map(|def| self.symbol_name(def.name))
                })
                .unwrap_or_else(|| "<unknown trait>".to_string()),
            TraitId::Builtin(trait_id) => trait_id.name().to_string(),
        };
        if trait_args.is_empty() {
            base
        } else {
            format!(
                "{}[{}]",
                base,
                trait_args
                    .iter()
                    .map(|arg| self.ty_name(*arg))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }

    pub(crate) fn builtin_trait_ty_name(
        &self,
        trait_id: nia_ty::BuiltinTrait,
        args: &[InternedTyId],
    ) -> String {
        let base = trait_id.name();
        if args.is_empty() {
            base.to_string()
        } else {
            let args = args
                .iter()
                .map(|arg| self.ty_name(*arg))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{base}[{args}]")
        }
    }

    pub(crate) fn trait_id_and_args(
        &self,
        ty: InternedTyId,
    ) -> Option<(TraitId, Vec<InternedTyId>, Vec<ConstGenericArg>)> {
        match self.interner.get(self.normalization.normalize(ty)) {
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) if self.is_trait_def_id(*def_id) => {
                Some((TraitId::Source(*def_id), args.clone(), const_args.clone()))
            }
            Some(TyKind::TraitObject {
                trait_id,
                trait_args,
                trait_const_args,
                ..
            })
            | Some(TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                ..
            }) => Some((*trait_id, trait_args.clone(), trait_const_args.clone())),
            Some(TyKind::BuiltinTrait { trait_id, args }) => {
                Some((TraitId::Builtin(*trait_id), args.clone(), Vec::new()))
            }
            _ => None,
        }
    }

    pub(crate) fn primitive(&self, primitive: PrimitiveTy) -> InternedTyId {
        self.interner.primitive(primitive)
    }

    pub(crate) fn string_literal_type(&mut self, literal: &nia_ast::StringLiteral) -> InternedTyId {
        self.string_literal_array_type(literal)
    }

    pub(crate) fn string_literal_array_type(
        &mut self,
        literal: &nia_ast::StringLiteral,
    ) -> InternedTyId {
        let len = string_literal_char_len(literal)
            .map(|len| {
                u64::try_from(len)
                    .map(ArrayLenTy::ConstValue)
                    .unwrap_or(ArrayLenTy::Infer)
            })
            .unwrap_or(ArrayLenTy::ConstValue(0));
        let elem = self.primitive(PrimitiveTy::Char);
        self.interner.intern(TyKind::Array { len, elem })
    }

    pub(crate) fn byte_string_literal_type(
        &mut self,
        literal: &nia_ast::StringLiteral,
    ) -> InternedTyId {
        self.byte_string_literal_array_type(literal)
    }

    pub(crate) fn byte_string_literal_array_type(
        &mut self,
        literal: &nia_ast::StringLiteral,
    ) -> InternedTyId {
        let len = byte_string_literal_len(literal)
            .map(|len| {
                u64::try_from(len)
                    .map(ArrayLenTy::ConstValue)
                    .unwrap_or(ArrayLenTy::Infer)
            })
            .unwrap_or(ArrayLenTy::ConstValue(0));
        let elem = self.primitive(PrimitiveTy::U8);
        self.interner.intern(TyKind::Array { len, elem })
    }

    pub(crate) fn unit(&self) -> InternedTyId {
        self.interner.intern(TyKind::Tuple(Vec::new()))
    }

    pub(crate) fn never(&self) -> InternedTyId {
        self.primitive(PrimitiveTy::Never)
    }

    pub(crate) fn is_unit(&self, ty: InternedTyId) -> bool {
        self.interner
            .get(self.normalization.normalize(ty))
            .is_some_and(TyKind::is_unit)
    }

    pub(crate) fn is_never(&self, ty: InternedTyId) -> bool {
        self.normalization.normalize(ty) == self.never()
    }

    pub(crate) fn is_invalid_temporary_type(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(self.normalization.normalize(ty)),
            Some(TyKind::Primitive(PrimitiveTy::Never))
        )
    }

    pub(crate) fn is_integer(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(ty),
            Some(TyKind::Primitive(
                PrimitiveTy::I8
                    | PrimitiveTy::I16
                    | PrimitiveTy::I32
                    | PrimitiveTy::I64
                    | PrimitiveTy::I128
                    | PrimitiveTy::Isize
                    | PrimitiveTy::U8
                    | PrimitiveTy::U16
                    | PrimitiveTy::U32
                    | PrimitiveTy::U64
                    | PrimitiveTy::U128
                    | PrimitiveTy::Usize
            )) | Some(TyKind::Vector {
                elem: PrimitiveTy::I8
                    | PrimitiveTy::I16
                    | PrimitiveTy::I32
                    | PrimitiveTy::I64
                    | PrimitiveTy::I128
                    | PrimitiveTy::Isize
                    | PrimitiveTy::U8
                    | PrimitiveTy::U16
                    | PrimitiveTy::U32
                    | PrimitiveTy::U64
                    | PrimitiveTy::U128
                    | PrimitiveTy::Usize
                    | PrimitiveTy::Bool,
                ..
            })
        )
    }

    pub(crate) fn is_char(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(ty),
            Some(TyKind::Primitive(PrimitiveTy::Char))
        )
    }

    pub(crate) fn is_u32(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(ty),
            Some(TyKind::Primitive(PrimitiveTy::U32))
        )
    }

    pub(crate) fn is_numeric(&self, ty: InternedTyId) -> bool {
        self.is_integer(ty)
            || matches!(
                self.interner.get(ty),
                Some(TyKind::Primitive(PrimitiveTy::F32 | PrimitiveTy::F64))
                    | Some(TyKind::Vector {
                        elem: PrimitiveTy::F32 | PrimitiveTy::F64,
                        ..
                    })
            )
    }

    pub(crate) fn vector_bool_mask(&mut self, ty: InternedTyId) -> Option<InternedTyId> {
        let ty = self.normalization.normalize(ty);
        let Some(TyKind::Vector { lanes, .. }) = self.interner.get(ty).cloned() else {
            return None;
        };
        Some(self.interner.intern(TyKind::Vector {
            elem: PrimitiveTy::Bool,
            lanes,
        }))
    }

    pub(crate) fn is_pointer(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(self.normalization.normalize(ty)),
            Some(
                TyKind::Pointer { .. }
                    | TyKind::VolatilePointer { .. }
                    | TyKind::FunctionPointer { .. }
            )
        )
    }

    pub(crate) fn is_pointer_integer(&self, ty: InternedTyId) -> bool {
        matches!(
            self.interner.get(self.normalization.normalize(ty)),
            Some(TyKind::Primitive(PrimitiveTy::Usize | PrimitiveTy::Isize))
        )
    }

    pub(crate) fn is_enum(&self, ty: InternedTyId) -> bool {
        self.enum_global_def_id(ty).is_some()
    }

    pub(crate) fn is_open_enum(&self, ty: InternedTyId) -> bool {
        let Some(enum_id) = self.enum_global_def_id(ty) else {
            return false;
        };
        if enum_id.module_id == self.defs.module_id {
            self.signatures
                .enums
                .get(&enum_id.def_id)
                .is_some_and(|signature| signature.is_open)
        } else {
            self.program_signature_scope
                .enum_(enum_id)
                .is_some_and(|program_enum| program_enum.signature.is_open)
        }
    }

    pub(crate) fn bool(&self) -> InternedTyId {
        self.primitive(PrimitiveTy::Bool)
    }

    pub(crate) fn i32(&self) -> InternedTyId {
        self.primitive(PrimitiveTy::I32)
    }

    pub(crate) fn f64(&self) -> InternedTyId {
        self.primitive(PrimitiveTy::F64)
    }

    pub(crate) fn error(&self) -> InternedTyId {
        self.interner.error()
    }
}

fn numeric_literal_suffix_for_expr(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Integer(text) | ExprKind::Float(text) => numeric_literal_suffix(text),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => numeric_literal_suffix_for_expr(expr),
        _ => None,
    }
}

fn wider_integer_type(primitive: PrimitiveTy) -> Option<&'static str> {
    Some(match primitive {
        PrimitiveTy::I8 => "i16",
        PrimitiveTy::I16 => "i32",
        PrimitiveTy::I32 => "i64",
        PrimitiveTy::I64 => "i128",
        PrimitiveTy::Isize => "i128",
        PrimitiveTy::U8 => "u16",
        PrimitiveTy::U16 => "u32",
        PrimitiveTy::U32 => "u64",
        PrimitiveTy::U64 => "u128",
        PrimitiveTy::Usize => "u128",
        PrimitiveTy::I128 | PrimitiveTy::U128 => return None,
        _ => return None,
    })
}

fn tuple_index_help(arity: usize) -> String {
    match arity {
        0 => "use a tuple with at least one field before applying a numeric projection".to_string(),
        1 => "use tuple field `.0`; tuple indices start at zero".to_string(),
        arity => format!(
            "use a tuple field from `.0` through `.{}`; tuple indices start at zero",
            arity - 1
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_ids::ModuleIdAllocator;
    use nia_ty::TypeStore;

    #[test]
    fn missing_or_foreign_type_handles_use_error_sentinel() {
        let local_store = TypeStore::new().expect("create type store");
        let foreign_store = TypeStore::new().expect("create type store");
        let module_id = ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let interner = BodyTypeCx::new(&local_store, module_id, crate::BodyFailure::new());
        let local = interner.intern(TyKind::Primitive(PrimitiveTy::I32));
        let foreign = foreign_store
            .append_for_module(module_id)
            .intern(TyKind::Primitive(PrimitiveTy::U8))
            .expect("intern foreign test type");

        assert!(matches!(
            type_kind_or_error(&interner, local),
            TyKind::Primitive(PrimitiveTy::I32)
        ));
        assert!(matches!(
            type_kind_or_error(&interner, foreign),
            TyKind::Error
        ));
    }
}
