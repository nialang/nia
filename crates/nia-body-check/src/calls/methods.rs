// SPDX-License-Identifier: GPL-3.0-or-later
use crate::calls::args::CallTarget;
use crate::calls::generic_args::InferableGenerics;
use crate::{BodyChecker, EditorMethodCandidate};
use nia_ast::{BracketArg, Expr, ExprKind};
use nia_defs::VisibleExtensionMethod;
use nia_diagnostic::{Diagnostic, codes};
use nia_ids::{BuiltinTraitMethod, GlobalDefId, InternedTyId, ReceiverKind, TraitId, Visibility};
use nia_item_signatures::FunctionSignature;
use nia_sema_ir::{BracketSuffixResolution, BuiltinMethod, BuiltinOperatorOp, ResolvedCall};
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap, known};
use nia_ty::{ArrayLenTy, BuiltinTrait, ConstGenericArg, PrimitiveTy, TyKind};
use resolution::ExtensionCallArgs;

pub(super) struct MethodCall<'a> {
    pub(super) span: Span,
    pub(super) callee_span: Span,
    pub(super) node_key: &'a nia_node_id::VersionedNodeKey,
    pub(super) receiver: &'a Expr,
    pub(super) receiver_ty: InternedTyId,
    pub(super) actual_receiver_ty: InternedTyId,
    pub(super) name: &'a SymbolId,
    pub(super) type_args: Option<&'a [BracketArg]>,
    pub(super) args: &'a [Expr],
    pub(super) expected: Option<InternedTyId>,
}

pub(super) struct MethodGenericContext<'a> {
    pub(super) span: Span,
    pub(super) self_ty: InternedTyId,
    pub(super) target_substitutions: &'a SymbolMap<InternedTyId>,
    pub(super) target_const_substitutions: &'a SymbolMap<ConstGenericArg>,
    pub(super) method_args: Option<&'a [BracketArg]>,
    pub(super) lowered_method_args: &'a [InternedTyId],
    pub(super) lowered_method_const_args: &'a [ConstGenericArg],
    pub(super) expected: Option<InternedTyId>,
}

pub(crate) struct MethodInferenceSignature {
    /// The method's own generic parameters, which explicit type arguments
    /// fix in order.
    pub(crate) generic_params: Vec<nia_item_signatures::GenericParamSignature>,
    pub(crate) params: Vec<InternedTyId>,
    pub(crate) return_type: InternedTyId,
    pub(crate) callable_bounds: Vec<Option<(Vec<InternedTyId>, InternedTyId)>>,
}

struct MethodReceiverResolution {
    receiver_ty: InternedTyId,
    candidates: Vec<MethodCandidate>,
    trait_candidates: Vec<TraitMethodCandidate>,
    dynamic_candidates: Vec<DynamicTraitMethodCandidate>,
    trait_candidates_searched: bool,
}

enum ContextualReceiverInference {
    Unavailable,
    Unique(InternedTyId),
    Ambiguous,
}

#[derive(Clone)]
pub(super) struct TraitMethodCandidate {
    pub(super) trait_id: GlobalDefId,
    pub(super) trait_method_id: GlobalDefId,
    pub(super) method_id: GlobalDefId,
    pub(super) self_ty: InternedTyId,
    pub(super) trait_generics: Vec<SymbolId>,
    pub(super) trait_args: Vec<InternedTyId>,
    pub(super) trait_const_args: Vec<ConstGenericArg>,
    pub(super) signature: FunctionSignature,
    pub(super) has_default: bool,
    pub(super) is_assumed: bool,
}

pub(super) struct DynamicTraitMethodCandidate {
    pub(super) object_ty: InternedTyId,
    pub(super) trait_id: TraitId,
    pub(super) method_id: GlobalDefId,
    pub(super) trait_generics: Vec<SymbolId>,
    pub(super) trait_args: Vec<InternedTyId>,
    pub(super) trait_const_args: Vec<ConstGenericArg>,
    pub(super) associated_type_bindings: Vec<nia_ty::AssociatedTypeBindingTy>,
    pub(super) signature: FunctionSignature,
    pub(super) slot: usize,
}

#[derive(Clone)]
pub(super) struct MethodCandidate {
    pub(super) target_ty: InternedTyId,
    pub(super) self_ty: InternedTyId,
    pub(super) method: VisibleExtensionMethod,
    pub(super) inaccessible_visibility: Option<Visibility>,
    pub(super) target_substitutions: SymbolMap<InternedTyId>,
    pub(super) target_const_substitutions: SymbolMap<ConstGenericArg>,
}

mod associated;
mod builtin_traits;
mod pattern_matching;
mod resolution;
mod trait_methods;
mod type_patterns;

impl<'a> BodyChecker<'a> {
    pub(crate) fn editor_associated_candidates(
        &mut self,
        ty: InternedTyId,
        names: &[SymbolId],
    ) -> Vec<EditorMethodCandidate> {
        self.record_method_provider_demand(ty, None);
        names
            .iter()
            .copied()
            .filter_map(|name| {
                let mut declarations = self
                    .method_candidates_for_target(ty, &name)
                    .into_iter()
                    .filter_map(|candidate| {
                        let id = candidate.method.def_id;
                        let signature = self.resolved_function_signature(id)?.signature;
                        if self.in_const_context() && !signature.is_const {
                            return None;
                        }
                        let return_ty = self.substitute_generics_and_consts_with_self(
                            signature.return_type,
                            &candidate.target_substitutions,
                            &candidate.target_const_substitutions,
                            candidate.self_ty,
                        );
                        (self.types_match(ty, return_ty)
                            || self.type_contains_generic_param(return_ty))
                        .then_some(id)
                    });
                let first = declarations.next()?;
                let declaration = declarations.all(|id| id == first).then_some(first);
                Some(EditorMethodCandidate { name, declaration })
            })
            .collect()
    }

