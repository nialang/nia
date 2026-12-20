// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::HashMap;

use crate::BodyChecker;
use nia_defs::{DefId, DefKind};
use nia_ids::{GlobalDefId, InternedTyId};
use nia_item_signatures::{
    AssociatedTypeBindingSignature, FunctionSignature, ProgramTraitImplSignature,
    TraitImplSignature, WherePredicateSignature,
};
use nia_sema_ir::AssociatedConstProjection;
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap};
use nia_trait_solve::{AssociatedTypeProjectionEq, TraitGoal, TraitResolution, TraitSolverContext};
use nia_ty::{ArrayLenTy, ConstGenericArg, ConstGenericValue};
use nia_ty::{TraitId, TyKind};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TraitObligation {
    self_ty: InternedTyId,
    trait_id: TraitId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
    associated_type_bindings: Vec<TraitObligationAssociatedTypeBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TraitObligationAssociatedTypeBinding {
    name: SymbolId,
    ty: InternedTyId,
}

#[derive(Debug, Clone)]
struct MethodTraitImplContext {
    target_ty: InternedTyId,
    trait_ref: Option<(TraitId, Vec<InternedTyId>, Vec<ConstGenericArg>)>,
    where_predicates: Vec<WherePredicateSignature>,
    associated_types: Vec<nia_item_signatures::TraitImplAssociatedTypeSignature>,
}

#[cfg(test)]
fn same_array_len_with(
    left: &ArrayLenTy,
    right: &ArrayLenTy,
    same_type: &mut impl FnMut(InternedTyId, InternedTyId) -> bool,
) -> bool {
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
        ) => left_builtin == right_builtin && same_type(*left_ty, *right_ty),
        _ => left == right,
    }
}

#[cfg(test)]
fn same_array_len_with_values(
    left: &ArrayLenTy,
    right: &ArrayLenTy,
    same_type: &mut impl FnMut(InternedTyId, InternedTyId) -> bool,
    array_value: &mut impl FnMut(nia_ids::GlobalConstExprId) -> Option<u64>,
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
        ) => left_builtin == right_builtin && same_type(*left_ty, *right_ty),
        (ArrayLenTy::ConstValue(left), ArrayLenTy::ConstExpr(right))
        | (ArrayLenTy::ConstExpr(right), ArrayLenTy::ConstValue(left)) => {
            array_value(right.clone()).is_some_and(|right| *left == right)
        }
        (ArrayLenTy::ConstExpr(left), ArrayLenTy::ConstExpr(right)) => array_value(left.clone())
            .zip(array_value(right.clone()))
            .is_some_and(|(left, right)| left == right),
        _ => false,
    }
}

impl From<TraitObligation> for TraitGoal {
    fn from(obligation: TraitObligation) -> Self {
        Self {
            self_ty: obligation.self_ty,
            trait_id: obligation.trait_id,
            trait_args: obligation.trait_args,
            trait_const_args: obligation.trait_const_args,
        }
    }
}

impl<'a> BodyChecker<'a> {
    pub(crate) fn current_context_proves_trait_obligation(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
    ) -> bool {
        self.current_context_proves_trait_obligation_with_const_args(
            self_ty,
            trait_id,
            trait_args,
            Vec::new(),
        )
    }

    pub(crate) fn current_context_proves_trait_obligation_with_const_args(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
        trait_const_args: Vec<ConstGenericArg>,
    ) -> bool {
        self.profile_stage("body_check.profile.trait_obligation.proves", |this| {
            matches!(
                this.current_context_resolve_trait_obligation_with_const_args(
                    self_ty,
                    trait_id,
                    trait_args,
                    trait_const_args,
                ),
                TraitResolution::Intrinsic(_)
                    | TraitResolution::User(_)
                    | TraitResolution::Assumed(_)
            )
        })
    }

    pub(crate) fn current_context_resolve_trait_obligation(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
    ) -> TraitResolution {
        self.current_context_resolve_trait_obligation_with_const_args(
            self_ty,
            trait_id,
            trait_args,
            Vec::new(),
        )
    }

    pub(crate) fn current_context_resolve_trait_obligation_with_const_args(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
        trait_const_args: Vec<ConstGenericArg>,
    ) -> TraitResolution {
        self.current_context_explain_trait_obligation_with_const_args(
            self_ty,
            trait_id,
            trait_args,
            trait_const_args,
        )
        .into_resolution()
    }

    pub(crate) fn current_context_explain_trait_obligation_with_const_args(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
        trait_const_args: Vec<ConstGenericArg>,
    ) -> nia_trait_solve::TraitObligationResolution {
        let self_ty = self.normalize_aliases_in_type(self_ty);
        let trait_args = trait_args
            .into_iter()
            .map(|ty| self.normalize_aliases_in_type(ty))
            .collect::<Vec<_>>();
        let trait_const_args = trait_const_args
            .into_iter()
            .map(|mut arg| {
                arg.map_types(|ty| self.normalize_aliases_in_type(ty));
                arg
            })
            .collect::<Vec<_>>();
        let key = crate::TraitObligationResolutionKey {
            current_def_id: self.current_def_id,
            self_ty,
            trait_id,
            trait_args: trait_args.clone(),
            trait_const_args: trait_const_args.clone(),
        };
        if let Some(explanation) = self.trait_obligation_resolution_cache.get(&key) {
            return explanation.clone();
        }
        let obligations = self.current_trait_obligations();
        let required = TraitObligation {
            self_ty,
            trait_id,
            trait_args,
            trait_const_args,
            associated_type_bindings: Vec::new(),
        };
        let explained = self.check_trait_obligation(&obligations, &required);
        self.trait_obligation_resolution_cache
            .insert(key, explained.clone());
        explained
    }

    pub(crate) fn check_function_signature_projection_obligations(
        &mut self,
        def_id: DefId,
        signature: &FunctionSignature,
    ) {
        self.check_implied_where_bounds(&signature.where_predicates);
        let obligations = self.function_signature_trait_obligations(def_id, signature);
        for param in &signature.params {
            self.check_type_projection_obligations(param.span, param.ty, &obligations);
        }
        self.check_type_projection_obligations(signature.span, signature.return_type, &obligations);
        for predicate in &signature.where_predicates {
            self.check_type_projection_obligations(predicate.span, predicate.ty, &obligations);
            for bound in &predicate.bounds {
                self.check_type_projection_obligations(
                    predicate.span,
                    bound.trait_ty,
                    &obligations,
                );
                for binding in &bound.associated_type_bindings {
                    self.check_type_projection_obligations(binding.span, binding.ty, &obligations);
                }
            }
        }
    }

