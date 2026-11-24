// SPDX-License-Identifier: GPL-3.0-or-later
//! User-implementation candidate matching, where-clause proof, and specificity.

use super::*;

#[derive(Clone, Copy)]
enum ImplVisibilityFilter {
    Visible,
    Invisible,
}

impl TraitSolver<'_> {
    pub(crate) fn impl_header_subsumes_signatures(
        &mut self,
        general: &ProgramTraitImplSignature,
        specific: &ProgramTraitImplSignature,
    ) -> bool {
        if general.trait_id != specific.trait_id
            || general.trait_args.len() != specific.trait_args.len()
            || general.trait_const_args.len() != specific.trait_const_args.len()
        {
            return false;
        }
        // One substitution map covers the complete header, preserving repeated
        // parameters across the target and trait arguments.
        let mut substitutions = SymbolMap::default();
        let mut const_substitutions = SymbolMap::default();
        self.match_impl_pattern_with_consts(
            general.target_ty,
            specific.target_ty,
            &mut substitutions,
            &mut const_substitutions,
        ) && general
            .trait_args
            .iter()
            .zip(&specific.trait_args)
            .all(|(general, specific)| {
                self.match_impl_pattern_with_consts(
                    *general,
                    *specific,
                    &mut substitutions,
                    &mut const_substitutions,
                )
            })
            && general
                .trait_const_args
                .iter()
                .zip(&specific.trait_const_args)
                .all(|(general, specific)| {
                    self.match_const_impl_pattern(
                        general,
                        specific,
                        &mut substitutions,
                        &mut const_substitutions,
                    )
                })
    }

    pub(crate) fn matching_user_impls(&mut self, goal: &TraitGoal) -> Vec<UserImpl> {
        self.matching_impls_by_visibility(goal, ImplVisibilityFilter::Visible)
    }

    pub(crate) fn matching_user_impls_with_visibility(
        &mut self,
        goal: &TraitGoal,
        visible: bool,
    ) -> Vec<UserImpl> {
        let filter = if visible {
            ImplVisibilityFilter::Visible
        } else {
            ImplVisibilityFilter::Invisible
        };
        self.matching_impls_by_visibility(goal, filter)
    }

    /// Finds implementation headers that match the requested trait reference,
    /// without requiring their where-clauses to be proven. This is used only
    /// to explain an otherwise-unsatisfied goal: it distinguishes a truly
    /// absent implementation from a candidate blocked by additional bounds.
    pub(crate) fn matching_impl_headers_with_visibility(
        &mut self,
        goal: &TraitGoal,
        visible: bool,
    ) -> Vec<UserImpl> {
        let filter = if visible {
            ImplVisibilityFilter::Visible
        } else {
            ImplVisibilityFilter::Invisible
        };
        let indexes = self
            .trait_impl_index
            .map(|index| index.indexes_for_trait_and_target(goal.trait_id, goal.self_ty))
            .unwrap_or_else(|| (0..self.trait_impls.len()).collect());
        indexes
            .into_iter()
            .filter_map(|impl_index| {
                self.stats.candidate_indexes += 1;
                self.match_impl_header_at_with_visibility(goal, impl_index, filter)
            })
            .collect()
    }

    fn matching_impls_by_visibility(
        &mut self,
        goal: &TraitGoal,
        filter: ImplVisibilityFilter,
    ) -> Vec<UserImpl> {
        let mut matches = Vec::new();
        if let Some(index) = self.trait_impl_index {
            for impl_index in index
                .indexes_for_trait_and_target(goal.trait_id, goal.self_ty)
                .into_iter()
            {
                self.stats.candidate_indexes += 1;
                if let Some(user_impl) =
                    self.match_user_impl_at_with_visibility(goal, impl_index, filter)
                {
                    matches.push(user_impl);
                }
            }
        } else {
            for impl_index in 0..self.trait_impls.len() {
                self.stats.candidate_indexes += 1;
                if let Some(user_impl) =
                    self.match_user_impl_at_with_visibility(goal, impl_index, filter)
                {
                    matches.push(user_impl);
                }
            }
        }
        self.filter_more_specific_user_impls(matches)
    }

    #[cfg(test)]
    pub(crate) fn match_user_impl_at(
        &mut self,
        goal: &TraitGoal,
        impl_index: usize,
    ) -> Option<UserImpl> {
        self.match_user_impl_at_with_visibility(goal, impl_index, ImplVisibilityFilter::Visible)
    }

    fn match_user_impl_at_with_visibility(
        &mut self,
        goal: &TraitGoal,
        impl_index: usize,
        visibility_filter: ImplVisibilityFilter,
    ) -> Option<UserImpl> {
        let candidate =
            self.match_impl_header_at_with_visibility(goal, impl_index, visibility_filter)?;
        let impl_signature = self.trait_impls.get(impl_index)?;
        if !self.impl_where_predicates_hold(
            impl_signature,
            &candidate.substitutions,
            &candidate.const_substitutions,
        ) {
            return None;
        }
        self.stats.matched_impls += 1;
        Some(candidate)
    }

    fn match_impl_header_at_with_visibility(
        &mut self,
        goal: &TraitGoal,
        impl_index: usize,
        visibility_filter: ImplVisibilityFilter,
    ) -> Option<UserImpl> {
        self.stats.match_attempts += 1;
        let impl_signature = self.trait_impls.get(impl_index)?;
        if impl_signature.builtin.is_some() {
            return None;
        }
        let is_visible = (self.impl_is_visible)(impl_signature.module_id, impl_signature.impl_id);
        if is_visible != matches!(visibility_filter, ImplVisibilityFilter::Visible) {
            return None;
        }
        if impl_signature.trait_id != goal.trait_id {
            return None;
        }
        let target_ty = impl_signature.target_ty;
        let trait_args = &impl_signature.trait_args;
        let trait_const_args = &impl_signature.trait_const_args;
        if trait_args.len() != goal.trait_args.len()
            || trait_const_args.len() != goal.trait_const_args.len()
        {
            return None;
        }
        let mut substitutions = SymbolMap::default();
        let mut const_substitutions = SymbolMap::default();
        let target_matches = self.match_impl_pattern_with_consts(
            target_ty,
            goal.self_ty,
            &mut substitutions,
            &mut const_substitutions,
        );
        let trait_args_match = target_matches
            && trait_args
                .iter()
                .zip(&goal.trait_args)
                .all(|(actual, expected)| {
                    self.match_impl_pattern_with_consts(
                        *actual,
                        *expected,
                        &mut substitutions,
                        &mut const_substitutions,
                    )
                });
        let trait_const_args_match = trait_args_match
            && trait_const_args
                .iter()
                .zip(&goal.trait_const_args)
                .all(|(actual, expected)| {
                    self.match_const_impl_pattern(
                        actual,
                        expected,
                        &mut substitutions,
                        &mut const_substitutions,
                    )
                });
        (target_matches && trait_args_match && trait_const_args_match).then(|| UserImpl {
            goal: goal.clone(),
            impl_index,
            substitutions,
            const_substitutions,
        })
    }

    pub(crate) fn filter_more_specific_user_impls(
        &mut self,
        matches: Vec<UserImpl>,
    ) -> Vec<UserImpl> {
        // Specificity is a partial order. Remove candidates dominated by another match; multiple
        // maximal candidates remain ambiguous at the selection layer.
        matches
            .iter()
            .filter(|candidate| {
                !matches.iter().any(|other| {
                    other.impl_index != candidate.impl_index
                        && self.user_impl_more_specific(other.impl_index, candidate.impl_index)
                })
            })
            .cloned()
            .collect()
    }

    pub(crate) fn user_impl_more_specific(
        &mut self,
        specific_index: usize,
        general_index: usize,
    ) -> bool {
        self.impl_header_subsumes(general_index, specific_index)
            && !self.impl_header_subsumes(specific_index, general_index)
    }

    fn impl_header_subsumes(&mut self, general_index: usize, specific_index: usize) -> bool {
        let general = &self.trait_impls[general_index];
        let specific = &self.trait_impls[specific_index];
        self.impl_header_subsumes_signatures(general, specific)
    }

    pub(crate) fn impl_where_predicates_hold(
        &mut self,
        impl_signature: &ProgramTraitImplSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> bool {
        for predicate in &impl_signature.where_predicates {
            let self_ty =
                self.substitute_ty_with_consts(predicate.ty, substitutions, const_substitutions);
            for bound in &predicate.bounds {
                let trait_ty = self.substitute_ty_with_consts(
                    bound.trait_ty,
                    substitutions,
                    const_substitutions,
                );
                if let Some(holds) = self.satisfies_static_callable_bound_inner(self_ty, trait_ty) {
                    if !holds {
                        return false;
                    }
                    continue;
                }
                let Some((trait_id, trait_args, trait_const_args)) =
                    self.trait_id_and_args(trait_ty)
                else {
                    return false;
                };
                let dependency = TraitGoal {
                    self_ty,
                    trait_id,
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                };
                if !self.proves_inner(dependency.clone()) {
                    let is_cycle = (0..self.active_goals.len()).any(|index| {
                        let active = self.active_goals[index].clone();
                        self.goals_equivalent(&active, &dependency)
                    });
                    if !is_cycle
                        && matches!(dependency.trait_id, TraitId::Source(_))
                        && !self.unresolved_dependencies.contains(&dependency)
                    {
                        self.unresolved_dependencies.push(dependency);
                    }
                    return false;
                }
                for binding in &bound.associated_type_bindings {
                    let binding_ty = self.substitute_ty_with_consts(
                        binding.ty,
                        substitutions,
                        const_substitutions,
                    );
                    let Some(actual_ty) = self.resolve_associated_type_unchecked(
                        self_ty,
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        &binding.name,
                    ) else {
                        return false;
                    };
                    if !self.types_equivalent_inner(actual_ty, binding_ty) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Checks a static callable-shape bound, returning `None` for ordinary trait bounds.
    pub fn satisfies_static_callable_bound(
        &mut self,
        actual_ty: InternedTyId,
        bound_ty: InternedTyId,
    ) -> nia_ice::IceResult<Option<bool>> {
        let result = self.satisfies_static_callable_bound_inner(actual_ty, bound_ty);
        self.finish_operation(result)
    }

    fn satisfies_static_callable_bound_inner(
        &mut self,
        actual_ty: InternedTyId,
        bound_ty: InternedTyId,
    ) -> Option<bool> {
        let bound_ty = self.normalize(bound_ty);
        let TyKind::CallablePointee {
            params: expected_params,
            return_type: expected_return,
        } = self.interner.get(bound_ty).cloned()?
        else {
            return None;
        };
        let actual_ty = self.normalize(actual_ty);
        let (actual_params, actual_return) = match self.interner.get(actual_ty).cloned()? {
            TyKind::FunctionItem {
                params,
                return_type,
                is_variadic: false,
                ..
            }
            | TyKind::ClosureState {
                params,
                return_type,
                ..
            } => (params, return_type),
            // A type whose callable shape is not known here, such as a
            // generic parameter, is callable as the environment assumes.
            _ => return Some(self.callable_assumption_holds(actual_ty, bound_ty)),
        };
        Some(
            expected_params.len() == actual_params.len()
                && expected_params
                    .iter()
                    .zip(actual_params)
                    .all(|(expected, actual)| self.types_equivalent_inner(*expected, actual))
                && self.types_equivalent_inner(expected_return, actual_return),
        )
    }

    fn callable_assumption_holds(
        &mut self,
        actual_ty: InternedTyId,
        bound_ty: InternedTyId,
    ) -> bool {
        let assumptions = self.callable_assumptions;
        assumptions.iter().any(|assumption| {
            self.types_equivalent_inner(assumption.self_ty, actual_ty)
                && self.types_equivalent_inner(assumption.callable, bound_ty)
        })
    }

    pub(crate) fn match_impl_pattern_with_consts(
        &mut self,
        pattern: InternedTyId,
        actual: InternedTyId,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        // A composite pattern is one transactional candidate: an early field
        // may bind a parameter, but that binding must not escape if a later
        // field rejects the same candidate. Keeping the rollback here at the
        // recursion boundary covers every payload shape uniformly.
        let mut candidate_substitutions = substitutions.clone();
        let mut candidate_const_substitutions = const_substitutions.clone();
        let matched = self.match_impl_pattern_with_consts_inner(
            pattern,
            actual,
            &mut candidate_substitutions,
            &mut candidate_const_substitutions,
        );
        if matched {
            *substitutions = candidate_substitutions;
            *const_substitutions = candidate_const_substitutions;
        }
        matched
    }

    fn match_impl_pattern_with_consts_inner(
        &mut self,
        pattern: InternedTyId,
        actual: InternedTyId,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        let pattern = self.normalize(pattern);
        let actual = self.normalize(actual);
        if let Some(resolved_pattern) = self.resolve_projection_ty(pattern)
            && resolved_pattern != pattern
        {
            return self.match_impl_pattern_with_consts(
                resolved_pattern,
                actual,
                substitutions,
                const_substitutions,
            );
        }
        if let Some(resolved_actual) = self.resolve_projection_ty(actual)
            && resolved_actual != actual
        {
            return self.match_impl_pattern_with_consts(
                pattern,
                resolved_actual,
                substitutions,
                const_substitutions,
            );
        }
        match self.interner.get(pattern).cloned() {
            Some(TyKind::GenericParam(name)) => {
                // The first occurrence binds the implementation parameter. Later occurrences are
                // equality constraints and must agree with that original substitution.
                if let Some(existing) = substitutions.get(&name).copied() {
                    self.types_equivalent_inner(existing, actual)
                } else {
                    substitutions.insert(name, actual);
                    true
                }
            }
            Some(TyKind::SelfParam) => matches!(self.interner.get(actual), Some(TyKind::SelfParam)),
            Some(TyKind::FunctionItem {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
                params,
                return_type,
                is_variadic,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::FunctionItem {
                    def_id: actual_def,
                    arg_module_id: actual_module,
                    self_arg: actual_self,
                    args: actual_args,
                    const_args: actual_const_args,
                    params: actual_params,
                    return_type: actual_return,
                    is_variadic: actual_variadic,
                }) if def_id == actual_def
                    && arg_module_id == actual_module
                    && is_variadic == actual_variadic
                    && args.len() == actual_args.len()
                    && const_args.len() == actual_const_args.len()
                    && params.len() == actual_params.len() =>
                {
                    (match (self_arg, actual_self) {
                        (Some(left), Some(right)) => self.match_impl_pattern_with_consts(
                            left,
                            right,
                            substitutions,
                            const_substitutions,
                        ),
                        (None, None) => true,
                        _ => false,
                    }) && args.iter().zip(actual_args).all(|(left, right)| {
                        self.match_impl_pattern_with_consts(
                            *left,
                            right,
                            substitutions,
                            const_substitutions,
                        )
                    }) && const_args
                        .iter()
                        .zip(actual_const_args)
                        .all(|(left, right)| {
                            self.match_const_impl_pattern(
                                left,
                                &right,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && params.iter().zip(actual_params).all(|(left, right)| {
                            self.match_impl_pattern_with_consts(
                                *left,
                                right,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && self.match_impl_pattern_with_consts(
                            return_type,
                            actual_return,
                            substitutions,
                            const_substitutions,
                        )
                }
                _ => false,
            },
            Some(TyKind::BuiltinType(pattern_builtin)) => {
                matches!(self.interner.get(actual), Some(TyKind::BuiltinType(actual_builtin)) if pattern_builtin == *actual_builtin)
            }
            Some(TyKind::Opaque) => matches!(self.interner.get(actual), Some(TyKind::Opaque)),
            Some(TyKind::Tuple(pattern_elems)) => match self.interner.get(actual).cloned() {
                Some(TyKind::Tuple(actual_elems)) if pattern_elems.len() == actual_elems.len() => {
                    pattern_elems
                        .iter()
                        .zip(actual_elems)
                        .all(|(pattern_elem, actual_elem)| {
                            self.match_impl_pattern_with_consts(
                                *pattern_elem,
                                actual_elem,
                                substitutions,
                                const_substitutions,
                            )
                        })
                }
                _ => false,
            },
            Some(TyKind::ClosureState {
                closure_id,
                owner_instance,
                captures,
                params,
                return_type,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::ClosureState {
                    closure_id: actual_id,
                    owner_instance: actual_owner,
                    captures: actual_captures,
                    params: actual_params,
                    return_type: actual_return,
                }) if closure_id == actual_id
                    && owner_instance == actual_owner
                    && captures.len() == actual_captures.len()
                    && params.len() == actual_params.len() =>
                {
                    captures
                        .iter()
                        .zip(actual_captures)
                        .all(|(pattern, actual)| {
                            self.match_impl_pattern_with_consts(
                                *pattern,
                                actual,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && params.iter().zip(actual_params).all(|(pattern, actual)| {
                            self.match_impl_pattern_with_consts(
                                *pattern,
                                actual,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && self.match_impl_pattern_with_consts(
                            return_type,
                            actual_return,
                            substitutions,
                            const_substitutions,
                        )
                }
                _ => false,
            },
            Some(TyKind::Pointer { is_readonly, elem }) => matches!(
                self.interner.get(actual).cloned(),
                Some(TyKind::Pointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) if is_readonly == actual_readonly
                    && self.match_impl_pattern_with_consts(
                        elem,
                        actual_elem,
                        substitutions,
                        const_substitutions
                    )
            ),
            Some(TyKind::VolatilePointer { is_readonly, elem }) => matches!(
                self.interner.get(actual).cloned(),
                Some(TyKind::VolatilePointer {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) if is_readonly == actual_readonly
                    && self.match_impl_pattern_with_consts(elem, actual_elem, substitutions, const_substitutions)
            ),
            Some(TyKind::Slice { is_readonly, elem }) => matches!(
                self.interner.get(actual).cloned(),
                Some(TyKind::Slice {
                    is_readonly: actual_readonly,
                    elem: actual_elem,
                }) if is_readonly == actual_readonly
                    && self.match_impl_pattern_with_consts(elem, actual_elem, substitutions, const_substitutions)
            ),
            Some(TyKind::SlicePointee { elem }) => matches!(
                self.interner.get(actual).cloned(),
                Some(TyKind::SlicePointee { elem: actual_elem })
                    if self.match_impl_pattern_with_consts(elem, actual_elem, substitutions, const_substitutions)
            ),
            Some(TyKind::Array { len, elem }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Array {
                    len: actual_len,
                    elem: actual_elem,
                }) => {
                    // Array length inference and element matching form one
                    // candidate. Do not publish a length binding when the
                    // later element pattern rejects the same candidate.
                    let mut candidate_substitutions = substitutions.clone();
                    let mut candidate_const_substitutions = const_substitutions.clone();
                    let length_matches = match (&len, &actual_len) {
                        (
                            ArrayLenTy::Builtin {
                                builtin: pattern_builtin,
                                ty: pattern_ty,
                            },
                            ArrayLenTy::Builtin {
                                builtin: actual_builtin,
                                ty: actual_ty,
                            },
                        ) if pattern_builtin == actual_builtin => self
                            .match_impl_pattern_with_consts(
                                *pattern_ty,
                                *actual_ty,
                                &mut candidate_substitutions,
                                &mut candidate_const_substitutions,
                            ),
                        _ => self.match_array_len_pattern(
                            &len,
                            &actual_len,
                            &mut candidate_const_substitutions,
                        ),
                    };
                    if !length_matches {
                        return false;
                    }
                    if !self.match_impl_pattern_with_consts(
                        elem,
                        actual_elem,
                        &mut candidate_substitutions,
                        &mut candidate_const_substitutions,
                    ) {
                        return false;
                    }
                    *substitutions = candidate_substitutions;
                    *const_substitutions = candidate_const_substitutions;
                    true
                }
                _ => false,
            },
            Some(TyKind::Range { kind, bound }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Range {
                    kind: actual_kind,
                    bound: actual_bound,
                }) if kind == actual_kind => match (bound, actual_bound) {
                    (Some(bound), Some(actual_bound)) => self.match_impl_pattern_with_consts(
                        bound,
                        actual_bound,
                        substitutions,
                        const_substitutions,
                    ),
                    (None, None) => true,
                    _ => false,
                },
                _ => false,
            },
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::FunctionPointer {
                    params: actual_params,
                    return_type: actual_return,
                    is_variadic: actual_variadic,
                    abi: actual_abi,
                }) if abi == actual_abi
                    && is_variadic == actual_variadic
                    && params.len() == actual_params.len() =>
                {
                    params
                        .iter()
                        .zip(actual_params)
                        .all(|(param, actual_param)| {
                            self.match_impl_pattern_with_consts(
                                *param,
                                actual_param,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && self.match_impl_pattern_with_consts(
                            return_type,
                            actual_return,
                            substitutions,
                            const_substitutions,
                        )
                }
                _ => false,
            },
            Some(TyKind::Callable {
                is_readonly,
                params,
                return_type,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Callable {
                    is_readonly: actual_readonly,
                    params: actual_params,
                    return_type: actual_return,
                }) if is_readonly == actual_readonly && params.len() == actual_params.len() => {
                    params
                        .iter()
                        .zip(actual_params)
                        .all(|(param, actual_param)| {
                            self.match_impl_pattern_with_consts(
                                *param,
                                actual_param,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && self.match_impl_pattern_with_consts(
                            return_type,
                            actual_return,
                            substitutions,
                            const_substitutions,
                        )
                }
                _ => false,
            },
            Some(TyKind::CallablePointee {
                params,
                return_type,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::CallablePointee {
                    params: actual_params,
                    return_type: actual_return,
                }) if params.len() == actual_params.len() => {
                    params
                        .iter()
                        .zip(actual_params)
                        .all(|(param, actual_param)| {
                            self.match_impl_pattern_with_consts(
                                *param,
                                actual_param,
                                substitutions,
                                const_substitutions,
                            )
                        })
                        && self.match_impl_pattern_with_consts(
                            return_type,
                            actual_return,
                            substitutions,
                            const_substitutions,
                        )
                }
                _ => false,
            },
            Some(TyKind::Optional { elem }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Optional { elem: actual_elem }) => self
                    .match_impl_pattern_with_consts(
                        elem,
                        actual_elem,
                        substitutions,
                        const_substitutions,
                    ),
                _ => false,
            },
            Some(TyKind::ErrorUnion { error, value }) => match self.interner.get(actual).cloned() {
                Some(TyKind::ErrorUnion {
                    error: actual_error,
                    value: actual_value,
                }) => {
                    self.match_impl_pattern_with_consts(
                        error,
                        actual_error,
                        substitutions,
                        const_substitutions,
                    ) && self.match_impl_pattern_with_consts(
                        value,
                        actual_value,
                        substitutions,
                        const_substitutions,
                    )
                }
                _ => false,
            },
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Nominal {
                    def_id: actual_def,
                    args: actual_args,
                    const_args: actual_const_args,
                }) if def_id == actual_def
                    && const_args.len() == actual_const_args.len()
                    && args.len() == actual_args.len() =>
                {
                    args.iter().zip(actual_args).all(|(arg, actual_arg)| {
                        self.match_impl_pattern_with_consts(
                            *arg,
                            actual_arg,
                            substitutions,
                            const_substitutions,
                        )
                    }) && const_args
                        .iter()
                        .zip(&actual_const_args)
                        .all(|(arg, actual_arg)| {
                            self.match_const_impl_pattern(
                                arg,
                                actual_arg,
                                substitutions,
                                const_substitutions,
                            )
                        })
                }
                _ => false,
            },
            Some(TyKind::BuiltinTrait { trait_id, args }) => {
                match self.interner.get(actual).cloned() {
                    Some(TyKind::BuiltinTrait {
                        trait_id: actual_trait,
                        args: actual_args,
                    }) if trait_id == actual_trait && args.len() == actual_args.len() => {
                        args.iter().zip(actual_args).all(|(arg, actual_arg)| {
                            self.match_impl_pattern_with_consts(
                                *arg,
                                actual_arg,
                                substitutions,
                                const_substitutions,
                            )
                        })
                    }
                    _ => false,
                }
            }
            Some(TyKind::TraitObject {
                is_readonly,
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::TraitObject {
                    is_readonly: actual_readonly,
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    associated_type_bindings: actual_bindings,
                }) if is_readonly == actual_readonly
                    && trait_id == actual_trait
                    && trait_args.len() == actual_args.len()
                    && trait_const_args.len() == actual_const_args.len()
                    && associated_type_bindings.len() == actual_bindings.len() =>
                {
                    trait_args.iter().zip(actual_args).all(|(arg, actual_arg)| {
                        self.match_impl_pattern_with_consts(
                            *arg,
                            actual_arg,
                            substitutions,
                            const_substitutions,
                        )
                    }) && trait_const_args.iter().zip(&actual_const_args).all(
                        |(arg, actual_arg)| {
                            self.match_const_impl_pattern(
                                arg,
                                actual_arg,
                                substitutions,
                                const_substitutions,
                            )
                        },
                    ) && self.match_associated_type_binding_patterns(
                        &associated_type_bindings,
                        &actual_bindings,
                        substitutions,
                        const_substitutions,
                    )
                }
                _ => false,
            },
            Some(TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::TraitObjectPointee {
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    associated_type_bindings: actual_bindings,
                }) if trait_id == actual_trait
                    && trait_args.len() == actual_args.len()
                    && trait_const_args.len() == actual_const_args.len()
                    && associated_type_bindings.len() == actual_bindings.len() =>
                {
                    trait_args.iter().zip(actual_args).all(|(arg, actual_arg)| {
                        self.match_impl_pattern_with_consts(
                            *arg,
                            actual_arg,
                            substitutions,
                            const_substitutions,
                        )
                    }) && trait_const_args.iter().zip(&actual_const_args).all(
                        |(arg, actual_arg)| {
                            self.match_const_impl_pattern(
                                arg,
                                actual_arg,
                                substitutions,
                                const_substitutions,
                            )
                        },
                    ) && self.match_associated_type_binding_patterns(
                        &associated_type_bindings,
                        &actual_bindings,
                        substitutions,
                        const_substitutions,
                    )
                }
                _ => false,
            },
            Some(TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
            }) => match self.interner.get(actual).cloned() {
                Some(TyKind::Projection {
                    self_ty: actual_self,
                    trait_id: actual_trait,
                    trait_args: actual_args,
                    trait_const_args: actual_const_args,
                    name: actual_name,
                }) if trait_id == actual_trait
                    && name == actual_name
                    && trait_args.len() == actual_args.len()
                    && trait_const_args.len() == actual_const_args.len() =>
                {
                    self.match_impl_pattern_with_consts(
                        self_ty,
                        actual_self,
                        substitutions,
                        const_substitutions,
                    ) && trait_args.iter().zip(actual_args).all(|(arg, actual_arg)| {
                        self.match_impl_pattern_with_consts(
                            *arg,
                            actual_arg,
                            substitutions,
                            const_substitutions,
                        )
                    }) && trait_const_args.iter().zip(&actual_const_args).all(
                        |(arg, actual_arg)| {
                            self.match_const_impl_pattern(
                                arg,
                                actual_arg,
                                substitutions,
                                const_substitutions,
                            )
                        },
                    )
                }
                _ => false,
            },
            Some(
                TyKind::Error | TyKind::ConstOnly | TyKind::Primitive(_) | TyKind::Vector { .. },
            )
            | None => self.types_equivalent_inner(pattern, actual),
        }
    }

    pub(crate) fn match_const_impl_pattern(
        &mut self,
        pattern: &ConstGenericArg,
        actual: &ConstGenericArg,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        // A const parameter's declared type may mention a type parameter matched
        // earlier in the same impl header. Compare the instantiated argument
        // types so mixed type/const headers are checked in one environment.
        let pattern_ty =
            self.substitute_ty_with_consts(pattern.ty, substitutions, const_substitutions);
        let actual_ty =
            self.substitute_ty_with_consts(actual.ty, substitutions, const_substitutions);
        if !self.types_equivalent_inner(pattern_ty, actual_ty) {
            return false;
        }
        let actual = ConstGenericArg {
            ty: actual_ty,
            value: actual.value.clone(),
        };
        match &pattern.value {
            ConstGenericValue::GenericParam(name) => {
                if let Some(existing) = const_substitutions.get(name).cloned() {
                    let existing = ConstGenericArg {
                        ty: self.substitute_ty_with_consts(
                            existing.ty,
                            substitutions,
                            const_substitutions,
                        ),
                        ..existing
                    };
                    self.const_generic_args_equivalent(&existing, &actual)
                } else {
                    const_substitutions.insert(*name, actual);
                    true
                }
            }
            _ => {
                let pattern = ConstGenericArg {
                    ty: pattern_ty,
                    value: pattern.value.clone(),
                };
                self.const_generic_args_equivalent(&pattern, &actual)
            }
        }
    }

    pub(crate) fn match_array_len_pattern(
        &mut self,
        pattern: &ArrayLenTy,
        actual: &ArrayLenTy,
        substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        if pattern == actual {
            return true;
        }
        match (pattern, actual) {
            (ArrayLenTy::GenericParam(name), actual) => {
                let Some(actual_arg) = self.const_arg_from_array_len(actual) else {
                    return false;
                };
                if let Some(existing) = substitutions.get(name).cloned() {
                    self.const_generic_args_equivalent(&existing, &actual_arg)
                } else {
                    substitutions.insert(*name, actual_arg);
                    true
                }
            }
            _ => self.same_array_len_for_equiv(pattern, actual),
        }
    }

    pub(crate) fn const_arg_from_array_len(&self, len: &ArrayLenTy) -> Option<ConstGenericArg> {
        let ty = self.interner.primitive(PrimitiveTy::Usize);
        let value = match len {
            ArrayLenTy::ConstValue(value) => {
                ConstGenericValue::Int(nia_ty::IntConst::unsigned((*value).into()))
            }
            ArrayLenTy::GenericParam(name) => ConstGenericValue::GenericParam(*name),
            ArrayLenTy::Computation(expr) => ConstGenericValue::Computation(expr.clone()),
            ArrayLenTy::ConstExpr(id) => ConstGenericValue::ConstExpr(id.clone()),
            // A layout query is its value once the operand's layout is
            // known, and otherwise stays the symbolic query, which binds a
            // const parameter like any other length.
            ArrayLenTy::Builtin {
                builtin,
                ty: layout_ty,
            } => match self.layout_query_value(*builtin, *layout_ty) {
                Some(value) => ConstGenericValue::Int(nia_ty::IntConst::unsigned(value.into())),
                None => ConstGenericValue::Layout {
                    builtin: *builtin,
                    ty: *layout_ty,
                },
            },
            ArrayLenTy::Infer => return None,
        };
        Some(ConstGenericArg { ty, value })
    }

    /// The value of a layout query whose operand a layout product holds.
    pub(crate) fn layout_query_value(
        &self,
        builtin: nia_ids::LayoutBuiltin,
        ty: nia_ids::InternedTyId,
    ) -> Option<u64> {
        let ty = self.normalize(ty);
        let layouts = self.layouts?.get()?;
        let layout = layouts.types.get(&ty).cloned().or_else(|| {
            layouts.types.iter().find_map(|(candidate, layout)| {
                self.types_equivalent_in_layout_interner(
                    ty,
                    *candidate,
                    layouts,
                    &mut HashSet::new(),
                )
                .then(|| layout.clone())
            })
        })?;
        Some(layout.builtin_value(builtin))
    }

    fn try_match_associated_type_binding(
        &mut self,
        pattern: &nia_ty::AssociatedTypeBindingTy,
        actual: &nia_ty::AssociatedTypeBindingTy,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        if pattern.name != actual.name
            || pattern.trait_id != actual.trait_id
            || pattern.trait_args.len() != actual.trait_args.len()
            || pattern.trait_const_args.len() != actual.trait_const_args.len()
        {
            return false;
        }
        let mut candidate_substitutions = substitutions.clone();
        let mut candidate_const_substitutions = const_substitutions.clone();
        if !pattern
            .trait_args
            .iter()
            .zip(&actual.trait_args)
            .all(|(pattern, actual)| {
                self.match_impl_pattern_with_consts(
                    *pattern,
                    *actual,
                    &mut candidate_substitutions,
                    &mut candidate_const_substitutions,
                )
            })
            || !pattern
                .trait_const_args
                .iter()
                .zip(&actual.trait_const_args)
                .all(|(pattern, actual)| {
                    self.match_const_impl_pattern(
                        pattern,
                        actual,
                        &mut candidate_substitutions,
                        &mut candidate_const_substitutions,
                    )
                })
            || !self.match_impl_pattern_with_consts(
                pattern.ty,
                actual.ty,
                &mut candidate_substitutions,
                &mut candidate_const_substitutions,
            )
        {
            return false;
        }
        *substitutions = candidate_substitutions;
        *const_substitutions = candidate_const_substitutions;
        true
    }

    fn match_associated_type_binding_patterns(
        &mut self,
        patterns: &[nia_ty::AssociatedTypeBindingTy],
        actuals: &[nia_ty::AssociatedTypeBindingTy],
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        if patterns.len() != actuals.len() {
            return false;
        }
        self.match_associated_type_binding_patterns_inner(
            patterns,
            actuals,
            0,
            &mut vec![false; actuals.len()],
            substitutions,
            const_substitutions,
        )
    }

    fn match_associated_type_binding_patterns_inner(
        &mut self,
        patterns: &[nia_ty::AssociatedTypeBindingTy],
        actuals: &[nia_ty::AssociatedTypeBindingTy],
        pattern_index: usize,
        used: &mut [bool],
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        let Some(pattern) = patterns.get(pattern_index) else {
            return true;
        };
        for (actual_index, actual) in actuals.iter().enumerate() {
            if used[actual_index] {
                continue;
            }
            let mut candidate_substitutions = substitutions.clone();
            let mut candidate_const_substitutions = const_substitutions.clone();
            if !self.try_match_associated_type_binding(
                pattern,
                actual,
                &mut candidate_substitutions,
                &mut candidate_const_substitutions,
            ) {
                continue;
            }
            used[actual_index] = true;
            let matched = self.match_associated_type_binding_patterns_inner(
                patterns,
                actuals,
                pattern_index + 1,
                used,
                &mut candidate_substitutions,
                &mut candidate_const_substitutions,
            );
            used[actual_index] = false;
            if matched {
                *substitutions = candidate_substitutions;
                *const_substitutions = candidate_const_substitutions;
                return true;
            }
        }
        false
    }
}