    pub(crate) fn editor_method_candidates(
        &mut self,
        receiver: &Expr,
        ty: InternedTyId,
        names: &[SymbolId],
        discover_providers: bool,
    ) -> Vec<EditorMethodCandidate> {
        if discover_providers {
            self.record_method_provider_demand(ty, None);
        }
        names
            .iter()
            .copied()
            .filter_map(|name| {
                let resolution = self.method_receiver_resolution(receiver, ty, &name);
                if resolution.candidates.is_empty()
                    && resolution.trait_candidates.is_empty()
                    && resolution.dynamic_candidates.is_empty()
                {
                    self.record_method_provider_demand(resolution.receiver_ty, Some(name));
                }
                let mut declarations = Vec::new();
                for candidate in &resolution.candidates {
                    if candidate.inaccessible_visibility.is_none()
                        && self
                            .resolved_function_signature(candidate.method.def_id)
                            .is_some_and(|resolved| {
                                self.editor_receiver_accepts(receiver, ty, &resolved.signature)
                            })
                    {
                        declarations.push(candidate.method.def_id);
                    }
                }
                for candidate in &resolution.trait_candidates {
                    if self.editor_receiver_accepts(receiver, ty, &candidate.signature) {
                        declarations.push(candidate.trait_method_id);
                    }
                }
                for candidate in &resolution.dynamic_candidates {
                    if self.editor_receiver_accepts(receiver, ty, &candidate.signature) {
                        declarations.push(candidate.method_id);
                    }
                }
                if declarations.is_empty()
                    && self.editor_builtin_receiver_method(receiver, &resolution, ty, name)
                {
                    return Some(EditorMethodCandidate {
                        name,
                        declaration: None,
                    });
                }
                let first = *declarations.first()?;
                let declaration = declarations.iter().all(|&id| id == first).then_some(first);
                Some(EditorMethodCandidate { name, declaration })
            })
            .collect()
    }

    fn editor_receiver_accepts(
        &mut self,
        receiver: &Expr,
        ty: InternedTyId,
        signature: &FunctionSignature,
    ) -> bool {
        let Some(kind) = signature.params.first().and_then(|param| param.receiver) else {
            return false;
        };
        if self.in_const_context() && !signature.is_const {
            return false;
        }
        self.editor_receiver_accepts_kind(receiver, ty, kind)
    }

    fn editor_receiver_accepts_kind(
        &mut self,
        receiver: &Expr,
        ty: InternedTyId,
        kind: ReceiverKind,
    ) -> bool {
        let before = self.diagnostics.len();
        self.check_receiver_match(receiver, ty, kind);
        let accepted = self.diagnostics.len() == before;
        self.diagnostics.truncate(before);
        accepted
    }