    /// Whether `supertrait` is a supertrait of `subtrait`, directly or
    /// through other supertraits.
    pub(crate) fn trait_has_supertrait(&mut self, subtrait: TraitId, supertrait: TraitId) -> bool {
        nia_item_signatures::trait_has_supertrait(subtrait, supertrait, |def_id| {
            self.resolved_trait_signature(def_id)
                .map(|signature| {
                    signature
                        .supertraits
                        .iter()
                        .filter_map(|parent| {
                            self.trait_id_and_args(parent.ty)
                                .map(|(trait_id, _, _)| trait_id)
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// Checks each bound written as a projection-key binding on another,
    /// `T: Sub[[Self as Super]::Name = U]`: the binding is part of `Sub` only
    /// when `Super` is a supertrait of `Sub`. Program signature analysis
    /// checks the bounds of type and trait items the same way.
    fn check_implied_where_bounds(&mut self, predicates: &[WherePredicateSignature]) {
        for bound in predicates.iter().flat_map(|predicate| &predicate.bounds) {
            let Some(implied_by) = bound.implied_by else {
                continue;
            };
            let (
                Some((subtrait, sub_args, sub_consts)),
                Some((supertrait, super_args, super_consts)),
            ) = (
                self.trait_id_and_args(implied_by),
                self.trait_id_and_args(bound.trait_ty),
            )
            else {
                // Type lowering already reported a path that names no trait.
                continue;
            };
            if !self.trait_has_supertrait(subtrait, supertrait) {
                let subtrait_name = self.trait_ty_name(subtrait, &sub_args, &sub_consts);
                let supertrait_name = self.trait_ty_name(supertrait, &super_args, &super_consts);
                self.diagnostics
                    .push(nia_item_signatures::implied_bound_not_supertrait(
                        bound,
                        &subtrait_name,
                        &supertrait_name,
                    ));
            }
        }
    }

    pub(crate) fn current_trait_goals(&mut self) -> Vec<TraitGoal> {
        self.current_trait_obligations()
            .into_iter()
            .map(TraitGoal::from)
            .collect()
    }

    pub(crate) fn current_associated_type_assumptions(
        &mut self,
    ) -> Vec<AssociatedTypeProjectionEq> {
        let obligations = self.current_trait_obligations();
        self.associated_type_assumptions_for_obligations(&obligations)
    }

    fn current_trait_obligations(&mut self) -> Vec<TraitObligation> {
        self.current_def_id
            .and_then(|def_id| (def_id.module_id == self.defs.module_id).then_some(def_id.def_id))
            .map(|def_id| self.def_trait_obligations(def_id))
            .unwrap_or_default()
    }

    /// The callable bounds `F: Fun(A) R` of the body being checked, which
    /// the trait solver assumes as it assumes the body's trait bounds.
    pub(crate) fn current_callable_assumptions(
        &mut self,
    ) -> Vec<nia_trait_solve::CallableAssumption> {
        let predicates = self
            .current_function_where_predicates()
            .into_iter()
            .map(|predicate| WherePredicateSignature {
                ty: self.normalize_aliases_in_type(predicate.ty),
                bounds: predicate
                    .bounds
                    .into_iter()
                    .map(|bound| nia_item_signatures::WhereBoundSignature {
                        trait_ty: self.normalize_aliases_in_type(bound.trait_ty),
                        ..bound
                    })
                    .collect(),
                span: predicate.span,
            })
            .collect::<Vec<_>>();
        nia_trait_solve::CallableAssumption::from_where_predicates(
            &predicates,
            |ty| ty,
            |ty| self.interner.get(ty).cloned(),
        )
    }

    pub(crate) fn current_function_where_predicates(&mut self) -> Vec<WherePredicateSignature> {
        let Some(def_id) = self
            .current_def_id
            .filter(|def_id| def_id.module_id == self.defs.module_id)
            .map(|def_id| def_id.def_id)
        else {
            return Vec::new();
        };
        let mut predicates = self
            .signatures
            .functions
            .get(&def_id)
            .map(|signature| signature.where_predicates.clone())
            .unwrap_or_default();
        if let Some(context) = self.trait_impl_context_for_method(self.global_def_id(def_id)) {
            predicates.extend(self.instantiate_impl_where_predicates_for_method(def_id, &context));
        }
        predicates
    }

    fn def_trait_obligations(&mut self, def_id: DefId) -> Vec<TraitObligation> {
        if let Some(obligations) = self.def_trait_obligations_cache.get(&def_id) {
            return obligations.clone();
        }
        let mut obligations = Vec::new();
        self.push_method_owner_trait_obligations(def_id, &mut obligations);
        if let Some(signature) = self.signatures.functions.get(&def_id).cloned()
            && self
                .program_signature_scope
                .includes_function(self.global_def_id(def_id))
        {
            self.push_where_predicate_obligations(&mut obligations, &signature.where_predicates);
        }
        self.def_trait_obligations_cache
            .insert(def_id, obligations.clone());
        obligations
    }

    fn function_signature_trait_obligations(
        &mut self,
        def_id: DefId,
        signature: &FunctionSignature,
    ) -> Vec<TraitObligation> {
        let mut obligations = Vec::new();
        self.push_method_owner_trait_obligations(def_id, &mut obligations);
        self.push_where_predicate_obligations(&mut obligations, &signature.where_predicates);
        obligations
    }

    fn push_method_owner_trait_obligations(
        &mut self,
        def_id: DefId,
        obligations: &mut Vec<TraitObligation>,
    ) {
        if let Some(trait_obligation) = self.method_trait_obligation(def_id) {
            self.push_trait_obligation_with_supertraits(obligations, trait_obligation);
        }
        let Some(method) = self.defs.defs.get(def_id) else {
            return;
        };
        match method.kind {
            DefKind::Method => {
                if let Some(impl_context) =
                    self.trait_impl_context_for_method(self.global_def_id(def_id))
                {
                    let predicates =
                        self.instantiate_impl_where_predicates_for_method(def_id, &impl_context);
                    self.push_where_predicate_obligations(obligations, &predicates);
                }
                if let Some(owner_ty) = self.method_owner_type(def_id) {
                    self.push_nominal_owner_where_obligations(obligations, owner_ty);
                }
            }
            DefKind::TraitMethod => {
                if let Some(parent) = method.parent
                    && let Some(trait_signature) = self.signatures.traits.get(&parent).cloned()
                {
                    self.push_where_predicate_obligations(
                        obligations,
                        &trait_signature.where_predicates,
                    );
                }
            }
            _ => {}
        }
    }

    fn instantiate_impl_where_predicates_for_method(
        &mut self,
        def_id: DefId,
        impl_context: &MethodTraitImplContext,
    ) -> Vec<WherePredicateSignature> {
        let Some(owner_ty) = self.method_owner_type(def_id) else {
            return impl_context.where_predicates.clone();
        };
        let target_ty = self.normalization.normalize(impl_context.target_ty);
        let owner_ty = self.normalization.normalize(owner_ty);
        let mut substitutions = SymbolMap::default();
        let mut const_substitutions = SymbolMap::default();
        self.match_type_pattern_with_consts(
            target_ty,
            owner_ty,
            &mut substitutions,
            &mut const_substitutions,
        );
        impl_context
            .where_predicates
            .iter()
            .map(|predicate| {
                self.substitute_where_predicate_with_consts(
                    predicate,
                    &substitutions,
                    &const_substitutions,
                )
            })
            .collect()
    }

    fn push_nominal_owner_where_obligations(
        &mut self,
        obligations: &mut Vec<TraitObligation>,
        owner_ty: InternedTyId,
    ) {
        let owner_ty = self.normalization.normalize(owner_ty);
        let Some(TyKind::Nominal {
            def_id,
            args,
            const_args,
        }) = self.interner.get(owner_ty).cloned()
        else {
            return;
        };
        if def_id.module_id != self.defs.module_id {
            return;
        }
        let Some(predicates) = self
            .signatures
            .structs
            .get(&def_id.def_id)
            .map(|signature| {
                (
                    signature.generics.clone(),
                    signature.where_predicates.clone(),
                )
            })
            .or_else(|| {
                self.signatures.unions.get(&def_id.def_id).map(|signature| {
                    (
                        signature.generics.clone(),
                        signature.where_predicates.clone(),
                    )
                })
            })
        else {
            return;
        };
        let Some((substitutions, const_substitutions)) =
            self.strict_generic_substitutions_and_consts_for_def(def_id, &args, &const_args)
        else {
            return;
        };
        let predicates = predicates
            .1
            .iter()
            .map(|predicate| {
                self.substitute_where_predicate_with_consts(
                    predicate,
                    &substitutions,
                    &const_substitutions,
                )
            })
            .collect::<Vec<_>>();
        self.push_where_predicate_obligations(obligations, &predicates);
    }

    pub(crate) fn substitute_where_predicate_with_consts(
        &mut self,
        predicate: &WherePredicateSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> WherePredicateSignature {
        self.substitute_required_types(predicate, substitutions, const_substitutions, None)
    }

    fn substitute_required_types(
        &mut self,
        predicate: &WherePredicateSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
        self_ty: Option<InternedTyId>,
    ) -> WherePredicateSignature {
        let mut substitute = |ty| match self_ty {
            Some(receiver) => self.substitute_generics_and_consts_with_self(
                ty,
                substitutions,
                const_substitutions,
                receiver,
            ),
            None => self.substitute_generics_and_consts(ty, substitutions, const_substitutions),
        };
        WherePredicateSignature {
            ty: substitute(predicate.ty),
            bounds: predicate
                .bounds
                .iter()
                .map(|bound| nia_item_signatures::WhereBoundSignature {
                    trait_ty: substitute(bound.trait_ty),
                    associated_type_bindings: bound
                        .associated_type_bindings
                        .iter()
                        .map(
                            |binding| nia_item_signatures::AssociatedTypeBindingSignature {
                                name: binding.name,
                                ty: substitute(binding.ty),
                                span: binding.span,
                            },
                        )
                        .collect(),
                    implied_by: bound.implied_by.map(&mut substitute),
                    span: bound.span,
                })
                .collect(),
            span: predicate.span,
        }
    }

    /// A callee's or type's where predicate, instantiated for a use that must
    /// satisfy it. Instantiation can make a projection concrete, as `[I as
    /// Iterator]::Item` becomes `[Range[i32] as Iterator]::Item`, and the
    /// requirement is on the type it resolves to. The body's own predicates
    /// are the solver's assumptions and stay as written: resolving them
    /// would consult the assumptions they define.
    fn instantiate_required_where_predicate(
        &mut self,
        predicate: &WherePredicateSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
        self_ty: Option<InternedTyId>,
    ) -> WherePredicateSignature {
        let mut predicate =
            self.substitute_required_types(predicate, substitutions, const_substitutions, self_ty);
        predicate.ty = self.normalize_projection(predicate.ty);
        for bound in &mut predicate.bounds {
            bound.trait_ty = self.normalize_projection(bound.trait_ty);
            for binding in &mut bound.associated_type_bindings {
                binding.ty = self.normalize_projection(binding.ty);
            }
        }
        predicate
    }

    pub(crate) fn check_where_predicates_hold(
        &mut self,
        predicates: &[WherePredicateSignature],
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
        span: Span,
    ) {
        self.check_where_predicates_for_receiver(
            predicates,
            substitutions,
            const_substitutions,
            None,
            span,
        );
    }

    pub(crate) fn check_where_predicates_for_receiver(
        &mut self,
        predicates: &[WherePredicateSignature],
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
        self_ty: Option<InternedTyId>,
        span: Span,
    ) {
        let predicates = predicates
            .iter()
            .map(|predicate| {
                self.instantiate_required_where_predicate(
                    predicate,
                    substitutions,
                    const_substitutions,
                    self_ty,
                )
            })
            .collect::<Vec<_>>();
        for predicate in predicates {
            for bound in predicate.bounds {
                if let Some(holds) = self.static_callable_bound_holds(
                    predicate.ty,
                    bound.trait_ty,
                    &SymbolMap::default(),
                    &SymbolMap::default(),
                ) {
                    if !holds
                        && !self.is_error_recovery_ty(predicate.ty)
                        && !self.is_error_recovery_ty(bound.trait_ty)
                    {
                        self.report_trait_bound_not_satisfied_named(
                            span,
                            predicate.ty,
                            self.ty_name(bound.trait_ty),
                        );
                    }
                    continue;
                }
                let Some((trait_id, trait_args, trait_const_args)) =
                    self.trait_id_and_args(bound.trait_ty)
                else {
                    continue;
                };
                let required = TraitObligation {
                    self_ty: predicate.ty,
                    trait_id,
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                    associated_type_bindings: bound
                        .associated_type_bindings
                        .iter()
                        .map(|binding| TraitObligationAssociatedTypeBinding {
                            name: binding.name,
                            ty: self.normalize_projection(binding.ty),
                        })
                        .collect(),
                };
                // Function/method where predicates are checked in the
                // caller's current generic environment.  Keep those
                // assumptions in the solver input; passing an empty list
                // would turn a valid generic bound into a false missing
                // implementation and would make this path disagree with
                // ordinary projection checking.
                let obligations = self.current_trait_obligations();
                if let nia_trait_solve::TraitObligationResolution::Failed(failure) =
                    self.check_trait_obligation(&obligations, &required)
                    && !self.is_error_recovery_ty(predicate.ty)
                    && !trait_args
                        .iter()
                        .copied()
                        .any(|arg| self.is_error_recovery_ty(arg))
                {
                    self.report_trait_obligation_failure(span, &required, failure);
                }
            }
        }
    }

    /// The substitutions under which one bound `predicate_ty: bound` holds,
    /// one per implementation that could prove it. The bounds of a predicate
    /// all hold, so each bound's candidates are alternatives only to each
    /// other; callers combine the bounds of a predicate through the
    /// substitutions they establish.
    pub(crate) fn infer_where_bound_candidates(
        &mut self,
        predicate_ty: InternedTyId,
        bound: &nia_item_signatures::WhereBoundSignature,
        substitutions: &SymbolMap<InternedTyId>,
    ) -> Vec<SymbolMap<InternedTyId>> {
        let self_ty = self.substitute_ty(predicate_ty, substitutions);
        let bound_ty = self.substitute_ty(bound.trait_ty, substitutions);
        let Some((trait_id, trait_args, trait_const_args)) = self.trait_id_and_args(bound_ty)
        else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        self.push_where_predicate_trait_impl_candidates(
            self_ty,
            (trait_id, &trait_args, &trait_const_args),
            &bound.associated_type_bindings,
            substitutions,
            &mut candidates,
        );
        // Implementations load on demand: a concrete subject that no loaded
        // implementation covers asks the loader for one, and the next round
        // sees it, as for an unproven trait obligation.
        if candidates.is_empty() && !self.type_contains_generic_param(self_ty) {
            self.record_trait_provider_demand(self_ty, trait_id, &trait_args);
        }
        candidates
    }

    fn push_where_predicate_trait_impl_candidates(
        &mut self,
        self_ty: InternedTyId,
        trait_ref: (TraitId, &[InternedTyId], &[ConstGenericArg]),
        associated_type_bindings: &[AssociatedTypeBindingSignature],
        substitutions: &SymbolMap<InternedTyId>,
        candidates: &mut Vec<SymbolMap<InternedTyId>>,
    ) {
        let (trait_id, trait_args, trait_const_args) = trait_ref;
        for impl_index in self.trait_impl_indexes_for_trait(trait_id) {
            let impl_signature = self.program_trait_impls[impl_index].clone();
            let impl_target_ty = impl_signature.target_ty;
            let mut impl_substitutions = SymbolMap::default();
            let mut impl_const_substitutions = SymbolMap::default();
            if !self.match_type_pattern_with_consts(
                impl_target_ty,
                self_ty,
                &mut impl_substitutions,
                &mut impl_const_substitutions,
            ) {
                continue;
            }

            let mut candidate = substitutions.clone();
            let mut ok = trait_args.len() == impl_signature.trait_args.len();
            for (required_arg, impl_arg) in trait_args.iter().zip(&impl_signature.trait_args) {
                let impl_arg = self.substitute_generics_and_consts(
                    *impl_arg,
                    &impl_substitutions,
                    &impl_const_substitutions,
                );
                if !self.match_where_candidate_type(*required_arg, impl_arg, &mut candidate) {
                    ok = false;
                    break;
                }
            }
            if ok && trait_const_args.len() != impl_signature.trait_const_args.len() {
                ok = false;
            }
            if ok {
                for (required_arg, impl_arg) in trait_const_args
                    .iter()
                    .zip(&impl_signature.trait_const_args)
                {
                    let mut impl_arg = impl_arg.clone();
                    impl_arg.map_types(|ty| {
                        self.substitute_generics_and_consts(
                            ty,
                            &impl_substitutions,
                            &impl_const_substitutions,
                        )
                    });
                    if let ConstGenericValue::GenericParam(name) = impl_arg.value
                        && let Some(substitution) = impl_const_substitutions.get(&name)
                    {
                        impl_arg.value = substitution.value.clone();
                    }
                    if !self.const_generic_args_match(required_arg, &impl_arg) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for binding in associated_type_bindings {
                    let mut matching_associated_types = impl_signature
                        .associated_types
                        .iter()
                        .filter(|associated_type| associated_type.name == binding.name);
                    let Some(associated_type) = matching_associated_types.next() else {
                        ok = false;
                        break;
                    };
                    if matching_associated_types.next().is_some() {
                        ok = false;
                        break;
                    }
                    let required_ty = self.substitute_ty(binding.ty, &candidate);
                    let actual_ty = self.substitute_generics_and_consts(
                        associated_type.ty,
                        &impl_substitutions,
                        &impl_const_substitutions,
                    );
                    if !self.match_type_pattern(required_ty, actual_ty, &mut candidate) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                self.push_unique_where_candidate(candidates, candidate);
            }
        }
    }

    fn match_where_candidate_type(
        &mut self,
        required: InternedTyId,
        actual: InternedTyId,
        substitutions: &mut SymbolMap<InternedTyId>,
    ) -> bool {
        let required = self.normalization.normalize(required);
        let actual = self.normalization.normalize(actual);
        match self.interner.get(required).cloned() {
            Some(TyKind::GenericParam(name)) => {
                if let Some(existing) = substitutions.get(&name).copied() {
                    self.types_match(existing, actual)
                } else {
                    substitutions.insert(name, actual);
                    true
                }
            }
            Some(TyKind::Pointer {
                is_readonly: required_readonly,
                elem: required_elem,
            }) => {
                let Some(TyKind::Pointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) = self.interner.get(actual).cloned()
                else {
                    return false;
                };
                required_readonly == actual_readonly
                    && self.match_where_candidate_type(required_elem, actual_elem, substitutions)
            }
            Some(TyKind::VolatilePointer {
                is_readonly: required_readonly,
                elem: required_elem,
            }) => {
                let Some(TyKind::VolatilePointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) = self.interner.get(actual).cloned()
                else {
                    return false;
                };
                required_readonly == actual_readonly
                    && self.match_where_candidate_type(required_elem, actual_elem, substitutions)
            }
            Some(TyKind::Slice {
                is_readonly: required_readonly,
                elem: required_elem,
            }) => {
                let Some(TyKind::Slice {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) = self.interner.get(actual).cloned()
                else {
                    return false;
                };
                required_readonly == actual_readonly
                    && self.match_where_candidate_type(required_elem, actual_elem, substitutions)
            }
            Some(TyKind::Nominal {
                def_id: required_def,
                args: required_args,
                const_args: required_const_args,
            }) => {
                let Some(TyKind::Nominal {
                    def_id: actual_def,
                    args: actual_args,
                    const_args: actual_const_args,
                }) = self.interner.get(actual).cloned()
                else {
                    return false;
                };
                required_def == actual_def
                    && self.const_generic_arg_slices_match(&required_const_args, &actual_const_args)
                    && required_args.len() == actual_args.len()
                    && required_args
                        .iter()
                        .zip(actual_args)
                        .all(|(required, actual)| {
                            self.match_where_candidate_type(*required, actual, substitutions)
                        })
            }
            _ => self.types_match(required, actual),
        }
    }

    fn push_unique_where_candidate(
        &mut self,
        candidates: &mut Vec<SymbolMap<InternedTyId>>,
        candidate: SymbolMap<InternedTyId>,
    ) {
        if candidates.iter().any(|existing| {
            existing.len() == candidate.len()
                && existing.iter().all(|(name, left)| {
                    candidate
                        .get(name)
                        .is_some_and(|right| self.types_match(*left, *right))
                })
        }) {
            return;
        }
        candidates.push(candidate);
    }

    fn substitute_ty(
        &mut self,
        ty: InternedTyId,
        substitutions: &SymbolMap<InternedTyId>,
    ) -> InternedTyId {
        match self.interner.get(ty).cloned() {
            Some(TyKind::GenericParam(name)) => substitutions.get(&name).copied().unwrap_or(ty),
            Some(TyKind::Tuple(elems)) => {
                let elems = elems
                    .into_iter()
                    .map(|elem| self.substitute_ty(elem, substitutions))
                    .collect();
                self.interner.intern(TyKind::Tuple(elems))
            }
            Some(TyKind::Pointer { is_readonly, elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner.intern(TyKind::Pointer { is_readonly, elem })
            }
            Some(TyKind::VolatilePointer { is_readonly, elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner
                    .intern(TyKind::VolatilePointer { is_readonly, elem })
            }
            Some(TyKind::Slice { is_readonly, elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner.intern(TyKind::Slice { is_readonly, elem })
            }
            Some(TyKind::SlicePointee { elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner.intern(TyKind::SlicePointee { elem })
            }
            Some(TyKind::Array { len, elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner.intern(TyKind::Array { len, elem })
            }
            Some(TyKind::Range { kind, bound }) => {
                let bound = bound.map(|bound| self.substitute_ty(bound, substitutions));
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
                    .map(|param| self.substitute_ty(param, substitutions))
                    .collect();
                let return_type = self.substitute_ty(return_type, substitutions);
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
                    .map(|param| self.substitute_ty(param, substitutions))
                    .collect();
                let return_type = self.substitute_ty(return_type, substitutions);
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
                    .map(|param| self.substitute_ty(param, substitutions))
                    .collect();
                let return_type = self.substitute_ty(return_type, substitutions);
                self.interner.intern(TyKind::CallablePointee {
                    params,
                    return_type,
                })
            }
            Some(TyKind::Optional { elem }) => {
                let elem = self.substitute_ty(elem, substitutions);
                self.interner.intern(TyKind::Optional { elem })
            }
            Some(TyKind::ErrorUnion { error, value }) => {
                let error = self.substitute_ty(error, substitutions);
                let value = self.substitute_ty(value, substitutions);
                self.interner.intern(TyKind::ErrorUnion { error, value })
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                let args = args
                    .into_iter()
                    .map(|arg| self.substitute_ty(arg, substitutions))
                    .collect();
                let const_args = const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.substitute_ty(ty, substitutions));
                        arg
                    })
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
                    .map(|arg| self.substitute_ty(arg, substitutions))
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
                    .map(|arg| self.substitute_ty(arg, substitutions))
                    .collect();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.substitute_ty(ty, substitutions));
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
                            .map(|arg| self.substitute_ty(arg, substitutions))
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .into_iter()
                            .map(|mut arg| {
                                arg.map_types(|ty| self.substitute_ty(ty, substitutions));
                                arg
                            })
                            .collect(),
                        name: binding.name,
                        ty: self.substitute_ty(binding.ty, substitutions),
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
                    .map(|arg| self.substitute_ty(arg, substitutions))
                    .collect();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.substitute_ty(ty, substitutions));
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
                            .map(|arg| self.substitute_ty(arg, substitutions))
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .into_iter()
                            .map(|mut arg| {
                                arg.map_types(|ty| self.substitute_ty(ty, substitutions));
                                arg
                            })
                            .collect(),
                        name: binding.name,
                        ty: self.substitute_ty(binding.ty, substitutions),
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
                let self_ty = self.substitute_ty(self_ty, substitutions);
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.substitute_ty(arg, substitutions))
                    .collect();
                let trait_const_args = trait_const_args
                    .into_iter()
                    .map(|mut arg| {
                        arg.map_types(|ty| self.substitute_ty(ty, substitutions));
                        arg
                    })
                    .collect();
                self.interner.intern(TyKind::Projection {
                    self_ty,
                    trait_id,
                    trait_args,
                    trait_const_args,
                    name,
                })
            }
            Some(
                TyKind::Error
                | TyKind::ConstOnly
                | TyKind::Opaque
                | TyKind::Primitive(_)
                | TyKind::Vector { .. }
                | TyKind::ClosureState { .. }
                | TyKind::SelfParam
                | TyKind::FunctionItem { .. },
            )
            | None => ty,
        }
    }

    fn push_where_predicate_obligations(
        &mut self,
        obligations: &mut Vec<TraitObligation>,
        predicates: &[WherePredicateSignature],
    ) {
        for predicate in predicates {
            for bound in &predicate.bounds {
                self.push_trait_obligation_from_bound(obligations, predicate.ty, bound);
            }
        }
    }

    fn method_trait_obligation(&mut self, def_id: DefId) -> Option<TraitObligation> {
        let method = self.defs.defs.get(def_id)?;
        match method.kind {
            DefKind::TraitMethod => {
                let trait_id = GlobalDefId {
                    module_id: self.defs.module_id,
                    def_id: method.parent?,
                };
                let trait_signature = self.resolved_trait_signature(trait_id)?;
                let (trait_args, trait_const_args) =
                    self.generic_param_args_for_trait_obligation(trait_id);
                let trait_id = trait_signature
                    .builtin
                    .map(TraitId::Builtin)
                    .unwrap_or(TraitId::Source(trait_id));
                Some(TraitObligation {
                    self_ty: self.interner.intern(TyKind::SelfParam),
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings: Vec::new(),
                })
            }
            DefKind::Method => {
                if let Some(TyKind::TraitObjectPointee {
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings,
                    ..
                }) = self
                    .method_owner_trait_object_type(def_id)
                    .and_then(|ty| self.interner.get(self.normalization.normalize(ty)).cloned())
                {
                    return Some(TraitObligation {
                        self_ty: self.interner.intern(TyKind::SelfParam),
                        trait_id,
                        trait_args,
                        trait_const_args,
                        associated_type_bindings: associated_type_bindings
                            .iter()
                            .map(|binding| TraitObligationAssociatedTypeBinding {
                                name: binding.name,
                                ty: binding.ty,
                            })
                            .collect(),
                    });
                }
                let method_id = self.global_def_id(def_id);
                let target_ty = self.method_owner_type(def_id)?;
                let impl_context = self.trait_impl_context_for_method(method_id)?;
                let (trait_id, trait_args, trait_const_args) = impl_context.trait_ref?;
                Some(TraitObligation {
                    self_ty: target_ty,
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings: impl_context
                        .associated_types
                        .iter()
                        .map(|associated_type| TraitObligationAssociatedTypeBinding {
                            name: associated_type.name,
                            ty: associated_type.ty,
                        })
                        .collect(),
                })
            }
            _ => None,
        }
    }

    fn generic_param_args_for_trait_obligation(
        &mut self,
        trait_id: GlobalDefId,
    ) -> (Vec<InternedTyId>, Vec<ConstGenericArg>) {
        let Some(defs) = self.defs_for_module(trait_id.module_id) else {
            return (Vec::new(), Vec::new());
        };
        let Some(def) = defs.as_ref().defs.get(trait_id.def_id) else {
            return (Vec::new(), Vec::new());
        };
        let params = def.generic_params.clone();
        let mut type_args = Vec::new();
        let mut const_args = Vec::new();
        for param in params {
            match param.kind {
                nia_ast::GenericParamKind::Type => {
                    type_args.push(self.interner.intern(TyKind::GenericParam(param.name)));
                }
                nia_ast::GenericParamKind::Const { ty } => {
                    let ty = self.ty_for_type(&ty);
                    const_args.push(ConstGenericArg {
                        ty,
                        value: nia_ty::ConstGenericValue::GenericParam(param.name),
                    });
                }
            }
        }
        (type_args, const_args)
    }

    fn trait_impl_context_for_method(
        &mut self,
        method_id: GlobalDefId,
    ) -> Option<MethodTraitImplContext> {
        if method_id.module_id == self.defs.module_id
            && let Some(signature) = self
                .local_trait_impl_signature_for_method(method_id)
                .cloned()
        {
            return self.local_trait_impl_context(&signature);
        }
        let impl_id = self
            .ensure_extension_method_lookup_for_id(method_id)?
            .impl_id;
        let impl_signature = self
            .program_trait_impls
            .iter()
            .find(|impl_signature| {
                impl_signature.module_id == method_id.module_id && impl_signature.impl_id == impl_id
            })?
            .clone();
        Some(self.program_trait_impl_context(&impl_signature))
    }

    fn local_trait_impl_signature_for_method(
        &self,
        method_id: GlobalDefId,
    ) -> Option<&TraitImplSignature> {
        self.signatures.trait_impls.iter().find(|signature| {
            signature
                .methods
                .iter()
                .any(|method| method.def_id == method_id.def_id)
        })
    }

    fn local_trait_impl_context(
        &mut self,
        signature: &TraitImplSignature,
    ) -> Option<MethodTraitImplContext> {
        let trait_ref = match signature.trait_ty {
            Some(trait_ty) => {
                let trait_ty = self.normalization.normalize(trait_ty);
                Some(self.trait_id_and_args(trait_ty)?)
            }
            None => None,
        };
        Some(MethodTraitImplContext {
            target_ty: signature.target_ty,
            trait_ref,
            where_predicates: signature.where_predicates.clone(),
            associated_types: signature.associated_types.clone(),
        })
    }

    fn program_trait_impl_context(
        &mut self,
        signature: &ProgramTraitImplSignature,
    ) -> MethodTraitImplContext {
        MethodTraitImplContext {
            target_ty: signature.target_ty,
            trait_ref: Some((
                signature.trait_id,
                signature.trait_args.to_vec(),
                signature
                    .trait_const_args
                    .iter()
                    .map(|arg| nia_ty::ConstGenericArg {
                        ty: arg.ty,
                        value: arg.value.clone(),
                    })
                    .collect(),
            )),
            where_predicates: signature.where_predicates.clone(),
            associated_types: signature.associated_types.clone(),
        }
    }

    fn push_trait_obligation_from_bound(
        &mut self,
        obligations: &mut Vec<TraitObligation>,
        self_ty: InternedTyId,
        bound: &nia_item_signatures::WhereBoundSignature,
    ) {
        let bound_ty = self.normalization.normalize(bound.trait_ty);
        let Some((trait_id, args, const_args)) = self.trait_id_and_args(bound_ty) else {
            return;
        };
        self.push_trait_obligation_with_supertraits(
            obligations,
            TraitObligation {
                self_ty,
                trait_id,
                trait_args: args,
                trait_const_args: const_args,
                associated_type_bindings: bound
                    .associated_type_bindings
                    .iter()
                    .map(|binding| TraitObligationAssociatedTypeBinding {
                        name: binding.name,
                        ty: binding.ty,
                    })
                    .collect(),
            },
        );
    }

    pub(crate) fn is_trait_def_id(&self, def_id: GlobalDefId) -> bool {
        self.defs_for_module(def_id.module_id)
            .and_then(|defs| defs.as_ref().defs.get(def_id.def_id).map(|def| def.kind))
            == Some(DefKind::Trait)
    }

    fn push_trait_obligation_with_supertraits(
        &mut self,
        obligations: &mut Vec<TraitObligation>,
        obligation: TraitObligation,
    ) {
        self.push_trait_obligation_with_supertraits_inner(obligations, obligation, &mut Vec::new());
    }

    fn push_trait_obligation_with_supertraits_inner(
        &mut self,
        obligations: &mut Vec<TraitObligation>,
        obligation: TraitObligation,
        visited: &mut Vec<TraitObligation>,
    ) {
        // Normalization can produce distinct interned handles for the same
        // semantic goal. Cycle guards therefore use the same equivalence
        // relation as obligation collection instead of raw `InternedTyId`
        // hashing, so aliases cannot reopen a supertrait cycle.
        if visited
            .iter()
            .any(|existing| self.trait_obligations_equivalent(existing, &obligation))
        {
            return;
        }
        visited.push(obligation.clone());
        if !obligations
            .iter()
            .any(|existing| self.trait_obligations_equivalent(existing, &obligation))
        {
            obligations.push(obligation.clone());
        }
        match obligation.trait_id {
            TraitId::Builtin(trait_id) => {
                for supertrait in trait_id.supertraits() {
                    let trait_args = if supertrait.preserves_trait_args {
                        obligation.trait_args.clone()
                    } else {
                        Vec::new()
                    };
                    self.push_trait_obligation_with_supertraits_inner(
                        obligations,
                        TraitObligation {
                            self_ty: obligation.self_ty,
                            trait_id: TraitId::Builtin(supertrait.trait_id),
                            trait_args,
                            trait_const_args: Vec::new(),
                            associated_type_bindings: Vec::new(),
                        },
                        visited,
                    );
                }
            }
            TraitId::Source(source_trait_id) => {
                let Some(trait_signature) = self.resolved_trait_signature(source_trait_id) else {
                    return;
                };
                let Some((substitutions, const_substitutions)) = self
                    .strict_generic_substitutions_and_consts_for_def(
                        source_trait_id,
                        &obligation.trait_args,
                        &obligation.trait_const_args,
                    )
                else {
                    return;
                };
                for supertrait in &trait_signature.supertraits {
                    let supertrait_ty = self.substitute_generics_and_consts(
                        supertrait.ty,
                        &substitutions,
                        &const_substitutions,
                    );
                    let supertrait_ty = self.normalization.normalize(supertrait_ty);
                    let Some((trait_id, trait_args, trait_const_args)) =
                        self.trait_id_and_args(supertrait_ty)
                    else {
                        continue;
                    };
                    let associated_type_bindings = supertrait
                        .associated_type_bindings
                        .iter()
                        .map(|binding| TraitObligationAssociatedTypeBinding {
                            name: binding.name,
                            ty: self.substitute_generics_and_consts_with_self(
                                binding.ty,
                                &substitutions,
                                &const_substitutions,
                                obligation.self_ty,
                            ),
                        })
                        .collect();
                    self.push_trait_obligation_with_supertraits_inner(
                        obligations,
                        TraitObligation {
                            self_ty: obligation.self_ty,
                            trait_id,
                            trait_args,
                            trait_const_args,
                            associated_type_bindings,
                        },
                        visited,
                    );
                }
            }
        }
    }

    pub(crate) fn visible_trait_arg_candidates(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
    ) -> Vec<(Vec<InternedTyId>, Vec<ConstGenericArg>)> {
        let mut candidates = Vec::new();
        let obligations = self
            .current_def_id
            .and_then(|def_id| (def_id.module_id == self.defs.module_id).then_some(def_id.def_id))
            .and_then(|def_id| {
                if !self
                    .program_signature_scope
                    .includes_function(self.global_def_id(def_id))
                {
                    return None;
                }
                let signature = self.signatures.functions.get(&def_id)?.clone();
                Some(self.function_signature_trait_obligations(def_id, &signature))
            })
            .unwrap_or_default();
        for obligation in obligations {
            if obligation.trait_id == trait_id
                && self.types_equivalent_without_projection_resolution(obligation.self_ty, self_ty)
            {
                self.push_unique_trait_arg_candidate(
                    &mut candidates,
                    obligation.trait_args,
                    obligation.trait_const_args,
                );
            }
        }

        for impl_index in self.trait_impl_indexes_for_trait(trait_id) {
            let impl_signature = self.program_trait_impls[impl_index].clone();
            let target_ty = impl_signature.target_ty;
            let target_ty = self.normalization.normalize(target_ty);
            let mut substitutions = SymbolMap::default();
            let mut const_substitutions = SymbolMap::default();
            if !self.match_type_pattern_with_consts(
                target_ty,
                self_ty,
                &mut substitutions,
                &mut const_substitutions,
            ) {
                continue;
            }
            let where_predicates = impl_signature.where_predicates.clone();
            if !self.where_predicates_can_hold_with_consts(
                &where_predicates,
                &substitutions,
                &const_substitutions,
            ) {
                continue;
            }
            let trait_args = impl_signature
                .trait_args
                .iter()
                .map(|arg| {
                    let arg = *arg;
                    let arg = self.substitute_generics_and_consts(
                        arg,
                        &substitutions,
                        &const_substitutions,
                    );
                    self.normalization.normalize(arg)
                })
                .collect::<Vec<_>>();
            let trait_const_args = impl_signature
                .trait_const_args
                .iter()
                .map(|arg| {
                    let mut arg = arg.clone();
                    arg.map_types(|ty| {
                        self.substitute_generics_and_consts(
                            ty,
                            &substitutions,
                            &const_substitutions,
                        )
                    });
                    match &arg.value {
                        nia_ty::ConstGenericValue::GenericParam(name) => {
                            const_substitutions.get(name).cloned().unwrap_or(arg)
                        }
                        _ => arg,
                    }
                })
                .collect::<Vec<_>>();
            self.push_unique_trait_arg_candidate(&mut candidates, trait_args, trait_const_args);
        }
        candidates
    }

    fn trait_impl_indexes_for_trait(&mut self, trait_id: TraitId) -> Vec<usize> {
        if let Some(index) = self.program_trait_impl_index {
            return index.indexes_for_trait(trait_id).to_vec();
        }
        if let Some(indexes) = self.trait_impls_by_trait.get(&trait_id) {
            return indexes.clone();
        }
        let indexes = self
            .program_trait_impls
            .iter()
            .enumerate()
            .filter_map(|(index, impl_signature)| {
                (impl_signature.trait_id == trait_id).then_some(index)
            })
            .collect::<Vec<_>>();
        self.trait_impls_by_trait.insert(trait_id, indexes.clone());
        indexes
    }

    fn push_unique_trait_arg_candidate(
        &mut self,
        candidates: &mut Vec<(Vec<InternedTyId>, Vec<ConstGenericArg>)>,
        trait_args: Vec<InternedTyId>,
        trait_const_args: Vec<ConstGenericArg>,
    ) {
        if candidates
            .iter()
            .any(|(candidate_args, candidate_const_args)| {
                self.const_generic_arg_slices_match(candidate_const_args, &trait_const_args)
                    && candidate_args.len() == trait_args.len()
                    && candidate_args.iter().zip(&trait_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, *right)
                    })
            })
        {
            return;
        }
        candidates.push((trait_args, trait_const_args));
    }

    pub(crate) fn where_predicates_can_hold_with_consts(
        &mut self,
        predicates: &[WherePredicateSignature],
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> bool {
        self.first_unholdable_where_bound(predicates, substitutions, const_substitutions)
            .is_none()
    }

    /// The first bound among `predicates`, instantiated by the
    /// substitutions, that cannot hold, as `(subject, bound)`. A bound that
    /// still mentions an uninferred parameter may yet hold: a method
    /// candidate can infer it from the call's expected return type, and the
    /// final where-predicate check stays strict.
    pub(crate) fn first_unholdable_where_bound(
        &mut self,
        predicates: &[WherePredicateSignature],
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<(InternedTyId, InternedTyId)> {
        self.profile_stage("body_check.profile.where_predicates.can_hold", |this| {
            predicates.iter().find_map(|predicate| {
                let predicate = this.instantiate_required_where_predicate(
                    predicate,
                    substitutions,
                    const_substitutions,
                    None,
                );
                let predicate_ty = this.normalize_aliases_in_type(predicate.ty);
                if matches!(
                    this.interner.get(predicate_ty),
                    Some(TyKind::GenericParam(_) | TyKind::SelfParam)
                ) {
                    // The subject itself is still abstract. Keep the candidate
                    // available until its caller supplies the missing type.
                    return None;
                }
                predicate
                    .bounds
                    .iter()
                    .find(|bound| !this.where_bound_can_hold(predicate_ty, bound))
                    .map(|bound| (predicate_ty, bound.trait_ty))
            })
        })
    }

    fn where_bound_can_hold(
        &mut self,
        predicate_ty: InternedTyId,
        bound: &nia_item_signatures::WhereBoundSignature,
    ) -> bool {
        if let Some(holds) = self.static_callable_bound_holds(
            predicate_ty,
            bound.trait_ty,
            &SymbolMap::default(),
            &SymbolMap::default(),
        ) {
            return holds;
        }
        let bound_ty = bound.trait_ty;
        if self.type_contains_generic_param(bound_ty)
            || self.type_contains_const_generic_param(bound_ty)
        {
            return true;
        }
        let Some((trait_id, trait_args, trait_const_args)) = self.trait_id_and_args(bound_ty)
        else {
            return false;
        };
        if !self.current_context_proves_trait_obligation_with_const_args(
            predicate_ty,
            trait_id,
            trait_args.clone(),
            trait_const_args.clone(),
        ) {
            return false;
        }
        self.where_bound_associated_type_bindings_hold(
            predicate_ty,
            trait_id,
            &trait_args,
            &trait_const_args,
            &bound.associated_type_bindings,
        )
    }

    fn where_bound_associated_type_bindings_hold(
        &mut self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        trait_const_args: &[ConstGenericArg],
        bindings: &[AssociatedTypeBindingSignature],
    ) -> bool {
        bindings.iter().all(|binding| {
            if self.type_contains_generic_param(binding.ty)
                || self.type_contains_const_generic_param(binding.ty)
            {
                return true;
            }
            let Some(actual_ty) = self.resolve_associated_type_projection(
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                &binding.name,
            ) else {
                return false;
            };
            let expected_ty = self.normalize_projection(binding.ty);
            let actual_ty = self.normalize_projection(actual_ty);
            self.types_equivalent_without_projection_resolution(expected_ty, actual_ty)
        })
    }

    fn check_type_projection_obligations(
        &mut self,
        span: Span,
        ty: InternedTyId,
        obligations: &[TraitObligation],
    ) {
        let ty = self.normalization.normalize(ty);
        match self.interner.get(ty).cloned() {
            Some(
                TyKind::Pointer { elem, .. }
                | TyKind::VolatilePointer { elem, .. }
                | TyKind::Slice { elem, .. }
                | TyKind::SlicePointee { elem },
            ) => {
                self.check_type_projection_obligations(span, elem, obligations);
            }
            Some(TyKind::Tuple(elems)) => {
                for elem in elems {
                    self.check_type_projection_obligations(span, elem, obligations);
                }
            }
            Some(TyKind::Array { len, elem }) => {
                self.check_array_len_projection_obligations(span, &len, obligations);
                self.check_type_projection_obligations(span, elem, obligations);
            }
            Some(TyKind::Range { bound, .. }) => {
                if let Some(bound) = bound {
                    self.check_type_projection_obligations(span, bound, obligations);
                }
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
                for param in params {
                    self.check_type_projection_obligations(span, param, obligations);
                }
                self.check_type_projection_obligations(span, return_type, obligations);
            }
            Some(TyKind::Optional { elem }) => {
                self.check_type_projection_obligations(span, elem, obligations);
            }
            Some(TyKind::ErrorUnion { error, value }) => {
                self.check_type_projection_obligations(span, error, obligations);
                self.check_type_projection_obligations(span, value, obligations);
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                for arg in &args {
                    self.check_type_projection_obligations(span, *arg, obligations);
                }
                for arg in &const_args {
                    self.check_const_generic_arg_projection_obligations(span, arg, obligations);
                }
                self.check_nominal_where_obligations(span, def_id, &args, &const_args, obligations);
            }
            Some(TyKind::BuiltinTrait { args, .. }) => {
                for arg in args {
                    self.check_type_projection_obligations(span, arg, obligations);
                }
            }
            Some(TyKind::TraitObject {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            })
            | Some(TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }) => {
                for arg in &trait_args {
                    self.check_type_projection_obligations(span, *arg, obligations);
                }
                for arg in &trait_const_args {
                    self.check_const_generic_arg_projection_obligations(span, arg, obligations);
                }
                if let TraitId::Source(def_id) = trait_id {
                    self.check_nominal_where_obligations(
                        span,
                        def_id,
                        &trait_args,
                        &trait_const_args,
                        obligations,
                    );
                }
                for binding in associated_type_bindings {
                    for arg in binding.trait_args {
                        self.check_type_projection_obligations(span, arg, obligations);
                    }
                    for arg in binding.trait_const_args {
                        self.check_const_generic_arg_projection_obligations(
                            span,
                            &arg,
                            obligations,
                        );
                    }
                    self.check_type_projection_obligations(span, binding.ty, obligations);
                }
            }
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                ..
            }) => {
                self.check_type_projection_obligations(span, self_ty, obligations);
                for arg in &trait_args {
                    self.check_type_projection_obligations(span, *arg, obligations);
                }
                for arg in &trait_const_args {
                    self.check_const_generic_arg_projection_obligations(span, arg, obligations);
                }
                let required = TraitObligation {
                    self_ty,
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings: Vec::new(),
                };
                if let nia_trait_solve::TraitObligationResolution::Failed(failure) =
                    self.check_trait_obligation(obligations, &required)
                    && !self.is_error_recovery_ty(required.self_ty)
                    && !required
                        .trait_args
                        .iter()
                        .copied()
                        .any(|arg| self.is_error_recovery_ty(arg))
                {
                    self.report_trait_obligation_failure(span, &required, failure);
                }
            }
            Some(
                TyKind::Error
                | TyKind::ConstOnly
                | TyKind::Opaque
                | TyKind::Primitive(_)
                | TyKind::BuiltinType(_)
                | TyKind::Vector { .. }
                | TyKind::GenericParam(_)
                | TyKind::ClosureState { .. }
                | TyKind::SelfParam
                | TyKind::FunctionItem { .. },
            )
            | None => {}
        }
    }

    fn check_array_len_projection_obligations(
        &mut self,
        span: Span,
        len: &ArrayLenTy,
        obligations: &[TraitObligation],
    ) {
        match len {
            ArrayLenTy::ConstExpr(id) => {
                self.check_const_expr_projection_obligations(id.clone(), obligations);
            }
            ArrayLenTy::Builtin { ty, .. } => {
                self.check_type_projection_obligations(span, *ty, obligations);
            }
            ArrayLenTy::Computation(expr) => {
                let mut types = Vec::new();
                expr.visit_referenced_types(&mut |ty| types.push(ty));
                for ty in types {
                    self.check_type_projection_obligations(span, ty, obligations);
                }
                expr.visit_associated_const_projections(&mut |projection| {
                    self.check_associated_const_projection_obligation(
                        span,
                        projection.clone(),
                        obligations,
                    );
                });
            }
            ArrayLenTy::Infer | ArrayLenTy::GenericParam(_) | ArrayLenTy::ConstValue(_) => {}
        }
    }

    fn check_const_generic_arg_projection_obligations(
        &mut self,
        span: Span,
        arg: &ConstGenericArg,
        obligations: &[TraitObligation],
    ) {
        let mut referenced_types = Vec::new();
        arg.visit_referenced_types(|ty| referenced_types.push(ty));
        for ty in referenced_types {
            self.check_type_projection_obligations(span, ty, obligations);
        }
        if let ConstGenericValue::ConstExpr(id) = &arg.value {
            self.check_const_expr_projection_obligations(id.clone(), obligations);
        }
    }

    fn check_const_expr_projection_obligations(
        &mut self,
        id: nia_ids::GlobalConstExprId,
        obligations: &[TraitObligation],
    ) {
        let Some(expr) = self.type_lowering.const_exprs.get(&id).cloned() else {
            return;
        };
        for (projection_span, projection) in
            crate::projection_uses::associated_const_projection_uses(&expr, self.semantic_uses)
        {
            self.check_associated_const_projection_obligation(
                projection_span,
                projection,
                obligations,
            );
        }
    }

    fn check_associated_const_projection_obligation(
        &mut self,
        span: Span,
        projection: AssociatedConstProjection,
        obligations: &[TraitObligation],
    ) {
        self.check_type_projection_obligations(span, projection.self_ty, obligations);
        for arg in &projection.trait_args {
            self.check_type_projection_obligations(span, *arg, obligations);
        }
        for arg in &projection.trait_const_args {
            self.check_const_generic_arg_projection_obligations(span, arg, obligations);
        }
        let required = TraitObligation {
            self_ty: projection.self_ty,
            trait_id: projection.trait_id,
            trait_args: projection.trait_args,
            trait_const_args: projection.trait_const_args,
            associated_type_bindings: Vec::new(),
        };
        if let nia_trait_solve::TraitObligationResolution::Failed(failure) =
            self.check_trait_obligation(obligations, &required)
            && !self.is_error_recovery_ty(required.self_ty)
            && !required
                .trait_args
                .iter()
                .copied()
                .any(|arg| self.is_error_recovery_ty(arg))
        {
            self.report_trait_obligation_failure(span, &required, failure);
        }
    }

    fn check_nominal_where_obligations(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
        obligations: &[TraitObligation],
    ) {
        let Some(predicates) = self
            .resolved_struct_signature(def_id)
            .map(|resolved| resolved.signature.where_predicates)
            .or_else(|| {
                self.resolved_union_signature(def_id)
                    .map(|resolved| resolved.signature.where_predicates)
            })
            .or_else(|| {
                self.resolved_trait_signature(def_id)
                    .map(|signature| signature.where_predicates)
            })
        else {
            return;
        };
        let Some((substitutions, const_substitutions)) =
            self.strict_generic_substitutions_and_consts_for_def(def_id, args, const_args)
        else {
            return;
        };
        let predicates = predicates
            .iter()
            .map(|predicate| {
                self.instantiate_required_where_predicate(
                    predicate,
                    &substitutions,
                    &const_substitutions,
                    None,
                )
            })
            .collect::<Vec<_>>();
        for predicate in predicates {
            for bound in predicate.bounds {
                let Some((trait_id, trait_args, trait_const_args)) =
                    self.trait_id_and_args(bound.trait_ty)
                else {
                    continue;
                };
                let required = TraitObligation {
                    self_ty: predicate.ty,
                    trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings: bound
                        .associated_type_bindings
                        .iter()
                        .map(|binding| TraitObligationAssociatedTypeBinding {
                            name: binding.name,
                            ty: binding.ty,
                        })
                        .collect(),
                };
                let resolution = self.check_trait_obligation(obligations, &required);
                if let nia_trait_solve::TraitObligationResolution::Failed(failure) = resolution
                    && !self.is_error_recovery_ty(required.self_ty)
                    && !required
                        .trait_args
                        .iter()
                        .copied()
                        .any(|arg| self.is_error_recovery_ty(arg))
                {
                    self.report_trait_obligation_failure(span, &required, failure);
                }
            }
        }
    }

    fn report_trait_obligation_failure(
        &mut self,
        span: Span,
        required: &TraitObligation,
        failure: nia_trait_solve::TraitObligationFailure,
    ) {
        let trait_name = self.trait_ty_name(
            required.trait_id,
            &required.trait_args,
            &required.trait_const_args,
        );
        match failure {
            nia_trait_solve::TraitObligationFailure::AssociatedTypeMissing { name } => {
                self.report_associated_type_binding_failure(span, &trait_name, name, None);
            }
            nia_trait_solve::TraitObligationFailure::AssociatedTypeMismatch {
                name,
                expected,
                actual,
            } => {
                let expected = self.normalize_projection(expected);
                let actual = self.normalize_projection(actual);
                self.report_associated_type_binding_failure(
                    span,
                    &trait_name,
                    name,
                    Some((expected, actual)),
                );
            }
            failure => {
                self.report_trait_bound_not_satisfied_with_solver_failure(
                    span,
                    required.self_ty,
                    trait_name,
                    failure,
                );
            }
        }
    }

    fn check_trait_obligation(
        &mut self,
        obligations: &[TraitObligation],
        required: &TraitObligation,
    ) -> nia_trait_solve::TraitObligationResolution {
        let resolution = self.resolve_trait_obligation_explained(obligations, required);
        // Implementations live in the owner packages; an unproven goal asks
        // the loader for them, and the next round sees them.
        if matches!(
            resolution,
            nia_trait_solve::TraitObligationResolution::Failed(
                nia_trait_solve::TraitObligationFailure::NoImplementation
                    | nia_trait_solve::TraitObligationFailure::NotVisible
                    | nia_trait_solve::TraitObligationFailure::AdditionalConstraint
            )
        ) {
            self.record_trait_provider_demand(
                required.self_ty,
                required.trait_id,
                &required.trait_args,
            );
        }
        resolution
    }

    fn resolve_trait_obligation_explained(
        &mut self,
        obligations: &[TraitObligation],
        required: &TraitObligation,
    ) -> nia_trait_solve::TraitObligationResolution {
        let assumptions = self.trait_goals_for_obligations(obligations);
        let associated_type_assumptions =
            self.associated_type_assumptions_for_obligations(obligations);
        let callable_assumptions = self.current_callable_assumptions();
        let mut const_expr_values = HashMap::new();
        for arg in &required.trait_const_args {
            self.collect_const_expr_values_for_trait_solver(arg, &mut const_expr_values);
        }
        for obligation in obligations {
            for arg in &obligation.trait_const_args {
                self.collect_const_expr_values_for_trait_solver(arg, &mut const_expr_values);
            }
        }
        let has_const_obligation = !required.trait_const_args.is_empty()
            || obligations
                .iter()
                .any(|obligation| !obligation.trait_const_args.is_empty());
        let mut const_expr_impl_args_scanned = 0_u64;
        if has_const_obligation {
            let impl_indexes = self.trait_impl_indexes_for_trait(required.trait_id);
            for impl_index in impl_indexes {
                let Some(impl_signature) = self.program_trait_impls.get(impl_index).cloned() else {
                    continue;
                };
                for arg in &impl_signature.trait_const_args {
                    const_expr_impl_args_scanned += 1;
                    self.collect_const_expr_values_for_trait_solver(arg, &mut const_expr_values);
                }
            }
        }
        let const_expr_value = |id: nia_ids::GlobalConstExprId, ty| {
            const_expr_values
                .get(&(id.clone(), ty))
                .cloned()
                .or_else(|| {
                    self.array_len_const_expr_value(id).map(|value| {
                        ConstGenericValue::Int(nia_ty::IntConst::unsigned(value.into()))
                    })
                })
        };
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
            // The supplied program facts already establish the witness scope.
            // Re-filtering every prerequisite by the callsite's method scope
            // would reject valid private provider chains inside an impl.
            impl_is_visible: None,
        };
        let mut solver = context
            .solver_with_associated_type_assumptions(&assumptions, &associated_type_assumptions)
            .with_callable_assumptions(&callable_assumptions);
        let requirements = required
            .associated_type_bindings
            .iter()
            .map(|binding| nia_trait_solve::AssociatedTypeRequirement {
                name: binding.name,
                ty: binding.ty,
            })
            .collect::<Vec<_>>();
        let resolution = match solver.explain_with_associated_types(
            TraitGoal {
                self_ty: required.self_ty,
                trait_id: required.trait_id,
                trait_args: required.trait_args.clone(),
                trait_const_args: required.trait_const_args.clone(),
            },
            &requirements,
        ) {
            Ok(resolution) => resolution,
            Err(error) => {
                self.record_internal(error);
                return nia_trait_solve::TraitObligationResolution::Unavailable;
            }
        };
        if resolution.satisfied_resolution().is_none()
            && matches!(required.trait_id, TraitId::Source(_))
        {
            self.record_trait_solver_dependencies(&solver);
        }
        if self.timing {
            let stats = solver.stats();
            nia_timing::emit_counter("body_check.trait_solver.goals", stats.goals);
            nia_timing::emit_counter(
                "body_check.trait_solver.candidate_indexes",
                stats.candidate_indexes,
            );
            nia_timing::emit_counter(
                "body_check.trait_solver.match_attempts",
                stats.match_attempts,
            );
            nia_timing::emit_counter("body_check.trait_solver.matched_impls", stats.matched_impls);
            nia_timing::emit_counter(
                "body_check.trait_solver.const_impl_args_scanned",
                const_expr_impl_args_scanned,
            );
        }
        resolution
    }

    fn trait_goals_for_obligations(&self, obligations: &[TraitObligation]) -> Vec<TraitGoal> {
        obligations.iter().cloned().map(TraitGoal::from).collect()
    }

    fn associated_type_assumptions_for_obligations(
        &self,
        obligations: &[TraitObligation],
    ) -> Vec<AssociatedTypeProjectionEq> {
        obligations
            .iter()
            .flat_map(|obligation| {
                obligation.associated_type_bindings.iter().map(|binding| {
                    AssociatedTypeProjectionEq {
                        goal: TraitGoal {
                            self_ty: obligation.self_ty,
                            trait_id: obligation.trait_id,
                            trait_args: obligation.trait_args.clone(),
                            trait_const_args: obligation.trait_const_args.clone(),
                        },
                        name: binding.name,
                        ty: binding.ty,
                    }
                })
            })
            .collect()
    }

    fn trait_obligations_equivalent(
        &mut self,
        left: &TraitObligation,
        right: &TraitObligation,
    ) -> bool {
        // Obligation deduplication is semantic, not merely a trait-id cache:
        // const arguments and associated-type bindings are part of the goal.
        // Dropping either here can make a later projection appear proven under
        // a weaker, unrelated bound.
        left.trait_id == right.trait_id
            && left.trait_args.len() == right.trait_args.len()
            && self.const_generic_arg_slices_match(&left.trait_const_args, &right.trait_const_args)
            && left.associated_type_bindings.len() == right.associated_type_bindings.len()
            && self.types_equivalent_without_projection_resolution(left.self_ty, right.self_ty)
            && left
                .trait_args
                .iter()
                .zip(&right.trait_args)
                .all(|(left, right)| {
                    self.types_equivalent_without_projection_resolution(*left, *right)
                })
            && self.trait_obligation_bindings_equivalent(
                &left.associated_type_bindings,
                &right.associated_type_bindings,
            )
    }

    fn trait_obligation_bindings_equivalent(
        &mut self,
        left: &[TraitObligationAssociatedTypeBinding],
        right: &[TraitObligationAssociatedTypeBinding],
    ) -> bool {
        let mut used = vec![false; right.len()];
        left.iter().all(|left_binding| {
            let Some(index) = right.iter().enumerate().find_map(|(index, right_binding)| {
                (!used[index]
                    && left_binding.name == right_binding.name
                    && self.types_equivalent_without_projection_resolution(
                        left_binding.ty,
                        right_binding.ty,
                    ))
                .then_some(index)
            }) else {
                return false;
            };
            used[index] = true;
            true
        })
    }

    pub(crate) fn types_equivalent_without_projection_resolution(
        &mut self,
        left: InternedTyId,
        right: InternedTyId,
    ) -> bool {
        let left = self.normalization.normalize(left);
        let right = self.normalization.normalize(right);
        if left == right {
            return true;
        }
        match (
            self.interner.get(left).cloned(),
            self.interner.get(right).cloned(),
        ) {
            (Some(TyKind::Error), Some(TyKind::Error))
            | (Some(TyKind::ConstOnly), Some(TyKind::ConstOnly))
            | (Some(TyKind::Opaque), Some(TyKind::Opaque))
            | (Some(TyKind::SelfParam), Some(TyKind::SelfParam)) => true,
            (Some(TyKind::Primitive(left)), Some(TyKind::Primitive(right))) => left == right,
            (Some(TyKind::BuiltinType(left)), Some(TyKind::BuiltinType(right))) => left == right,
            (Some(TyKind::Tuple(left)), Some(TyKind::Tuple(right))) => {
                left.len() == right.len()
                    && left.iter().zip(&right).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, *right)
                    })
            }
            (
                Some(TyKind::Pointer {
                    is_readonly: left_const,
                    elem: left_elem,
                }),
                Some(TyKind::Pointer {
                    is_readonly: right_const,
                    elem: right_elem,
                }),
            )
            | (
                Some(TyKind::VolatilePointer {
                    is_readonly: left_const,
                    elem: left_elem,
                }),
                Some(TyKind::VolatilePointer {
                    is_readonly: right_const,
                    elem: right_elem,
                }),
            )
            | (
                Some(TyKind::Slice {
                    is_readonly: left_const,
                    elem: left_elem,
                }),
                Some(TyKind::Slice {
                    is_readonly: right_const,
                    elem: right_elem,
                }),
            ) => {
                left_const == right_const
                    && self.types_equivalent_without_projection_resolution(left_elem, right_elem)
            }
            (
                Some(TyKind::Array {
                    len: left_len,
                    elem: left_elem,
                }),
                Some(TyKind::Array {
                    len: right_len,
                    elem: right_elem,
                }),
            ) => {
                self.array_lengths_equivalent(&left_len, &right_len)
                    && self.types_equivalent_without_projection_resolution(left_elem, right_elem)
            }
            (
                Some(TyKind::Range {
                    kind: left_kind,
                    bound: left_bound,
                }),
                Some(TyKind::Range {
                    kind: right_kind,
                    bound: right_bound,
                }),
            ) => {
                left_kind == right_kind
                    && match (left_bound, right_bound) {
                        (Some(left_bound), Some(right_bound)) => self
                            .types_equivalent_without_projection_resolution(
                                left_bound,
                                right_bound,
                            ),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (
                Some(TyKind::FunctionPointer {
                    params: left_params,
                    return_type: left_return,
                    is_variadic: left_variadic,
                    abi: left_abi,
                }),
                Some(TyKind::FunctionPointer {
                    params: right_params,
                    return_type: right_return,
                    is_variadic: right_variadic,
                    abi: right_abi,
                }),
            ) => {
                left_abi == right_abi
                    && left_variadic == right_variadic
                    && left_params.len() == right_params.len()
                    && left_params.iter().zip(right_params).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
                    && self
                        .types_equivalent_without_projection_resolution(left_return, right_return)
            }
            (
                Some(TyKind::Callable {
                    is_readonly: left_readonly,
                    params: left_params,
                    return_type: left_return,
                    ..
                }),
                Some(TyKind::Callable {
                    is_readonly: right_readonly,
                    params: right_params,
                    return_type: right_return,
                    ..
                }),
            ) => {
                left_readonly == right_readonly
                    && left_params.len() == right_params.len()
                    && left_params.iter().zip(right_params).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
                    && self
                        .types_equivalent_without_projection_resolution(left_return, right_return)
            }
            (
                Some(TyKind::CallablePointee {
                    params: left_params,
                    return_type: left_return,
                    ..
                }),
                Some(TyKind::CallablePointee {
                    params: right_params,
                    return_type: right_return,
                    ..
                }),
            ) => {
                left_params.len() == right_params.len()
                    && left_params.iter().zip(right_params).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
                    && self
                        .types_equivalent_without_projection_resolution(left_return, right_return)
            }
            (
                Some(TyKind::ClosureState {
                    closure_id: left_id,
                    owner_instance: left_owner,
                    captures: left_captures,
                    params: left_params,
                    return_type: left_return,
                    ..
                }),
                Some(TyKind::ClosureState {
                    closure_id: right_id,
                    owner_instance: right_owner,
                    captures: right_captures,
                    params: right_params,
                    return_type: right_return,
                    ..
                }),
            ) => {
                left_id == right_id
                    && self.closure_owner_instances_equivalent(
                        left_owner.as_ref(),
                        right_owner.as_ref(),
                    )
                    && left_captures.len() == right_captures.len()
                    && left_params.len() == right_params.len()
                    && left_captures
                        .iter()
                        .zip(&right_captures)
                        .all(|(left, right)| {
                            self.types_equivalent_without_projection_resolution(*left, *right)
                        })
                    && left_params.iter().zip(&right_params).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, *right)
                    })
                    && self
                        .types_equivalent_without_projection_resolution(left_return, right_return)
            }
            (
                Some(TyKind::TraitObject {
                    is_readonly: left_readonly,
                    trait_id: left_trait,
                    trait_args: left_args,
                    trait_const_args: left_const_args,
                    associated_type_bindings: left_bindings,
                }),
                Some(TyKind::TraitObject {
                    is_readonly: right_readonly,
                    trait_id: right_trait,
                    trait_args: right_args,
                    trait_const_args: right_const_args,
                    associated_type_bindings: right_bindings,
                }),
            ) => {
                left_readonly == right_readonly
                    && left_trait == right_trait
                    && left_args.len() == right_args.len()
                    && self.const_generic_arg_slices_match(&left_const_args, &right_const_args)
                    && left_bindings.len() == right_bindings.len()
                    && left_args.iter().zip(right_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
                    && self.associated_type_bindings_equivalent(&left_bindings, &right_bindings)
            }
            (
                Some(TyKind::TraitObjectPointee {
                    trait_id: left_trait,
                    trait_args: left_args,
                    trait_const_args: left_const_args,
                    associated_type_bindings: left_bindings,
                }),
                Some(TyKind::TraitObjectPointee {
                    trait_id: right_trait,
                    trait_args: right_args,
                    trait_const_args: right_const_args,
                    associated_type_bindings: right_bindings,
                }),
            ) => {
                left_trait == right_trait
                    && left_args.len() == right_args.len()
                    && self.const_generic_arg_slices_match(&left_const_args, &right_const_args)
                    && left_bindings.len() == right_bindings.len()
                    && left_args.iter().zip(right_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
                    && self.associated_type_bindings_equivalent(&left_bindings, &right_bindings)
            }
            (
                Some(TyKind::Nominal {
                    def_id: left_def,
                    args: left_args,
                    const_args: left_const_args,
                }),
                Some(TyKind::Nominal {
                    def_id: right_def,
                    args: right_args,
                    const_args: right_const_args,
                }),
            ) => {
                left_def == right_def
                    && self.const_generic_arg_slices_match(&left_const_args, &right_const_args)
                    && left_args.len() == right_args.len()
                    && left_args.iter().zip(right_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
            }
            (
                Some(TyKind::BuiltinTrait {
                    trait_id: left_trait,
                    args: left_args,
                }),
                Some(TyKind::BuiltinTrait {
                    trait_id: right_trait,
                    args: right_args,
                }),
            ) => {
                left_trait == right_trait
                    && left_args.len() == right_args.len()
                    && left_args.iter().zip(right_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
            }
            (
                Some(TyKind::Projection {
                    self_ty: left_self,
                    trait_id: left_trait,
                    trait_args: left_args,
                    trait_const_args: left_const_args,
                    name: left_name,
                }),
                Some(TyKind::Projection {
                    self_ty: right_self,
                    trait_id: right_trait,
                    trait_args: right_args,
                    trait_const_args: right_const_args,
                    name: right_name,
                }),
            ) => {
                left_trait == right_trait
                    && left_name == right_name
                    && left_args.len() == right_args.len()
                    && self.const_generic_arg_slices_match(&left_const_args, &right_const_args)
                    && self.types_equivalent_without_projection_resolution(left_self, right_self)
                    && left_args.iter().zip(right_args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, right)
                    })
            }
            (Some(TyKind::GenericParam(left)), Some(TyKind::GenericParam(right))) => left == right,
            _ => false,
        }
    }

    fn associated_type_bindings_equivalent(
        &mut self,
        left: &[nia_ty::AssociatedTypeBindingTy],
        right: &[nia_ty::AssociatedTypeBindingTy],
    ) -> bool {
        if left.len() != right.len() {
            return false;
        }
        let mut used = vec![false; right.len()];
        left.iter().all(|left_binding| {
            let Some(index) = right.iter().enumerate().find_map(|(index, right_binding)| {
                (!used[index]
                    && left_binding.name == right_binding.name
                    && left_binding.trait_id == right_binding.trait_id
                    && left_binding.trait_args.len() == right_binding.trait_args.len()
                    && left_binding.trait_const_args.len() == right_binding.trait_const_args.len()
                    && left_binding
                        .trait_args
                        .iter()
                        .zip(&right_binding.trait_args)
                        .all(|(left, right)| {
                            self.types_equivalent_without_projection_resolution(*left, *right)
                        })
                    && self.const_generic_arg_slices_match(
                        &left_binding.trait_const_args,
                        &right_binding.trait_const_args,
                    )
                    && self.types_equivalent_without_projection_resolution(
                        left_binding.ty,
                        right_binding.ty,
                    ))
                .then_some(index)
            }) else {
                return false;
            };
            used[index] = true;
            true
        })
    }

    fn closure_owner_instances_equivalent(
        &mut self,
        left: Option<&nia_ty::ClosureOwnerInstance>,
        right: Option<&nia_ty::ClosureOwnerInstance>,
    ) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => {
                left.arg_module_id == right.arg_module_id
                    && left.args.len() == right.args.len()
                    && match (left.self_arg, right.self_arg) {
                        (Some(left), Some(right)) => {
                            self.types_equivalent_without_projection_resolution(left, right)
                        }
                        (None, None) => true,
                        _ => false,
                    }
                    && left.args.iter().zip(&right.args).all(|(left, right)| {
                        self.types_equivalent_without_projection_resolution(*left, *right)
                    })
                    && self.const_generic_arg_slices_match(&left.const_args, &right.const_args)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{same_array_len_with, same_array_len_with_values};
    use nia_ty::{ArrayLenTy, LayoutBuiltin, PrimitiveTy, TypeStore};

    #[test]
    fn array_length_equivalence_recurses_through_builtin_operands() {
        let type_store = TypeStore::new().expect("create type store");
        let append = type_store.append_for_module(
            nia_ids::ModuleIdAllocator::new()
                .expect("create module ID allocator")
                .allocate()
                .expect("allocate module ID"),
        );
        let left_ty = append.primitive(PrimitiveTy::I32).expect("intern i32 type");
        let right_ty = append.primitive(PrimitiveTy::I64).expect("intern i64 type");
        let left = ArrayLenTy::Builtin {
            builtin: LayoutBuiltin::Size,
            ty: left_ty,
        };
        let right = ArrayLenTy::Builtin {
            builtin: LayoutBuiltin::Size,
            ty: right_ty,
        };
        let mut calls = 0;
        assert!(same_array_len_with(&left, &right, &mut |left, right| {
            calls += 1;
            left == left_ty && right == right_ty
        }));
        assert_eq!(calls, 1);

        let different_builtin = ArrayLenTy::Builtin {
            builtin: LayoutBuiltin::Align,
            ty: right_ty,
        };
        assert!(!same_array_len_with(
            &left,
            &different_builtin,
            &mut |_, _| panic!("different builtins must not inspect operands")
        ));
        assert!(same_array_len_with(
            &ArrayLenTy::ConstValue(4),
            &ArrayLenTy::ConstValue(4),
            &mut |_, _| panic!("non-builtin lengths must use exact equality")
        ));
    }

    #[test]
    fn array_length_equivalence_uses_evaluated_expression_values() {
        let modules = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
        let left = ArrayLenTy::ConstExpr(nia_ids::GlobalConstExprId {
            module_id: modules.allocate().expect("allocate module ID"),
            const_expr_id: nia_ids::ConstExprId::synthetic(1),
        });
        let right_id = nia_ids::GlobalConstExprId {
            module_id: modules.allocate().expect("allocate module ID"),
            const_expr_id: nia_ids::ConstExprId::synthetic(2),
        };
        let right = ArrayLenTy::ConstExpr(right_id.clone());
        let left_id = match &left {
            ArrayLenTy::ConstExpr(id) => id.clone(),
            _ => unreachable!(),
        };
        assert!(same_array_len_with_values(
            &left,
            &right,
            &mut |_, _| false,
            &mut |id| (id == left_id || id == right_id).then_some(4),
        ));
        assert!(same_array_len_with_values(
            &left,
            &ArrayLenTy::ConstValue(4),
            &mut |_, _| false,
            &mut |id| (id == left_id).then_some(4),
        ));
        assert!(!same_array_len_with_values(
            &left,
            &ArrayLenTy::ConstExpr(nia_ids::GlobalConstExprId {
                module_id: right_id.module_id,
                const_expr_id: nia_ids::ConstExprId::synthetic(3),
            }),
            &mut |_, _| false,
            &mut |id| (id == left_id || id == right_id).then_some(4),
        ));
    }
}