    /// Returns a unique method candidate's value parameter and return types
    /// for the closure inference pre-pass. Resolution is shared with ordinary
    /// method calls; this helper only exposes the signature and does not
    /// check arguments or record a call.
    pub(crate) fn method_signature_for_inference(
        &mut self,
        receiver: &Expr,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Option<MethodInferenceSignature> {
        let resolution = self.method_receiver_resolution(receiver, receiver_ty, name);
        if resolution.candidates.is_empty()
            && resolution.trait_candidates.is_empty()
            && resolution.dynamic_candidates.is_empty()
        {
            let (params, return_type) =
                self.builtin_trait_method_signature_for_inference(resolution.receiver_ty, name)?;
            return Some(MethodInferenceSignature {
                generic_params: Vec::new(),
                callable_bounds: vec![None; params.len()],
                params,
                return_type,
            });
        }
        if resolution.candidates.len() + resolution.trait_candidates.len() != 1
            || !resolution.dynamic_candidates.is_empty()
        {
            return None;
        }
        if let Some(candidate) = resolution.candidates.first() {
            let signature = self
                .resolved_function_signature(candidate.method.def_id)
                .map(|resolved| resolved.signature)?;
            let params = self.method_candidate_param_types(candidate, &signature);
            let callable_bounds = params
                .iter()
                .map(|param| {
                    self.callable_bound_for_generic_parameter_with_self(
                        *param,
                        &signature.where_predicates,
                        &candidate.target_substitutions,
                        &candidate.target_const_substitutions,
                        Some(candidate.self_ty),
                    )
                    .or_else(|| {
                        self.callable_bound_for_generic_parameter_with_self(
                            *param,
                            &candidate.method.where_predicates,
                            &candidate.target_substitutions,
                            &candidate.target_const_substitutions,
                            Some(candidate.self_ty),
                        )
                    })
                })
                .collect();
            let return_type = self.substitute_generics_and_consts_with_self(
                signature.return_type,
                &candidate.target_substitutions,
                &candidate.target_const_substitutions,
                candidate.self_ty,
            );
            return Some(MethodInferenceSignature {
                generic_params: signature.generic_params.clone(),
                params,
                return_type,
                callable_bounds,
            });
        }

        let candidate = resolution.trait_candidates.first()?;
        let target_substitutions =
            self.generic_substitutions(&candidate.trait_generics, &candidate.trait_args);
        let target_const_substitutions = self.trait_const_substitutions_for_candidate(
            candidate.trait_id,
            &candidate.trait_args,
            &candidate.trait_const_args,
        );
        let params = candidate
            .signature
            .params
            .iter()
            .skip(1)
            .map(|param| {
                self.substitute_generics_and_consts_with_self(
                    param.ty,
                    &target_substitutions,
                    &target_const_substitutions,
                    candidate.self_ty,
                )
            })
            .collect();
        let callable_bounds = candidate
            .signature
            .params
            .iter()
            .skip(1)
            .map(|param| {
                let param = self.substitute_generics_and_consts_with_self(
                    param.ty,
                    &target_substitutions,
                    &target_const_substitutions,
                    candidate.self_ty,
                );
                self.callable_bound_for_generic_parameter_with_self(
                    param,
                    &candidate.signature.where_predicates,
                    &target_substitutions,
                    &target_const_substitutions,
                    Some(candidate.self_ty),
                )
            })
            .collect();
        let return_type = self.substitute_generics_and_consts_with_self(
            candidate.signature.return_type,
            &target_substitutions,
            &target_const_substitutions,
            candidate.self_ty,
        );
        Some(MethodInferenceSignature {
            generic_params: candidate.signature.generic_params.clone(),
            params,
            return_type,
            callable_bounds,
        })
    }

    fn check_contextual_receiver_expr(
        &mut self,
        receiver: &Expr,
        inference: ContextualReceiverInference,
    ) -> Option<InternedTyId> {
        self.profile_stage(
            "body_check.profile.method.receiver_expr",
            |this| match inference {
                ContextualReceiverInference::Unique(expected) => {
                    Some(this.check_expr_with_expected(receiver, Some(expected)))
                }
                ContextualReceiverInference::Unavailable => Some(this.check_expr(receiver)),
                ContextualReceiverInference::Ambiguous => None,
            },
        )
    }

    pub(super) fn check_field_method_call(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        name: &SymbolId,
        args: &[Expr],
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let span = expr.span;
        let receiver_expected = match expected {
            Some(expected) => {
                self.contextual_method_receiver_type(expr, receiver, name, None, args, expected)
            }
            None => ContextualReceiverInference::Unavailable,
        };
        let Some(receiver_ty) = self.check_contextual_receiver_expr(receiver, receiver_expected)
        else {
            let name = self.symbol_name(*name);
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                span,
                format!("ambiguous method `{name}` while inferring receiver type"),
            ));
            for arg in args {
                self.check_expr(arg);
            }
            return Some(self.error());
        };
        let resolution = self.method_receiver_resolution(receiver, receiver_ty, name);
        self.check_method_call_with_receiver_ty(
            MethodCall {
                span,
                callee_span: Self::call_callee_span(expr),
                node_key: &expr.node_key,
                receiver,
                receiver_ty: resolution.receiver_ty,
                actual_receiver_ty: receiver_ty,
                name,
                type_args: None,
                args,
                expected,
            },
            resolution.candidates,
            resolution.trait_candidates,
            resolution.dynamic_candidates,
            resolution.trait_candidates_searched,
        )
    }

    pub(super) fn check_explicit_generic_field_method_call(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        name: &SymbolId,
        type_args: &[BracketArg],
        args: &[Expr],
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let span = expr.span;
        let receiver_expected = match expected {
            Some(expected) => self.contextual_method_receiver_type(
                expr,
                receiver,
                name,
                Some(type_args),
                args,
                expected,
            ),
            None => ContextualReceiverInference::Unavailable,
        };
        let Some(receiver_ty) = self.check_contextual_receiver_expr(receiver, receiver_expected)
        else {
            let name = self.symbol_name(*name);
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                span,
                format!("ambiguous method `{name}` while inferring receiver type"),
            ));
            for arg in args {
                self.check_expr(arg);
            }
            return Some(self.error());
        };
        let resolution = self.method_receiver_resolution(receiver, receiver_ty, name);
        self.check_method_call_with_receiver_ty(
            MethodCall {
                span,
                callee_span: Self::call_callee_span(expr),
                node_key: &expr.node_key,
                receiver,
                receiver_ty: resolution.receiver_ty,
                actual_receiver_ty: receiver_ty,
                name,
                type_args: Some(type_args),
                args,
                expected,
            },
            resolution.candidates,
            resolution.trait_candidates,
            resolution.dynamic_candidates,
            resolution.trait_candidates_searched,
        )
    }

    fn method_receiver_resolution(
        &mut self,
        receiver: &Expr,
        actual_receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> MethodReceiverResolution {
        let mut receiver_ty = actual_receiver_ty;
        let (mut candidates, mut trait_candidates, mut trait_candidates_searched) =
            self.method_candidates_and_traits(receiver_ty, name);
        let mut dynamic_receiver_ty = self.dynamic_trait_object_receiver_ty(receiver_ty);
        let mut dynamic_candidates = self.dynamic_method_candidates(dynamic_receiver_ty, name);

        if candidates.is_empty()
            && trait_candidates.is_empty()
            && dynamic_candidates.is_empty()
            && let Some(slice_ty) = self.pointer_array_method_receiver_slice_ty(receiver_ty)
        {
            let (slice_candidates, slice_trait_candidates, slice_traits_searched) =
                self.method_candidates_and_traits(slice_ty, name);
            let slice_dynamic_receiver_ty = self.dynamic_trait_object_receiver_ty(slice_ty);
            let slice_dynamic_candidates =
                self.dynamic_method_candidates(slice_dynamic_receiver_ty, name);
            if !slice_candidates.is_empty()
                || !slice_trait_candidates.is_empty()
                || !slice_dynamic_candidates.is_empty()
            {
                receiver_ty = slice_ty;
                candidates = slice_candidates;
                trait_candidates = slice_trait_candidates;
                trait_candidates_searched = slice_traits_searched;
                dynamic_receiver_ty = slice_dynamic_receiver_ty;
                dynamic_candidates = slice_dynamic_candidates;
            }
        }

        if candidates.is_empty() && trait_candidates.is_empty() && dynamic_candidates.is_empty() {
            let actual_receiver_ty = self.normalization.normalize(actual_receiver_ty);
            let mutable_address =
                self.is_place_expr(receiver) && self.not_assignable_reason(receiver).is_none();
            let mut address_types = Vec::with_capacity(2);
            if mutable_address {
                address_types.push(self.interner.intern(TyKind::Pointer {
                    is_readonly: false,
                    elem: actual_receiver_ty,
                }));
            }
            address_types.push(self.interner.intern(TyKind::Pointer {
                is_readonly: true,
                elem: actual_receiver_ty,
            }));
            address_types.dedup();

            for address_ty in address_types {
                let (address_candidates, address_trait_candidates, address_traits_searched) =
                    self.method_candidates_and_traits(address_ty, name);
                let address_dynamic_ty = self.dynamic_trait_object_receiver_ty(address_ty);
                let address_dynamic_candidates =
                    self.dynamic_method_candidates(address_dynamic_ty, name);
                if !address_candidates.is_empty()
                    || !address_trait_candidates.is_empty()
                    || !address_dynamic_candidates.is_empty()
                {
                    return MethodReceiverResolution {
                        receiver_ty: address_dynamic_ty.unwrap_or(address_ty),
                        candidates: address_candidates,
                        trait_candidates: address_trait_candidates,
                        dynamic_candidates: address_dynamic_candidates,
                        trait_candidates_searched: address_traits_searched,
                    };
                }
                if let Some(slice_ty) = self.pointer_array_method_receiver_slice_ty(address_ty) {
                    let (slice_candidates, slice_trait_candidates, slice_traits_searched) =
                        self.method_candidates_and_traits(slice_ty, name);
                    let slice_dynamic_ty = self.dynamic_trait_object_receiver_ty(slice_ty);
                    let slice_dynamic_candidates =
                        self.dynamic_method_candidates(slice_dynamic_ty, name);
                    if !slice_candidates.is_empty()
                        || !slice_trait_candidates.is_empty()
                        || !slice_dynamic_candidates.is_empty()
                    {
                        return MethodReceiverResolution {
                            receiver_ty: slice_dynamic_ty.unwrap_or(slice_ty),
                            candidates: slice_candidates,
                            trait_candidates: slice_trait_candidates,
                            dynamic_candidates: slice_dynamic_candidates,
                            trait_candidates_searched: slice_traits_searched,
                        };
                    }
                }
            }
        }

        let mut call_receiver_ty = dynamic_receiver_ty.unwrap_or(receiver_ty);
        if candidates.is_empty()
            && trait_candidates.is_empty()
            && dynamic_candidates.is_empty()
            && (crate::symbols::builtin_trait_method_symbol(*name).is_some()
                || matches!(*name, known::PTR | known::PTR_MUT))
        {
            call_receiver_ty = self
                .builtin_method_receiver_coercion(receiver, name, actual_receiver_ty)
                .unwrap_or(receiver_ty);
        }
        MethodReceiverResolution {
            receiver_ty: call_receiver_ty,
            candidates,
            trait_candidates,
            dynamic_candidates,
            trait_candidates_searched,
        }
    }

    fn method_candidates_and_traits(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> (Vec<MethodCandidate>, Vec<TraitMethodCandidate>, bool) {
        let candidates = self.profile_stage("body_check.profile.method.candidates", |this| {
            this.method_candidates_for_receiver(receiver_ty, name)
        });
        if candidates.is_empty() {
            let trait_candidates = self
                .profile_stage("body_check.profile.method.trait_candidates", |this| {
                    this.trait_method_candidates_for_receiver(receiver_ty, name)
                });
            (candidates, trait_candidates, true)
        } else {
            let trait_candidates = self.profile_stage(
                "body_check.profile.method.assumed_trait_candidates",
                |this| this.assumed_trait_method_candidates_for_receiver(receiver_ty, name),
            );
            (candidates, trait_candidates, false)
        }
    }

    fn dynamic_method_candidates(
        &mut self,
        receiver_ty: Option<InternedTyId>,
        name: &SymbolId,
    ) -> Vec<DynamicTraitMethodCandidate> {
        receiver_ty
            .map(|object_ty| {
                self.profile_stage("body_check.profile.method.dynamic_candidates", |this| {
                    this.dynamic_trait_method_candidates_for_receiver(object_ty, name)
                })
            })
            .unwrap_or_default()
    }

    fn pointer_array_method_receiver_slice_ty(
        &mut self,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        self.pointer_array_slice_type(receiver_ty)
            .map(|(_, slice_ty, _)| slice_ty)
    }

    fn check_method_call_with_receiver_ty(
        &mut self,
        call: MethodCall<'_>,
        candidates: Vec<MethodCandidate>,
        trait_candidates: Vec<TraitMethodCandidate>,
        dynamic_candidates: Vec<DynamicTraitMethodCandidate>,
        trait_candidates_searched: bool,
    ) -> Option<InternedTyId> {
        let receiver_ty = self.normalize_aliases_in_type(call.receiver_ty);
        let (inaccessible_candidates, candidates): (Vec<_>, Vec<_>) = candidates
            .into_iter()
            .partition(|candidate| candidate.inaccessible_visibility.is_some());
        let viable_candidates = self.profile_stage("body_check.profile.method.viable", |this| {
            this.viable_method_candidates(&call, &candidates)
        });
        let mut provider_demand_recorded = false;
        let trait_candidates = if !trait_candidates_searched
            && trait_candidates.is_empty()
            && viable_candidates.is_empty()
        {
            self.profile_stage("body_check.profile.method.trait_candidates", |this| {
                this.trait_method_candidates_for_receiver(receiver_ty, call.name)
            })
        } else {
            trait_candidates
        };
        let (assumed_trait_candidates, visible_trait_candidates): (Vec<_>, Vec<_>) =
            trait_candidates
                .into_iter()
                .partition(|candidate| candidate.is_assumed);
        if !dynamic_candidates.is_empty() {
            return self.profile_stage("body_check.profile.method.dynamic_call", |this| {
                this.check_dynamic_trait_method_call_with_receiver_ty(call, dynamic_candidates)
            });
        }
        if !assumed_trait_candidates.is_empty() {
            return self.profile_stage("body_check.profile.method.trait_call", |this| {
                this.check_trait_method_call_with_receiver_ty(call, assumed_trait_candidates)
            });
        }
        if viable_candidates.is_empty() && !visible_trait_candidates.is_empty() {
            // A builtin or imported trait candidate does not rule out an
            // inherent provider for the same spelling. Keep provider loading
            // orthogonal to the first candidate family we inspect.
            self.record_method_provider_demand(receiver_ty, Some(*call.name));
            return self.profile_stage("body_check.profile.method.trait_call", |this| {
                this.check_trait_method_call_with_receiver_ty(call, visible_trait_candidates)
            });
        }
        if viable_candidates.is_empty()
            && let Some(return_ty) = self.check_builtin_range_method(&call, receiver_ty)
        {
            return Some(return_ty);
        }
        if viable_candidates.is_empty()
            && let Some(return_ty) = self.check_builtin_slice_pointer_method(&call, receiver_ty)
        {
            return Some(return_ty);
        }
        if viable_candidates.is_empty()
            && let Some(return_ty) = self
                .profile_stage("body_check.profile.method.builtin_trait_call", |this| {
                    this.check_builtin_trait_method_call_with_receiver_ty(&call)
                })
        {
            return Some(return_ty);
        }
        if viable_candidates.is_empty()
            && candidates.is_empty()
            && inaccessible_candidates.is_empty()
            && self.is_error_recovery_ty(receiver_ty)
        {
            if let Some(type_args) = call.type_args {
                self.check_recovery_bracket_args(type_args);
            }
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if viable_candidates.is_empty()
            && candidates.is_empty()
            && !inaccessible_candidates.is_empty()
        {
            self.report_inaccessible_extension_method(
                call.callee_span,
                call.name,
                &inaccessible_candidates,
            );
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if viable_candidates.is_empty() && candidates.len() > 1 {
            let name = self.symbol_name(*call.name);
            self.report_method_candidates(
                call.span,
                format!("no matching method overload `{name}`"),
                "none of the available method signatures accepts these arguments",
                "change the receiver or argument types to match one of the candidates, or call the method with explicit generic arguments",
                receiver_ty,
                &candidates,
            );
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if viable_candidates.is_empty()
            && candidates.is_empty()
            && !self.is_error_recovery_ty(receiver_ty)
            && !matches!(self.interner.get(receiver_ty), Some(TyKind::ConstOnly))
        {
            provider_demand_recorded =
                self.record_method_provider_demand(receiver_ty, Some(*call.name));
            // Method lookup and field-call fallback are independent. A
            // nominal receiver can still expose a callable field even when
            // no extension candidate is loaded. Fall back only if that field
            // exists; otherwise a call miss belongs to method lookup rather
            // than the field checker.
            if !self.has_named_field(receiver_ty, call.name) {
                let unsatisfied = self
                    .extension_method_matches(receiver_ty, call.name)
                    .unsatisfied;
                if !unsatisfied.is_empty() {
                    self.report_unsatisfied_extension_method(
                        call.callee_span,
                        call.name,
                        receiver_ty,
                        &unsatisfied,
                    );
                    for arg in call.args {
                        self.check_expr(arg);
                    }
                    return Some(self.error());
                }
                let name = self.symbol_name(*call.name);
                let receiver_name = self.ty_name(receiver_ty);
                let summary = format!("unknown method `{name}`");
                self.diagnostics.push(
                    Diagnostic::user_error(codes::NAME_RESOLUTION, summary.clone())
                        .primary(
                            call.callee_span,
                            format!("no method named `{name}` is available here"),
                        )
                        .note(format!("the receiver has type `{receiver_name}`"))
                        .help(format!(
                            "check the method name or use `using` to import the module that declares the extension method `{name}`"
                        ))
                        .finish(),
                );
                for arg in call.args {
                    self.check_expr(arg);
                }
                return Some(self.error());
            }
        }
        if viable_candidates.is_empty() && !provider_demand_recorded {
            self.record_method_provider_demand(receiver_ty, Some(*call.name));
        }
        let candidate = self.profile_stage("body_check.profile.method.single_candidate", |this| {
            this.single_method_candidate(call.span, call.name, &viable_candidates)
        });
        let Some(candidate) = candidate else {
            if viable_candidates.is_empty() {
                return None;
            }
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        };
        self.record_method_provider_demand(receiver_ty, Some(*call.name));
        let method_id = candidate.method.def_id;
        self.record_semantic_provider_module(method_id.module_id);
        let Some(signature) = self.profile_stage("body_check.profile.method.signature", |this| {
            this.resolved_function_signature(method_id)
                .map(|resolved| resolved.signature)
        }) else {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                "method signature not found",
            ));
            return Some(self.error());
        };
        let Some(receiver_kind) = signature.params.first().and_then(|param| param.receiver) else {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                "associated functions are not supported by receiver method call syntax",
            ));
            return Some(self.error());
        };
        let receiver_expected_ty = self.receiver_ty_for_target(candidate.target_ty, receiver_kind);
        let receiver_expected_ty = self.substitute_generics_and_consts_with_self(
            receiver_expected_ty,
            &candidate.target_substitutions,
            &candidate.target_const_substitutions,
            candidate.self_ty,
        );
        let receiver_expr_expected_ty = self.method_receiver_expr_expected_ty(
            receiver_expected_ty,
            call.actual_receiver_ty,
            receiver_kind,
        );
        let auto_addressed = self
            .coerce_auto_address(call.receiver, receiver_expected_ty, call.actual_receiver_ty)
            .is_some();
        // A `&mut self` method on a value reached through a read-only pointer
        // has the right receiver type: what fails is writing through it, which
        // `check_receiver_match` reports as such.
        let readonly_pointee = match self
            .interner
            .get(self.normalization.normalize(call.actual_receiver_ty))
        {
            Some(TyKind::Pointer {
                is_readonly: true,
                elem,
            }) => Some(*elem),
            _ => None,
        };
        let readonly_pointer_to_target = receiver_kind == ReceiverKind::Ref
            && readonly_pointee
                .is_some_and(|elem| self.types_match(elem, receiver_expr_expected_ty));
        if !readonly_pointer_to_target
            && self
                .coerce_method_receiver_to_trait_object(
                    call.receiver,
                    receiver_expected_ty,
                    call.actual_receiver_ty,
                    receiver_kind,
                )
                .is_none()
            && !auto_addressed
        {
            self.expect_expr_type(
                call.receiver,
                receiver_expr_expected_ty,
                call.actual_receiver_ty,
                "receiver argument",
            );
        }
        self.check_receiver_match(call.receiver, call.actual_receiver_ty, receiver_kind);

        let Some((method_instantiation_args, method_const_args)) =
            self.profile_stage("body_check.profile.method.lower_type_args", |this| {
                this.lowered_method_type_args(call.span, call.type_args, &signature.generic_params)
            })
        else {
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        };
        let Some((mut substitutions, mut const_substitutions)) =
            self.profile_stage("body_check.profile.method.generic_substitutions", |this| {
                this.method_generic_substitutions(
                    MethodGenericContext {
                        span: call.span,
                        self_ty: candidate.self_ty,
                        target_substitutions: &candidate.target_substitutions,
                        target_const_substitutions: &candidate.target_const_substitutions,
                        method_args: call.type_args,
                        lowered_method_args: &method_instantiation_args,
                        lowered_method_const_args: &method_const_args,
                        expected: call.expected,
                    },
                    &signature,
                )
            })
        else {
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        };
        let mut params: Vec<InternedTyId> = signature
            .params
            .iter()
            .skip(1)
            .map(|param| {
                self.substitute_generics_and_consts_with_self(
                    param.ty,
                    &substitutions,
                    &const_substitutions,
                    candidate.self_ty,
                )
            })
            .collect();
        let infer_method_args = call.type_args.is_none()
            || call.type_args.is_some_and(|args| {
                args.iter().any(|arg| {
                    matches!(
                        arg.ty.as_ref().map(|ty| &ty.kind),
                        Some(nia_ast::TypeKind::Infer)
                    )
                })
            });
        let args = if infer_method_args {
            ExtensionCallArgs::Inferred {
                args: call.args,
                params: &params,
            }
        } else {
            ExtensionCallArgs::Written
        };
        if !self.infer_extension_method_generics(
            call.span,
            &candidate,
            &signature,
            args,
            &mut substitutions,
            &mut const_substitutions,
        ) {
            self.check_call_arg_count(call.span, call.args.len(), params.len(), false);
            return Some(self.error());
        }
        if infer_method_args {
            params = signature
                .params
                .iter()
                .skip(1)
                .map(|param| {
                    self.substitute_generics_and_consts_with_self(
                        param.ty,
                        &substitutions,
                        &const_substitutions,
                        candidate.self_ty,
                    )
                })
                .collect();
        }
        self.profile_stage("body_check.profile.method.check_where", |this| {
            this.check_where_predicates_hold(
                &signature.where_predicates,
                &substitutions,
                &const_substitutions,
                call.span,
            );
            this.check_where_predicates_hold(
                &candidate.method.where_predicates,
                &substitutions,
                &const_substitutions,
                call.span,
            );
        });
        self.profile_stage("body_check.profile.method.check_args", |this| {
            let callable_params = this.method_candidate_param_types(&candidate, &signature);
            let callable_bounds = callable_params
                .iter()
                .map(|param| {
                    this.callable_bound_for_generic_parameter_with_self(
                        *param,
                        &signature.where_predicates,
                        &substitutions,
                        &const_substitutions,
                        Some(candidate.self_ty),
                    )
                    .or_else(|| {
                        this.callable_bound_for_generic_parameter_with_self(
                            *param,
                            &candidate.method.where_predicates,
                            &substitutions,
                            &const_substitutions,
                            Some(candidate.self_ty),
                        )
                    })
                    .map(|(params, return_type)| {
                        this.interner.intern(nia_ty::TyKind::CallablePointee {
                            params,
                            return_type,
                        })
                    })
                })
                .collect::<Vec<_>>();
            this.check_direct_call_args_with_callable_bounds(
                call.span,
                CallTarget::method(method_id),
                call.args,
                &params,
                &callable_bounds,
                false,
            );
        });
        let Some((instance_args, const_instance_args)) =
            self.profile_stage("body_check.profile.method.instance_args", |this| {
                this.complete_instance_args_and_const_args_for_def(
                    call.span,
                    method_id,
                    &substitutions,
                    &const_substitutions,
                )
            })
        else {
            return Some(self.error());
        };
        if !instance_args.is_empty() || !const_instance_args.is_empty() {
            let self_arg =
                (!candidate.method.where_predicates.is_empty()).then_some(candidate.self_ty);
            self.record_generic_instantiation_with_self_and_const_args(
                method_id,
                self_arg,
                &instance_args,
                &const_instance_args,
                call.span,
            );
            self.record_resolved_node_call(
                call.span,
                call.node_key,
                ResolvedCall::Method {
                    def_id: method_id,
                    args: instance_args,
                    const_args: const_instance_args,
                    receiver_kind,
                },
            );
        } else {
            self.record_resolved_node_call(
                call.span,
                call.node_key,
                ResolvedCall::Method {
                    def_id: method_id,
                    args: Vec::new(),
                    const_args: Vec::new(),
                    receiver_kind,
                },
            );
        }
        self.profile_stage("body_check.profile.method.return_type", |this| {
            let return_type = this.substitute_generics_and_consts_with_self(
                signature.return_type,
                &substitutions,
                &candidate.target_const_substitutions,
                candidate.self_ty,
            );
            let return_type = this.normalize_projection(return_type);
            Some(this.normalize_aliases_in_type(return_type))
        })
    }

    /// Reports a call of an extension method that exists for the receiver
    /// but whose where clause does not hold for it.
    fn report_unsatisfied_extension_method(
        &mut self,
        span: Span,
        method_name: &SymbolId,
        receiver_ty: InternedTyId,
        unsatisfied: &[resolution::UnsatisfiedExtensionMethod],
    ) {
        let Some(method) = unsatisfied
            .iter()
            .min_by_key(|method| method.candidate.method.def_id)
        else {
            return;
        };
        let name = self.symbol_name(*method_name);
        let receiver_name = self.ty_name(receiver_ty);
        let requirement = format!(
            "{}: {}",
            self.ty_name(method.subject),
            self.ty_name(method.bound)
        );
        let mut diagnostic = Diagnostic::user_error(
            codes::TYPE_CHECK,
            format!("method `{name}` is not available for `{receiver_name}`"),
        )
        .primary(span, format!("`{name}` requires `{requirement}`"))
        .note(format!(
            "`{name}` is declared for a receiver of this type, but `{requirement}` does not hold"
        ))
        .help(format!(
            "use a receiver for which `{requirement}` holds, or provide the missing implementation"
        ));
        let method_id = method.candidate.method.def_id;
        let declaration_span = self
            .program
            .defs
            .and_then(|defs| defs(method_id.module_id))
            .and_then(|defs| defs.defs.get(method_id.def_id).map(|def| def.span));
        let source_path = self
            .program
            .module_source_path
            .and_then(|source_path| source_path(method_id.module_id));
        if let (Some(path), Some(declaration_span)) = (source_path, declaration_span) {
            diagnostic = diagnostic.related_at(
                path.as_str(),
                declaration_span,
                "the method is declared here",
            );
        }
        self.diagnostics.push(diagnostic.finish());
    }

    pub(in crate::calls) fn report_inaccessible_extension_method(
        &mut self,
        span: Span,
        method_name: &SymbolId,
        candidates: &[MethodCandidate],
    ) {
        let Some(candidate) = candidates
            .iter()
            .min_by_key(|candidate| candidate.method.def_id)
        else {
            return;
        };
        let visibility = candidate
            .inaccessible_visibility
            .expect("candidate is inaccessible");
        let name = self.symbol_name(*method_name);
        let (summary, help) = match visibility {
            Visibility::Private => (
                format!("method `{name}` is private"),
                "make the method public or use it from an allowed scope".to_string(),
            ),
            Visibility::PublicSuper => (
                format!("method `{name}` is restricted to its parent module and descendants"),
                "make the method public or move this use into its permitted scope".to_string(),
            ),
            Visibility::PublicRoot => (
                format!("method `{name}` is restricted to its module tree"),
                "make the method public or use it from inside its module tree".to_string(),
            ),
            Visibility::Public => (
                format!("method `{name}` is not visible from this module"),
                "check the module path and declaration visibility".to_string(),
            ),
        };
        let method_id = candidate.method.def_id;
        let mut diagnostic = Diagnostic::user_error(codes::NAME_RESOLUTION, summary)
            .primary(span, "this method is not visible from this module");
        let declaration_span = self
            .program
            .defs
            .and_then(|defs| defs(method_id.module_id))
            .and_then(|defs| defs.defs.get(method_id.def_id).map(|def| def.span));
        let source_path = self
            .program
            .module_source_path
            .and_then(|source_path| source_path(method_id.module_id));
        if let (Some(path), Some(span)) = (source_path, declaration_span) {
            diagnostic = diagnostic.related_at(
                path.as_str(),
                span,
                "the restricted method is declared here",
            );
        }
        self.diagnostics.push(diagnostic.help(help).finish());
    }

    /// Reports a qualified associated lookup miss using the same diagnostic
    /// contract as ordinary associated calls. Keeping this in the shared
    /// method layer prevents function-item references from drifting into a
    /// different message or recovery path.
    pub(in crate::calls) fn report_unknown_associated_function(
        &mut self,
        span: Span,
        name: &SymbolId,
        target_ty: InternedTyId,
    ) {
        let name_text = self.symbol_name(*name);
        let target_name = self.ty_name(target_ty);
        let summary = format!("unknown associated function `{name_text}`");
        self.diagnostics.push(
            Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                .primary(span, summary)
                .note(format!(
                    "the target type is `{target_name}`, and no visible associated function named `{name_text}` was found"
                ))
                .help(format!(
                    "check the type qualification, import the module that defines `{name_text}`, or use a function available for `{target_name}`"
                ))
                .finish(),
        );
    }

    pub(in crate::calls) fn report_method_candidates(
        &mut self,
        span: Span,
        summary: String,
        note: &str,
        help: &str,
        receiver_ty: InternedTyId,
        candidates: &[MethodCandidate],
    ) {
        let receiver_name = self.ty_name(receiver_ty);
        let signatures = candidates
            .iter()
            .filter_map(|candidate| {
                let signature = self.method_candidate_signature(candidate)?;
                Some((
                    format!("{}::{signature}", self.ty_name(candidate.target_ty)),
                    candidate.method.def_id,
                ))
            })
            .collect::<Vec<_>>();
        let diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
            .primary(span, summary)
            .note(format!("the receiver has type `{receiver_name}`; {note}"))
            .help(help);
        self.diagnostics.push(
            self.with_candidate_evidence(diagnostic, signatures)
                .finish(),
        );
    }

    fn with_candidate_evidence(
        &self,
        mut diagnostic: nia_diagnostic::DiagnosticBuilder,
        candidates: Vec<(String, GlobalDefId)>,
    ) -> nia_diagnostic::DiagnosticBuilder {
        let mut entries = candidates
            .into_iter()
            .map(|(identity, id)| {
                let span = self
                    .defs_for_module(id.module_id)
                    .and_then(|defs| defs.as_ref().defs.get(id.def_id).map(|def| def.span));
                let path = if id.module_id == self.defs.module_id {
                    Some(self.source_path.clone())
                } else {
                    self.program
                        .module_source_path
                        .and_then(|path| path(id.module_id))
                };
                (identity, path.map(|path| path.as_str().to_owned()), span)
            })
            .collect::<Vec<_>>();
        // Sort before truncating so provider discovery order cannot change the report.
        entries.sort_by_key(|(identity, path, span)| {
            (
                identity.clone(),
                path.clone(),
                span.map(|span| (span.start, span.end)),
            )
        });
        entries.dedup();
        let list = entries
            .iter()
            .take(8)
            .map(|(identity, _, _)| format!("  - {identity}"))
            .collect::<Vec<_>>()
            .join("\n");
        if !list.is_empty() {
            diagnostic = diagnostic.note(format!("candidate methods:\n{list}"));
        }
        for (identity, path, span) in entries.iter().take(8) {
            if let (Some(path), Some(span)) = (path, span) {
                diagnostic = diagnostic.related_at(
                    path,
                    *span,
                    format!("candidate `{identity}` is declared here"),
                );
            }
        }
        if entries.len() > 8 {
            diagnostic = diagnostic.note(format!(
                "{} additional candidate(s) omitted",
                entries.len() - 8
            ));
        }
        diagnostic
    }

    fn report_trait_method_candidates(
        &mut self,
        span: Span,
        summary: String,
        candidates: Vec<(String, GlobalDefId)>,
    ) {
        let diagnostic = Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
            .primary(span, summary)
            .help("narrow the receiver type or trait bounds so that only one candidate applies");
        self.diagnostics.push(
            self.with_candidate_evidence(diagnostic, candidates)
                .finish(),
        );
    }

    fn check_builtin_range_method(
        &mut self,
        call: &MethodCall<'_>,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        let method = match *call.name {
            known::START => BuiltinMethod::Start,
            known::END => BuiltinMethod::End,
            _ => return None,
        };
        let mut self_ty = self.normalization.normalize(receiver_ty);
        let (kind, bound) = loop {
            match self.interner.get(self_ty).cloned()? {
                TyKind::Range { kind, bound } => break (kind, bound),
                TyKind::Pointer { elem, .. } => {
                    self_ty = self.normalization.normalize(elem);
                }
                _ => return None,
            }
        };
        let has_bound = match method {
            BuiltinMethod::Start => kind.has_start_bound(),
            BuiltinMethod::End => kind.has_end_bound(),
            BuiltinMethod::SliceLen
            | BuiltinMethod::SlicePtr
            | BuiltinMethod::SlicePtrMut
            | BuiltinMethod::Iter => false,
        };
        if !has_bound {
            let name = self.symbol_name(*call.name);
            let (boundary, article) = match method {
                BuiltinMethod::Start => ("start", "a"),
                BuiltinMethod::End => ("end", "an"),
                _ => return None,
            };
            let summary = format!(
                "range method `{name}` is unavailable because this range has no {boundary} bound"
            );
            self.diagnostics.push(
                Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                    .primary(call.span, summary)
                    .note(format!(
                        "the receiver has type `{}`",
                        self.ty_name(receiver_ty)
                    ))
                    .help(format!(
                        "use `{name}()` only on ranges with {article} {boundary} bound"
                    ))
                    .finish(),
            );
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        let bound = bound?;
        if call.type_args.is_some_and(|args| !args.is_empty()) {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                format!(
                    "range method `{}` does not accept generic arguments",
                    self.symbol_name(*call.name)
                ),
            ));
        }
        self.check_call_arg_count(call.span, call.args.len(), 0, false);
        for arg in call.args {
            self.check_expr(arg);
        }
        self.check_receiver_match(
            call.receiver,
            call.actual_receiver_ty,
            ReceiverKind::RefReadOnly,
        );
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, bound, "range method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinMethod { method, self_ty },
        );
        Some(bound)
    }

    fn check_builtin_slice_pointer_method(
        &mut self,
        call: &MethodCall<'_>,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        let (method, mutable) = match *call.name {
            known::PTR => (BuiltinMethod::SlicePtr, false),
            known::PTR_MUT => (BuiltinMethod::SlicePtrMut, true),
            _ => return None,
        };
        let self_ty = self.normalization.normalize(receiver_ty);
        let Some(TyKind::Slice { is_readonly, elem }) = self.interner.get(self_ty).cloned() else {
            return mutable
                .then(|| self.reject_unwritable_slice_pointer_receiver(call))
                .flatten();
        };
        if mutable && is_readonly {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                "slice method `ptrMut` requires a writable slice",
            ));
            for arg in call.args {
                self.check_expr(arg);
            }
            return Some(self.error());
        }
        if call.type_args.is_some_and(|args| !args.is_empty()) {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.span,
                format!(
                    "slice method `{}` does not accept generic arguments",
                    self.symbol_name(*call.name)
                ),
            ));
        }
        self.check_call_arg_count(call.span, call.args.len(), 0, false);
        for arg in call.args {
            self.check_expr(arg);
        }
        self.check_receiver_match(
            call.receiver,
            call.actual_receiver_ty,
            if mutable {
                ReceiverKind::Ref
            } else {
                ReceiverKind::RefReadOnly
            },
        );
        let output = self.interner.intern(TyKind::Pointer {
            is_readonly: !mutable,
            elem,
        });
        if let Some(expected) = call.expected {
            self.expect_type(call.span, expected, output, "slice pointer method call");
        }
        self.record_resolved_node_call(
            call.span,
            call.node_key,
            ResolvedCall::BuiltinMethod { method, self_ty },
        );
        Some(output)
    }

    /// `ptrMut` on a receiver the slice rule accepts, such as an array, that
    /// could not become a writable slice: the method exists, and the receiver
    /// is not writable. Reports why, as taking its writable address would.
    fn reject_unwritable_slice_pointer_receiver(
        &mut self,
        call: &MethodCall<'_>,
    ) -> Option<InternedTyId> {
        let actual = self.normalization.normalize(call.actual_receiver_ty);
        let receiver_kind = self.interner.get(actual)?.clone();
        let pointer_element = match &receiver_kind {
            TyKind::Pointer { elem, .. } => self
                .interner
                .get(self.normalization.normalize(*elem))
                .cloned(),
            _ => None,
        };
        // Accepted as a read-only slice, so only writability failed.
        nia_sema::slice_method_receiver_element(&receiver_kind, pointer_element.as_ref(), true)?;
        let start = self.diagnostics.len();
        self.check_reference_target_with_ty(
            call.receiver,
            "receiver of slice method `ptrMut`",
            false,
            Some(actual),
        );
        if self.diagnostics.len() == start {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                call.receiver.span,
                "slice method `ptrMut` requires a writable place",
            ));
        }
        for arg in call.args {
            self.check_expr(arg);
        }
        Some(self.error())
    }

    fn dynamic_trait_object_receiver_ty(
        &mut self,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        let receiver_ty = self.normalization.normalize(receiver_ty);
        match self.interner.get(receiver_ty).cloned() {
            Some(TyKind::TraitObject { .. }) => Some(receiver_ty),
            Some(TyKind::Pointer { elem, .. }) => {
                let elem = self.normalization.normalize(elem);
                matches!(self.interner.get(elem), Some(TyKind::TraitObject { .. })).then_some(elem)
            }
            _ => None,
        }
    }

    fn method_receiver_expr_expected_ty(
        &mut self,
        receiver_ty: InternedTyId,
        actual_ty: InternedTyId,
        receiver_kind: ReceiverKind,
    ) -> InternedTyId {
        match receiver_kind {
            ReceiverKind::Value => receiver_ty,
            ReceiverKind::RefReadOnly | ReceiverKind::Ref => {
                if self.receiver_expr_already_matches_receiver_ty(receiver_ty, actual_ty) {
                    return receiver_ty;
                }
                match self.interner.get(self.normalization.normalize(receiver_ty)) {
                    Some(TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. }) => {
                        *elem
                    }
                    _ => receiver_ty,
                }
            }
        }
    }

    fn receiver_expr_already_matches_receiver_ty(
        &mut self,
        receiver_ty: InternedTyId,
        actual_ty: InternedTyId,
    ) -> bool {
        if self.types_match(receiver_ty, actual_ty) {
            return true;
        }
        let receiver_ty = self.normalization.normalize(receiver_ty);
        let actual_ty = self.normalization.normalize(actual_ty);
        match (self.interner.get(receiver_ty), self.interner.get(actual_ty)) {
            (
                Some(TyKind::Pointer {
                    is_readonly: expected_readonly,
                    elem: expected_elem,
                }),
                Some(TyKind::Pointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }),
            ) => {
                (*expected_readonly || !*actual_readonly)
                    && self.types_match(*expected_elem, *actual_elem)
            }
            _ => false,
        }
    }

    fn builtin_method_receiver_coercion(
        &mut self,
        receiver: &Expr,
        name: &SymbolId,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        let trait_method = crate::symbols::builtin_trait_method_symbol(*name);
        let receiver_ty = self.normalization.normalize(receiver_ty);
        let slice_is_readonly = match (trait_method, *name) {
            (Some(BuiltinTraitMethod::SliceMut), _) | (_, known::PTR_MUT) => false,
            (Some(BuiltinTraitMethod::Slice), _) | (_, known::PTR) => true,
            _ => return None,
        };
        let receiver_kind = self.interner.get(receiver_ty)?.clone();
        let pointer_element = match &receiver_kind {
            TyKind::Pointer { elem, .. } => self
                .interner
                .get(self.normalization.normalize(*elem))
                .cloned(),
            _ => None,
        };
        let elem = nia_sema::slice_method_receiver_element(
            &receiver_kind,
            pointer_element.as_ref(),
            slice_is_readonly,
        )?;
        let slice_ty = self.interner.intern(TyKind::Slice {
            is_readonly: slice_is_readonly,
            elem,
        });
        // Builtin receivers are contextual arguments too. Reuse the ordinary
        // conversion pipeline so addressability, mutability and BIR adjustments
        // agree with passing the same expression to a slice parameter.
        self.adapt_expr_to_expected_type(receiver, slice_ty, receiver_ty, true, false)
    }
}
