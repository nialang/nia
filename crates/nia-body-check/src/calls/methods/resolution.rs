// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::ReceiverAccess;
use crate::calls::args::CallTarget;
use nia_symbol::ToSymbolId;

struct DynamicTraitMethodSearch<'a> {
    candidates: &'a mut Vec<DynamicTraitMethodCandidate>,
    object_ty: InternedTyId,
    associated_type_bindings: Vec<nia_ty::AssociatedTypeBindingTy>,
    name: &'a SymbolId,
    // Vtable slots are assigned by walking the object trait and its
    // supertraits in declaration order. This counter must be shared across the
    // recursive walk so codegen indexes the same slot order that type checking
    // recorded.
    next_slot: &'a mut usize,
    visiting: &'a mut Vec<DynamicTraitInstanceKey>,
    expanded: &'a mut Vec<DynamicTraitInstanceKey>,
}

struct ContextualMethodCall<'a> {
    expr: &'a Expr,
    receiver: &'a Expr,
    name: &'a SymbolId,
    type_args: Option<&'a [BracketArg]>,
    args: &'a [Expr],
    expected: InternedTyId,
}

#[derive(Clone, PartialEq, Eq)]
struct DynamicTraitInstanceKey {
    trait_id: TraitId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
}

/// The arguments of an extension method call, for generic inference.
pub(in crate::calls::methods) enum ExtensionCallArgs<'a> {
    /// The call writes no generic arguments: they are inferred from `args`,
    /// checked against the uninstantiated `params`.
    Inferred {
        args: &'a [Expr],
        params: &'a [InternedTyId],
    },
    /// The call writes the method's generic arguments.
    Written,
}

/// The extension methods matching a receiver, as method lookup sees them.
pub(in crate::calls::methods) struct ExtensionMethodMatches {
    /// The candidates whose where clause can hold.
    pub(in crate::calls::methods) candidates: Vec<MethodCandidate>,
    /// The methods whose target matches but whose where clause cannot hold.
    pub(in crate::calls::methods) unsatisfied: Vec<UnsatisfiedExtensionMethod>,
}

/// An extension method passed over because `subject: bound` cannot hold.
pub(in crate::calls::methods) struct UnsatisfiedExtensionMethod {
    pub(in crate::calls::methods) candidate: MethodCandidate,
    pub(in crate::calls::methods) subject: InternedTyId,
    pub(in crate::calls::methods) bound: InternedTyId,
}

impl<'a> BodyChecker<'a> {
    fn contextual_receiver_probe(&self) -> BodyChecker<'a> {
        let mut probe = self.clone_for_type_compare();
        probe.unowned_provider_demands =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashSet::new()));
        probe.provider_demands_by_function =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashMap::new()));
        probe.local_types = self.local_types.clone();
        probe.global_types = self.global_types.clone();
        probe.const_types = self.const_types.clone();
        probe
    }

    pub(in crate::calls::methods) fn contextual_method_receiver_type(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        name: &SymbolId,
        type_args: Option<&[BracketArg]>,
        args: &[Expr],
        expected: InternedTyId,
    ) -> ContextualReceiverInference {
        let call = ContextualMethodCall {
            expr,
            receiver,
            name,
            type_args,
            args,
            expected,
        };
        let mut standalone = self.contextual_receiver_probe();
        let standalone_ty = standalone.check_expr(call.receiver);
        if standalone.diagnostics.is_empty() && standalone_ty != standalone.error() {
            return ContextualReceiverInference::Unavailable;
        }

        self.ensure_callable_extension_methods_named(name);
        let methods = self
            .callable_extension_methods_by_name
            .get(name)
            .map(|methods| methods.methods.clone())
            .unwrap_or_default();
        let mut receiver_types = Vec::new();
        for method in methods {
            let mut probe = self.contextual_receiver_probe();
            let Some(receiver_ty) = probe.contextual_extension_receiver_candidate(&call, &method)
            else {
                continue;
            };
            if !receiver_types
                .iter()
                .any(|existing| probe.types_match(*existing, receiver_ty))
            {
                receiver_types.push(receiver_ty);
            }
        }
        for trait_id in self.trait_ids_with_method_named(call.name) {
            let Some(trait_signature) = self.resolved_trait_signature(trait_id) else {
                continue;
            };
            let trait_methods = trait_signature
                .methods
                .iter()
                .filter(|method| method.name == *call.name)
                .cloned()
                .collect::<Vec<_>>();
            let impls = self
                .program_trait_impls
                .iter()
                .filter(|impl_signature| {
                    impl_signature.trait_id == nia_ids::TraitId::Source(trait_id)
                })
                .cloned()
                .collect::<Vec<_>>();
            for trait_method in &trait_methods {
                for impl_signature in &impls {
                    let mut probe = self.contextual_receiver_probe();
                    let Some(receiver_ty) = probe.contextual_trait_receiver_candidate(
                        &call,
                        trait_id,
                        trait_method,
                        impl_signature,
                    ) else {
                        continue;
                    };
                    if !receiver_types
                        .iter()
                        .any(|existing| probe.types_match(*existing, receiver_ty))
                    {
                        receiver_types.push(receiver_ty);
                    }
                }
            }
        }
        match receiver_types.as_slice() {
            [] => ContextualReceiverInference::Unavailable,
            [receiver_ty] => ContextualReceiverInference::Unique(*receiver_ty),
            _ => ContextualReceiverInference::Ambiguous,
        }
    }

    fn contextual_trait_receiver_candidate(
        &mut self,
        call: &ContextualMethodCall<'_>,
        trait_id: GlobalDefId,
        trait_method: &nia_item_signatures::TraitMethodSignature,
        impl_signature: &nia_item_signatures::ProgramTraitImplSignature,
    ) -> Option<InternedTyId> {
        trait_method.signature.params.first()?.receiver?;
        let (lowered_type_args, lowered_const_args) = self.lowered_method_type_args(
            call.expr.span,
            call.type_args,
            &trait_method.signature.generic_params,
        )?;
        let (trait_substitutions, trait_const_substitutions) = self
            .generic_substitutions_and_consts_for_def(
                trait_id,
                &impl_signature.trait_args,
                &impl_signature.trait_const_args,
            );
        let target_pattern = self.normalize_aliases_in_type(impl_signature.target_ty);
        let mut substitutions = SymbolMap::default();
        let mut const_substitutions = SymbolMap::default();
        if call.type_args.is_some() {
            for (param, ty) in trait_method
                .signature
                .generic_params
                .iter()
                .filter(|param| {
                    matches!(
                        param.kind,
                        nia_item_signatures::GenericParamSignatureKind::Type
                    )
                })
                .zip(lowered_type_args.iter().copied())
            {
                substitutions.insert(param.name, ty);
            }
            for (param, arg) in trait_method
                .signature
                .generic_params
                .iter()
                .filter(|param| {
                    matches!(
                        param.kind,
                        nia_item_signatures::GenericParamSignatureKind::Const { .. }
                    )
                })
                .zip(lowered_const_args.iter().cloned())
            {
                const_substitutions.insert(param.name, arg);
            }
        }

        let instantiate_trait_pattern = |this: &mut Self, ty| {
            this.substitute_generics_and_consts_with_self(
                ty,
                &trait_substitutions,
                &trait_const_substitutions,
                target_pattern,
            )
        };
        let return_pattern = instantiate_trait_pattern(self, trait_method.signature.return_type);
        self.infer_generics_from_type(
            return_pattern,
            call.expected,
            &mut substitutions,
            call.expr.span,
        );
        self.infer_const_generics_from_type(
            return_pattern,
            call.expected,
            &mut const_substitutions,
            call.expr.span,
        );
        let params = trait_method
            .signature
            .params
            .iter()
            .skip(1)
            .map(|param| instantiate_trait_pattern(self, param.ty))
            .collect::<Vec<_>>();
        self.infer_method_generics_from_args(
            call.args,
            &params,
            &mut substitutions,
            &InferableGenerics::of(&trait_method.signature.generic_params),
            &trait_method.signature.where_predicates,
            &mut const_substitutions,
        );
        for (param, arg) in params.iter().zip(call.args) {
            if let Some(actual) = self.expr_ty(arg) {
                self.infer_const_generics_from_type(
                    *param,
                    actual,
                    &mut const_substitutions,
                    arg.span,
                );
            }
        }
        self.infer_method_generics_from_where_predicates(
            &trait_method.signature,
            &impl_signature.where_predicates,
            &mut substitutions,
        );
        let receiver_ty = self.substitute_generics_and_consts(
            target_pattern,
            &substitutions,
            &const_substitutions,
        );
        let receiver_ty = self.normalize_aliases_in_type(receiver_ty);
        if self.type_contains_generic_param(receiver_ty)
            || self.type_contains_const_generic_param(receiver_ty)
        {
            return None;
        }
        let actual_receiver = self.check_expr_with_expected(call.receiver, Some(receiver_ty));
        if actual_receiver == self.error()
            || !self.types_match(receiver_ty, actual_receiver)
            || !self.diagnostics.is_empty()
        {
            return None;
        }
        let candidate = self
            .trait_method_candidates_for_receiver(receiver_ty, call.name)
            .into_iter()
            .find(|candidate| {
                candidate.trait_id == trait_id
                    && candidate.trait_method_id.def_id == trait_method.def_id
            })?;
        let method_call = MethodCall {
            span: call.expr.span,
            callee_span: Self::call_callee_span(call.expr),
            node_key: &call.expr.node_key,
            receiver: call.receiver,
            receiver_ty,
            actual_receiver_ty: actual_receiver,
            name: call.name,
            type_args: call.type_args,
            args: call.args,
            expected: Some(call.expected),
        };
        let result = self.check_method_call_with_receiver_ty(
            method_call,
            Vec::new(),
            vec![candidate],
            Vec::new(),
            true,
        )?;
        if result == self.error()
            || !self.types_match(call.expected, result)
            || !self.diagnostics.is_empty()
        {
            return None;
        }
        Some(receiver_ty)
    }

    fn contextual_extension_receiver_candidate(
        &mut self,
        call: &ContextualMethodCall<'_>,
        method: &crate::CallableExtensionMethod,
    ) -> Option<InternedTyId> {
        let signature = self
            .resolved_function_signature(method.method.def_id)?
            .signature;
        signature.params.first()?.receiver?;
        let (lowered_type_args, lowered_const_args) = self.lowered_method_type_args(
            call.expr.span,
            call.type_args,
            &signature.generic_params,
        )?;
        let mut substitutions = SymbolMap::default();
        let mut const_substitutions = SymbolMap::default();
        if call.type_args.is_some() {
            for (param, ty) in signature
                .generic_params
                .iter()
                .filter(|param| {
                    matches!(
                        param.kind,
                        nia_item_signatures::GenericParamSignatureKind::Type
                    )
                })
                .zip(lowered_type_args.iter().copied())
            {
                substitutions.insert(param.name, ty);
            }
            for (param, arg) in signature
                .generic_params
                .iter()
                .filter(|param| {
                    matches!(
                        param.kind,
                        nia_item_signatures::GenericParamSignatureKind::Const { .. }
                    )
                })
                .zip(lowered_const_args.iter().cloned())
            {
                const_substitutions.insert(param.name, arg);
            }
        }

        let target_pattern = self.normalize_aliases_in_type(method.target_ty);
        let return_pattern = self.substitute_generics_and_consts_with_self(
            signature.return_type,
            &substitutions,
            &const_substitutions,
            target_pattern,
        );
        self.infer_generics_from_type(
            return_pattern,
            call.expected,
            &mut substitutions,
            call.expr.span,
        );
        self.infer_const_generics_from_type(
            return_pattern,
            call.expected,
            &mut const_substitutions,
            call.expr.span,
        );

        let params = signature
            .params
            .iter()
            .skip(1)
            .map(|param| {
                self.substitute_generics_and_consts_with_self(
                    param.ty,
                    &substitutions,
                    &const_substitutions,
                    target_pattern,
                )
            })
            .collect::<Vec<_>>();
        self.infer_method_generics_from_args(
            call.args,
            &params,
            &mut substitutions,
            &InferableGenerics::of(&signature.generic_params),
            &signature.where_predicates,
            &mut const_substitutions,
        );
        for (param, arg) in params.iter().zip(call.args) {
            if let Some(actual) = self.expr_ty(arg) {
                self.infer_const_generics_from_type(
                    *param,
                    actual,
                    &mut const_substitutions,
                    arg.span,
                );
            }
        }
        self.infer_method_generics_from_where_predicates(
            &signature,
            &method.method.where_predicates,
            &mut substitutions,
        );

        let receiver_ty = self.substitute_generics_and_consts(
            target_pattern,
            &substitutions,
            &const_substitutions,
        );
        let receiver_ty = self.normalize_aliases_in_type(receiver_ty);
        if self.type_contains_generic_param(receiver_ty)
            || self.type_contains_const_generic_param(receiver_ty)
        {
            return None;
        }
        let actual_receiver = self.check_expr_with_expected(call.receiver, Some(receiver_ty));
        if actual_receiver == self.error()
            || !self.types_match(receiver_ty, actual_receiver)
            || !self.diagnostics.is_empty()
        {
            return None;
        }

        let candidate = self
            .method_candidates_for_receiver(receiver_ty, call.name)
            .into_iter()
            .find(|candidate| candidate.method.def_id == method.method.def_id)?;
        let method_call = MethodCall {
            span: call.expr.span,
            callee_span: Self::call_callee_span(call.expr),
            node_key: &call.expr.node_key,
            receiver: call.receiver,
            receiver_ty,
            actual_receiver_ty: actual_receiver,
            name: call.name,
            type_args: call.type_args,
            args: call.args,
            expected: Some(call.expected),
        };
        let result = self.check_method_call_with_receiver_ty(
            method_call,
            vec![candidate],
            Vec::new(),
            Vec::new(),
            false,
        )?;
        if result == self.error()
            || !self.types_match(call.expected, result)
            || !self.diagnostics.is_empty()
        {
            return None;
        }
        Some(receiver_ty)
    }

    fn dynamic_trait_instance_keys_equivalent(
        &mut self,
        left: &DynamicTraitInstanceKey,
        right: &DynamicTraitInstanceKey,
    ) -> bool {
        left.trait_id == right.trait_id
            && left.trait_args.len() == right.trait_args.len()
            && left
                .trait_args
                .iter()
                .zip(&right.trait_args)
                .all(|(left, right)| {
                    self.types_equivalent_without_projection_resolution(*left, *right)
                })
            && self.const_generic_arg_slices_match(&left.trait_const_args, &right.trait_const_args)
    }
}

struct TraitMethodCandidateSource<'a> {
    trait_id: GlobalDefId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
    self_ty: InternedTyId,
    name: &'a SymbolId,
    signature: &'a nia_item_signatures::TraitSignature,
    is_assumed: bool,
}

impl<'a> BodyChecker<'a> {
    pub(crate) fn record_provider_demand(&self, demand: crate::ProviderDemand) {
        if let Some(function) = self.current_def_id {
            self.provider_demands_by_function
                .borrow_mut()
                .entry(function)
                .or_default()
                .insert(demand);
        } else {
            self.unowned_provider_demands.borrow_mut().insert(demand);
        }
    }

    pub(in crate::calls) fn record_method_provider_demand(
        &mut self,
        receiver_ty: InternedTyId,
        method_name: Option<SymbolId>,
    ) -> bool {
        if self.provider_demand_target_is_error(receiver_ty) {
            return false;
        }
        let target = self.provider_owner_identity(receiver_ty);
        self.record_provider_demand(crate::ProviderDemand {
            source_path: self.source_path.clone(),
            request: crate::ProviderRequest::Method {
                target_type_name: target.name,
                // Structural receivers get their trait implementations from
                // std, the builtin traits' package.
                target_package: target.package.unwrap_or(nia_symbol::known::STD),
                target_module_segments: target.module_segments,
                method_name,
            },
        });
        true
    }

    pub(crate) fn record_trait_provider_demand(
        &self,
        self_ty: InternedTyId,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
    ) {
        // During discovery a missing provider can leave an argument in
        // recovery. Recording it as an anonymous type would outlive the
        // failed check and broaden the plan even after the argument resolves.
        if self.provider_demand_target_is_error(self_ty)
            || trait_args.iter().any(|&arg| self.is_error_recovery_ty(arg))
        {
            return;
        }
        let target = self.provider_owner_identity(self_ty);
        let trait_name = match trait_id {
            TraitId::Source(def_id) => {
                let Some(name) = self.definition_name(def_id) else {
                    return;
                };
                name
            }
            TraitId::Builtin(builtin) => builtin.symbol_id(),
        };
        self.record_provider_demand(crate::ProviderDemand {
            source_path: self.source_path.clone(),
            request: crate::ProviderRequest::TraitImpl {
                target_type_name: target.name,
                target_package: target.package,
                target_module_segments: target.module_segments,
                trait_name,
                trait_package: self.provider_trait_package(trait_id),
                trait_type_arguments: trait_args
                    .iter()
                    .map(|arg| {
                        let owner = self.provider_owner_identity(*arg);
                        crate::ProviderTypeArgument {
                            name: owner.name,
                            package: owner.package,
                        }
                    })
                    .collect(),
            },
        });
    }

    pub(crate) fn record_trait_solver_dependencies(
        &self,
        solver: &nia_trait_solve::TraitSolver<'_>,
    ) {
        for goal in solver.unresolved_dependencies() {
            self.record_trait_provider_demand(goal.self_ty, goal.trait_id, &goal.trait_args);
        }
    }

    /// The owner of a type of a goal, as implementation lookup finds it;
    /// see [`nia_ty::coherence`].
    fn provider_owner_identity(&self, ty: InternedTyId) -> nia_ty::coherence::OwnerIdentity {
        nia_ty::coherence::coherence_owner(|ty| self.interner.get(ty).cloned(), ty).identity(
            |def_id| self.definition_name(def_id),
            |module_id| {
                self.program
                    .module_path
                    .and_then(|module_path| module_path(module_id))
                    .map(|path| (path.package, path.segments))
            },
        )
    }

    fn provider_trait_package(&self, trait_id: TraitId) -> Option<nia_symbol::SymbolId> {
        match trait_id {
            TraitId::Builtin(_) => Some(nia_symbol::known::STD),
            TraitId::Source(def_id) => self
                .program
                .module_path
                .and_then(|module_path| module_path(def_id.module_id))
                .map(|path| path.package),
        }
    }

    fn provider_demand_target_is_error(&self, ty: InternedTyId) -> bool {
        self.is_error_recovery_ty(ty) || matches!(self.interner.get(ty), Some(TyKind::ConstOnly))
    }

    pub(in crate::calls) fn record_semantic_provider_module(&self, module_id: nia_ids::ModuleId) {
        if module_id == self.defs.module_id {
            return;
        }
        let Some(module_path) = self
            .program
            .module_source_path
            .and_then(|module_source_path| module_source_path(module_id))
        else {
            return;
        };
        self.record_provider_demand(crate::ProviderDemand {
            source_path: self.source_path.clone(),
            request: crate::ProviderRequest::ModuleSemantic { module_path },
        });
    }

    pub(crate) fn definition_name(&self, def_id: GlobalDefId) -> Option<SymbolId> {
        if def_id.module_id == self.defs.module_id {
            return self.defs.defs.get(def_id.def_id).map(|def| def.name);
        }
        self.program
            .defs
            .and_then(|defs| defs(def_id.module_id))
            .and_then(|defs| defs.defs.get(def_id.def_id).map(|def| def.name))
    }

    fn ensure_callable_extension_methods_named(&mut self, name: &SymbolId) {
        if self.callable_extension_methods_by_name.contains_key(name) {
            return;
        }
        let mut methods = self
            .with_visible_extensions(|extensions| extensions.all_method_candidates_named(name))
            .into_iter()
            .filter(|(_, method)| method.trait_id.is_none())
            .filter_map(|(target_ty, method)| {
                let inaccessible_visibility = if method.is_callable {
                    None
                } else if method.def_id.module_id == self.defs.module_id {
                    Some(self.defs.defs.get(method.def_id.def_id)?.visibility)
                } else {
                    let defs = self.program.defs?(method.def_id.module_id)?;
                    Some(defs.defs.get(method.def_id.def_id)?.visibility)
                };
                Some(crate::CallableExtensionMethod {
                    target_ty,
                    method,
                    inaccessible_visibility,
                })
            })
            .collect::<Vec<_>>();
        let mut seen = std::collections::HashSet::new();
        methods.retain(|method| seen.insert(method.method.def_id));
        let mut indexed = crate::CallableExtensionMethods {
            methods,
            ..crate::CallableExtensionMethods::default()
        };
        for (index, method) in indexed.methods.iter().enumerate() {
            if let Some(base) = self.receiver_base_type(method.target_ty) {
                indexed
                    .methods_by_base
                    .entry(base.def_id)
                    .or_default()
                    .push(index);
            } else {
                indexed.unbased_methods.push(index);
            }
        }
        self.callable_extension_methods_by_name
            .insert(*name, indexed);
    }

    fn ensure_nominal_owner_methods(&mut self, receiver_ty: InternedTyId, name: &SymbolId) {
        let Some(base) = self.receiver_base_type(receiver_ty) else {
            return;
        };
        if base.def_id.module_id == self.defs.module_id {
            return;
        }
        let Some(indexed) = self.callable_extension_methods_by_name.get_mut(name) else {
            return;
        };
        if !indexed.owner_targets.insert(base.def_id) {
            return;
        }
        let Some(load_methods) = self.program.module_extension_methods_named else {
            return;
        };
        let methods = load_methods(base.def_id.module_id, name);
        if methods.is_empty() {
            return;
        }
        let Some(normalization) = self
            .program
            .extension_type_normalizations
            .and_then(|load| load(base.def_id.module_id))
        else {
            return;
        };
        let Some(defs) = self
            .program
            .defs
            .and_then(|load| load(base.def_id.module_id))
        else {
            return;
        };
        // A nominal type's own members are available through its qualified
        // type path. This does not import unrelated extensions from that
        // module, or extensions contributed by its dependencies.
        for method in methods {
            let target_ty = normalization.normalize(method.target_ty);
            if method.trait_id.is_some()
                || method.def_id.module_id != base.def_id.module_id
                || !matches!(self.interner.get(target_ty),
                    Some(TyKind::Nominal { def_id, .. }) if *def_id == base.def_id)
            {
                continue;
            }
            let Some(def) = defs.defs.get(method.def_id.def_id) else {
                continue;
            };
            let is_callable = self
                .program
                .member_visibility_allows
                .is_some_and(|allows| allows(def.visibility, method.def_id.module_id));
            let Some(indexed) = self.callable_extension_methods_by_name.get_mut(name) else {
                return;
            };
            if indexed
                .methods
                .iter()
                .any(|existing| existing.method.def_id == method.def_id)
            {
                continue;
            }
            let index = indexed.methods.len();
            let inaccessible_visibility = (!is_callable).then_some(def.visibility);
            indexed.methods.push(crate::CallableExtensionMethod {
                target_ty,
                method: VisibleExtensionMethod::from_indexed(
                    &method,
                    |ty| normalization.normalize(ty),
                    is_callable,
                    false,
                ),
                inaccessible_visibility,
            });
            indexed
                .methods_by_base
                .entry(base.def_id)
                .or_default()
                .push(index);
        }
    }

    pub(in crate::calls) fn method_candidates_for_target(
        &mut self,
        target_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<MethodCandidate> {
        self.method_candidates_for_target_with_access(target_ty, name, false)
    }

    pub(in crate::calls) fn inaccessible_method_candidates_for_target(
        &mut self,
        target_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<MethodCandidate> {
        self.method_candidates_for_target_with_access(target_ty, name, true)
    }

    fn method_candidates_for_target_with_access(
        &mut self,
        target_ty: InternedTyId,
        name: &SymbolId,
        inaccessible: bool,
    ) -> Vec<MethodCandidate> {
        self.profile_stage("body_check.profile.method.callable_named", |this| {
            this.ensure_callable_extension_methods_named(name)
        });
        self.ensure_nominal_owner_methods(target_ty, name);
        let methods_len = self
            .callable_extension_methods_by_name
            .get(name)
            .map(|methods| methods.methods.len())
            .unwrap_or_default();
        let mut candidates = Vec::new();
        for index in 0..methods_len {
            let Some((candidate_ty, method, inaccessible_visibility)) = self
                .callable_extension_methods_by_name
                .get(name)
                .and_then(|methods| methods.methods.get(index))
                .map(|method| {
                    (
                        method.target_ty,
                        method.method.clone(),
                        method.inaccessible_visibility,
                    )
                })
            else {
                continue;
            };
            if inaccessible_visibility.is_some() != inaccessible {
                continue;
            }
            let mut target_substitutions = SymbolMap::default();
            let mut target_const_substitutions = SymbolMap::default();
            if self.profile_stage("body_check.profile.method.match_target", |this| {
                this.match_type_pattern_with_consts(
                    candidate_ty,
                    target_ty,
                    &mut target_substitutions,
                    &mut target_const_substitutions,
                )
            }) {
                candidates.push(MethodCandidate {
                    target_ty: candidate_ty,
                    self_ty: target_ty,
                    method,
                    inaccessible_visibility,
                    target_substitutions,
                    target_const_substitutions,
                });
            }
        }
        candidates
    }

    pub(in crate::calls::methods) fn method_candidates_for_receiver(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<MethodCandidate> {
        self.extension_method_matches(receiver_ty, name).candidates
    }

    /// The extension methods named `name` whose target matches the
    /// receiver, at the first auto-dereference level that has one whose
    /// where clause can hold, and those passed over because their where
    /// clause cannot.
    pub(in crate::calls::methods) fn extension_method_matches(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> ExtensionMethodMatches {
        let mut unsatisfied = Vec::new();
        self.profile_stage("body_check.profile.method.callable_named", |this| {
            this.ensure_callable_extension_methods_named(name)
        });
        self.ensure_nominal_owner_methods(receiver_ty, name);
        let mut receiver_ty = self.normalize_aliases_in_type(receiver_ty);
        loop {
            let receiver_base = self.receiver_base_type(receiver_ty);
            let candidate_indexes = self
                .callable_extension_methods_by_name
                .get(name)
                .map(|methods| {
                    self.callable_method_indexes_for_receiver_base(
                        methods,
                        receiver_base.as_ref().map(|base| base.def_id),
                    )
                })
                .unwrap_or_default();
            let mut candidates = Vec::new();
            for index in candidate_indexes {
                let Some((target_ty, method, inaccessible_visibility)) = self
                    .callable_extension_methods_by_name
                    .get(name)
                    .and_then(|methods| methods.methods.get(index))
                    .map(|method| {
                        (
                            method.target_ty,
                            method.method.clone(),
                            method.inaccessible_visibility,
                        )
                    })
                else {
                    continue;
                };
                let target_ty = self.normalize_aliases_in_type(target_ty);
                if self.extension_receiver_base_mismatch(target_ty, receiver_base.as_ref()) {
                    continue;
                }
                let mut target_substitutions = SymbolMap::default();
                let mut target_const_substitutions = SymbolMap::default();
                let matches_receiver =
                    self.profile_stage("body_check.profile.method.match_receiver", |this| {
                        this.match_extension_receiver_target(
                            target_ty,
                            method.def_id,
                            receiver_ty,
                            &mut target_substitutions,
                            &mut target_const_substitutions,
                        )
                    });
                if matches_receiver {
                    let unholdable = self.first_unholdable_where_bound(
                        &method.where_predicates,
                        &target_substitutions,
                        &target_const_substitutions,
                    );
                    let candidate = MethodCandidate {
                        target_ty,
                        self_ty: receiver_ty,
                        method,
                        inaccessible_visibility,
                        target_substitutions,
                        target_const_substitutions,
                    };
                    match unholdable {
                        None => candidates.push(candidate),
                        Some(bound) => unsatisfied.push(UnsatisfiedExtensionMethod {
                            candidate,
                            subject: bound.0,
                            bound: bound.1,
                        }),
                    }
                }
            }
            if !candidates.is_empty() || self.receiver_is_trait_object(receiver_ty) {
                return ExtensionMethodMatches {
                    candidates,
                    unsatisfied,
                };
            }
            match self.interner.get(receiver_ty) {
                Some(TyKind::Pointer { elem, .. }) => {
                    receiver_ty = self.normalize_aliases_in_type(*elem);
                }
                _ => {
                    return ExtensionMethodMatches {
                        candidates,
                        unsatisfied,
                    };
                }
            }
        }
    }

    fn callable_method_indexes_for_receiver_base(
        &self,
        methods: &crate::CallableExtensionMethods,
        receiver_base: Option<GlobalDefId>,
    ) -> Vec<usize> {
        let base_methods = receiver_base
            .and_then(|base| methods.methods_by_base.get(&base))
            .into_iter()
            .flat_map(|methods| methods.iter().copied());
        base_methods
            .chain(methods.unbased_methods.iter().copied())
            .collect()
    }

    fn extension_receiver_base_mismatch(
        &self,
        target_ty: InternedTyId,
        receiver_base: Option<&crate::ReceiverBase>,
    ) -> bool {
        let Some(receiver_base) = receiver_base else {
            return false;
        };
        let Some(target_base) = self.receiver_base_type(target_ty) else {
            return false;
        };
        target_base.def_id != receiver_base.def_id
    }

    fn receiver_is_trait_object(&mut self, receiver_ty: InternedTyId) -> bool {
        let receiver_ty = self.normalize_aliases_in_type(receiver_ty);
        matches!(
            self.interner.get(receiver_ty),
            Some(TyKind::TraitObject { .. })
        )
    }

    fn receiver_candidate_target_ty(
        &mut self,
        target_ty: InternedTyId,
        method_id: GlobalDefId,
    ) -> InternedTyId {
        self.method_receiver_kind(method_id)
            .map(|receiver| self.receiver_ty_for_target(target_ty, receiver))
            .unwrap_or(target_ty)
    }

    fn method_receiver_kind(&mut self, method_id: GlobalDefId) -> Option<ReceiverKind> {
        if let Some(receiver_kind) = self.method_receiver_kinds.get(&method_id).copied() {
            return receiver_kind;
        }
        let receiver_kind = self
            .resolved_function_signature(method_id)
            .and_then(|resolved| {
                resolved
                    .signature
                    .params
                    .first()
                    .and_then(|param| param.receiver)
            });
        self.method_receiver_kinds.insert(method_id, receiver_kind);
        receiver_kind
    }

    fn match_extension_receiver_target(
        &mut self,
        target_ty: InternedTyId,
        method_id: GlobalDefId,
        receiver_ty: InternedTyId,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<nia_ty::ConstGenericArg>,
    ) -> bool {
        let candidate_target_ty = self.receiver_candidate_target_ty(target_ty, method_id);
        if self.try_match_type_pattern_with_consts(
            candidate_target_ty,
            receiver_ty,
            substitutions,
            const_substitutions,
        ) {
            return true;
        }
        if self.try_match_type_pattern_with_consts(
            target_ty,
            receiver_ty,
            substitutions,
            const_substitutions,
        ) {
            return true;
        }
        if self.method_receiver_kind(method_id) == Some(ReceiverKind::RefReadOnly)
            && let Some(readonly_receiver_ty) = self.mutable_slice_as_readonly(receiver_ty)
            && self.try_match_type_pattern_with_consts(
                candidate_target_ty,
                readonly_receiver_ty,
                substitutions,
                const_substitutions,
            )
        {
            return true;
        }
        if self.trait_object_extension_target_matches_receiver(
            target_ty,
            receiver_ty,
            substitutions,
        ) {
            return true;
        }
        let receiver_ty = self.normalization.normalize(receiver_ty);
        if let Some(TyKind::Pointer { elem, .. }) = self.interner.get(receiver_ty) {
            return self.match_extension_receiver_target(
                target_ty,
                method_id,
                *elem,
                substitutions,
                const_substitutions,
            );
        }
        false
    }

    fn mutable_slice_as_readonly(&mut self, receiver_ty: InternedTyId) -> Option<InternedTyId> {
        let receiver_ty = self.normalization.normalize(receiver_ty);
        let Some(TyKind::Slice {
            is_readonly: false,
            elem,
        }) = self.interner.get(receiver_ty).cloned()
        else {
            return None;
        };
        Some(self.interner.intern(TyKind::Slice {
            is_readonly: true,
            elem,
        }))
    }

    fn trait_object_extension_target_matches_receiver(
        &mut self,
        target_ty: InternedTyId,
        receiver_ty: InternedTyId,
        substitutions: &mut SymbolMap<InternedTyId>,
    ) -> bool {
        let Some(TyKind::TraitObjectPointee {
            trait_id,
            trait_args,
            trait_const_args,
            associated_type_bindings,
        }) = self.interner.get(target_ty).cloned()
        else {
            return false;
        };
        if !associated_type_bindings.is_empty() {
            return false;
        }
        let receiver_ty = self.normalization.normalize(receiver_ty);
        let receiver_self_ty = match self.interner.get(receiver_ty).cloned() {
            Some(TyKind::Pointer { elem, .. }) => self.normalization.normalize(elem),
            _ => receiver_ty,
        };
        let mut concrete_trait_args = Vec::new();
        for trait_arg in trait_args {
            let trait_arg = self.substitute_generics(trait_arg, substitutions);
            if matches!(
                self.interner.get(self.normalization.normalize(trait_arg)),
                Some(TyKind::GenericParam(_))
            ) {
                return false;
            }
            concrete_trait_args.push(trait_arg);
        }
        let mut concrete_trait_const_args = Vec::new();
        for mut trait_const_arg in trait_const_args {
            trait_const_arg.map_types(|ty| self.substitute_generics(ty, substitutions));
            concrete_trait_const_args.push(trait_const_arg);
        }
        self.current_context_proves_trait_obligation_with_const_args(
            receiver_self_ty,
            trait_id,
            concrete_trait_args,
            concrete_trait_const_args,
        )
    }

    pub(in crate::calls::methods) fn trait_method_candidates_for_receiver(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<TraitMethodCandidate> {
        let mut candidates = self.assumed_trait_method_candidates_for_receiver(receiver_ty, name);
        if !candidates.is_empty() {
            return candidates;
        }
        let Some(self_ty) = self.trait_receiver_self_ty(receiver_ty) else {
            return Vec::new();
        };
        self.push_visible_impl_trait_method_candidates(&mut candidates, self_ty, name);
        candidates
    }

    pub(in crate::calls::methods) fn assumed_trait_method_candidates_for_receiver(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<TraitMethodCandidate> {
        let Some(self_ty) = self.trait_receiver_self_ty(receiver_ty) else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for goal in self.current_trait_goals() {
            if !self.types_match(goal.self_ty, self_ty) {
                continue;
            }
            let TraitId::Source(trait_id) = goal.trait_id else {
                continue;
            };
            let Some(trait_signature) = self.resolved_trait_signature(trait_id) else {
                continue;
            };
            let trait_args = goal.trait_args;
            let trait_const_args = goal.trait_const_args;
            self.push_trait_method_candidates(
                &mut candidates,
                TraitMethodCandidateSource {
                    trait_id,
                    trait_args,
                    trait_const_args,
                    self_ty,
                    name,
                    signature: &trait_signature,
                    is_assumed: true,
                },
            );
        }
        candidates
    }

    pub(in crate::calls::methods) fn trait_method_candidates_for_target(
        &mut self,
        target_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<TraitMethodCandidate> {
        let self_ty = target_ty;
        let mut candidates = Vec::new();
        for goal in self.current_trait_goals() {
            if !self.types_match(goal.self_ty, self_ty) {
                continue;
            }
            let TraitId::Source(trait_id) = goal.trait_id else {
                continue;
            };
            let Some(trait_signature) = self.resolved_trait_signature(trait_id) else {
                continue;
            };
            let trait_args = goal.trait_args;
            let trait_const_args = goal.trait_const_args;
            self.push_trait_method_candidates(
                &mut candidates,
                TraitMethodCandidateSource {
                    trait_id,
                    trait_args,
                    trait_const_args,
                    self_ty,
                    name,
                    signature: &trait_signature,
                    is_assumed: true,
                },
            );
        }
        if !candidates.is_empty() {
            return candidates;
        }
        self.push_visible_impl_trait_method_candidates(&mut candidates, self_ty, name);
        candidates
    }

    fn push_visible_impl_trait_method_candidates(
        &mut self,
        candidates: &mut Vec<TraitMethodCandidate>,
        self_ty: InternedTyId,
        name: &SymbolId,
    ) {
        for trait_id in self.trait_ids_with_method_named(name) {
            let Some(trait_signature) = self.resolved_trait_signature(trait_id) else {
                continue;
            };
            for (trait_args, trait_const_args) in
                self.visible_trait_arg_candidates(self_ty, TraitId::Source(trait_id))
            {
                self.push_trait_method_candidates(
                    candidates,
                    TraitMethodCandidateSource {
                        trait_id,
                        trait_args,
                        trait_const_args,
                        self_ty,
                        name,
                        signature: &trait_signature,
                        is_assumed: false,
                    },
                );
            }
        }
    }

    fn trait_ids_with_method_named(&mut self, name: &SymbolId) -> Vec<GlobalDefId> {
        if let Some(trait_ids) = self.traits_by_method_name.get(name) {
            return trait_ids.clone();
        }
        let mut trait_ids = self
            .program_signature_scope
            .trait_ids_with_method_named(name);
        if self.local_and_witness_traits_by_method.is_none() {
            self.local_and_witness_traits_by_method = Some(std::sync::Arc::new(
                self.index_local_and_witness_trait_methods(),
            ));
        }
        trait_ids.extend(
            self.local_and_witness_traits_by_method
                .as_ref()
                .and_then(|index| index.get(name))
                .into_iter()
                .flatten()
                .copied(),
        );
        trait_ids.sort_unstable();
        trait_ids.dedup();
        self.traits_by_method_name.insert(*name, trait_ids.clone());
        trait_ids
    }

    fn index_local_and_witness_trait_methods(&mut self) -> SymbolMap<Vec<GlobalDefId>> {
        let mut index: SymbolMap<Vec<GlobalDefId>> = SymbolMap::default();
        for (def_id, signature) in self.signatures.traits.iter() {
            let trait_id = self.global_def_id(*def_id);
            for method in &signature.methods {
                index.entry(method.name).or_default().push(trait_id);
            }
        }
        let extensions = self.extensions.methods();
        // A witness can make a trait available even when its declaration
        // is outside the program's signature lookup scope.
        let mut visible_impl_trait_ids = self
            .program_trait_impls
            .iter()
            .filter(|implementation| {
                extensions.has_trait_witness_impl(implementation.module_id, implementation.impl_id)
            })
            .filter_map(|implementation| match implementation.trait_id {
                TraitId::Source(trait_id) if trait_id.module_id != self.defs.module_id => {
                    Some(trait_id)
                }
                TraitId::Source(_) => None,
                TraitId::Builtin(_) => None,
            })
            .collect::<Vec<_>>();
        visible_impl_trait_ids.sort_unstable();
        visible_impl_trait_ids.dedup();
        for trait_id in visible_impl_trait_ids {
            if let Some(signature) = self.resolved_trait_signature(trait_id) {
                for method in signature.methods {
                    index.entry(method.name).or_default().push(trait_id);
                }
            }
        }
        index
    }

    pub(in crate::calls::methods) fn dynamic_trait_method_candidates_for_receiver(
        &mut self,
        receiver_ty: InternedTyId,
        name: &SymbolId,
    ) -> Vec<DynamicTraitMethodCandidate> {
        let receiver_ty = self.normalization.normalize(receiver_ty);
        let Some(TyKind::TraitObject {
            trait_id,
            trait_args,
            trait_const_args,
            associated_type_bindings,
            ..
        }) = self.interner.get(receiver_ty).cloned()
        else {
            return Vec::new();
        };
        if !self.is_object_safe_trait_object(
            Span::new(0, 0),
            trait_id,
            &trait_args,
            &trait_const_args,
            &associated_type_bindings,
        ) {
            return Vec::new();
        }
        let associated_type_bindings = self.trait_object_bindings_with_supertraits(
            trait_id,
            &trait_args,
            &trait_const_args,
            &associated_type_bindings,
        );
        let mut candidates = Vec::new();
        let mut next_slot = 0;
        let mut visiting = Vec::new();
        let mut expanded = Vec::new();
        self.push_dynamic_trait_method_candidates(
            &mut DynamicTraitMethodSearch {
                candidates: &mut candidates,
                object_ty: receiver_ty,
                associated_type_bindings,
                name,
                next_slot: &mut next_slot,
                visiting: &mut visiting,
                expanded: &mut expanded,
            },
            trait_id,
            trait_args,
            trait_const_args,
        );
        candidates
    }

    fn push_dynamic_trait_method_candidates(
        &mut self,
        search: &mut DynamicTraitMethodSearch<'_>,
        trait_id: TraitId,
        trait_args: Vec<InternedTyId>,
        trait_const_args: Vec<ConstGenericArg>,
    ) {
        let visit_key = DynamicTraitInstanceKey {
            trait_id,
            trait_args: trait_args.clone(),
            trait_const_args: trait_const_args.clone(),
        };
        if search
            .visiting
            .iter()
            .any(|active| self.dynamic_trait_instance_keys_equivalent(active, &visit_key))
        {
            return;
        }
        if search
            .expanded
            .iter()
            .any(|expanded| self.dynamic_trait_instance_keys_equivalent(expanded, &visit_key))
        {
            return;
        }
        search.visiting.push(visit_key);
        search.expanded.push(DynamicTraitInstanceKey {
            trait_id,
            trait_args: trait_args.clone(),
            trait_const_args: trait_const_args.clone(),
        });
        let TraitId::Source(source_trait_id) = trait_id else {
            search.visiting.pop();
            return;
        };
        let Some(trait_signature) = self.resolved_trait_signature(source_trait_id) else {
            search.visiting.pop();
            return;
        };
        for method in &trait_signature.methods {
            let slot = *search.next_slot;
            *search.next_slot += 1;
            if &method.name != search.name {
                continue;
            }
            search.candidates.push(DynamicTraitMethodCandidate {
                object_ty: search.object_ty,
                trait_id,
                method_id: GlobalDefId {
                    module_id: source_trait_id.module_id,
                    def_id: method.def_id,
                },
                trait_generics: trait_signature.generics.clone(),
                trait_args: trait_args.clone(),
                trait_const_args: trait_const_args.clone(),
                associated_type_bindings: search.associated_type_bindings.clone(),
                signature: method.signature.clone(),
                slot,
            });
        }
        let (substitutions, const_substitutions) = self.generic_substitutions_and_consts_for_def(
            source_trait_id,
            &trait_args,
            &trait_const_args,
        );
        for supertrait in &trait_signature.supertraits {
            let supertrait = self.substitute_generics_and_consts(
                supertrait.ty,
                &substitutions,
                &const_substitutions,
            );
            let Some(TyKind::Nominal {
                def_id: supertrait_id,
                args: supertrait_args,
                const_args: supertrait_const_args,
            }) = self
                .interner
                .get(self.normalization.normalize(supertrait))
                .cloned()
            else {
                continue;
            };
            self.push_dynamic_trait_method_candidates(
                search,
                TraitId::Source(supertrait_id),
                supertrait_args,
                supertrait_const_args,
            );
        }
        search.visiting.pop();
    }

    pub(in crate::calls::methods) fn trait_object_self_ty(
        &mut self,
        object_ty: InternedTyId,
    ) -> InternedTyId {
        let object_ty = self.normalization.normalize(object_ty);
        let Some(TyKind::TraitObject { is_readonly, .. }) = self.interner.get(object_ty).cloned()
        else {
            return object_ty;
        };
        self.interner.intern(TyKind::Pointer {
            is_readonly,
            elem: object_ty,
        })
    }

    fn push_trait_method_candidates(
        &mut self,
        candidates: &mut Vec<TraitMethodCandidate>,
        source: TraitMethodCandidateSource<'_>,
    ) {
        let TraitMethodCandidateSource {
            trait_id,
            trait_args,
            trait_const_args,
            self_ty,
            name,
            signature: trait_signature,
            is_assumed,
        } = source;
        for method in &trait_signature.methods {
            if &method.name == name {
                let method_id = GlobalDefId {
                    module_id: trait_id.module_id,
                    def_id: method.def_id,
                };
                if candidates.iter().any(|candidate| {
                    candidate.trait_id == trait_id
                        && candidate.method_id == method_id
                        && self.types_equivalent_without_projection_resolution(
                            candidate.self_ty,
                            self_ty,
                        )
                        && candidate.trait_args.len() == trait_args.len()
                        && self.const_generic_arg_slices_match(
                            &candidate.trait_const_args,
                            &trait_const_args,
                        )
                        && candidate
                            .trait_args
                            .iter()
                            .zip(&trait_args)
                            .all(|(left, right)| {
                                self.types_equivalent_without_projection_resolution(*left, *right)
                            })
                }) {
                    continue;
                }
                candidates.push(TraitMethodCandidate {
                    trait_id,
                    trait_method_id: method_id,
                    method_id,
                    self_ty,
                    trait_generics: trait_signature.generics.clone(),
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                    signature: method.signature.clone(),
                    has_default: method.has_default,
                    is_assumed,
                });
            }
        }
        let (substitutions, const_substitutions) =
            self.generic_substitutions_and_consts_for_def(trait_id, &trait_args, &trait_const_args);
        for supertrait in &trait_signature.supertraits {
            let supertrait = self.substitute_generics_and_consts(
                supertrait.ty,
                &substitutions,
                &const_substitutions,
            );
            let Some(TyKind::Nominal {
                def_id: supertrait_id,
                args: supertrait_args,
                const_args: supertrait_const_args,
            }) = self
                .interner
                .get(self.normalization.normalize(supertrait))
                .cloned()
            else {
                continue;
            };
            let Some(supertrait_signature) = self.resolved_trait_signature(supertrait_id) else {
                continue;
            };
            self.push_trait_method_candidates(
                candidates,
                TraitMethodCandidateSource {
                    trait_id: supertrait_id,
                    trait_args: supertrait_args,
                    trait_const_args: supertrait_const_args,
                    self_ty,
                    name,
                    signature: &supertrait_signature,
                    is_assumed,
                },
            );
        }
    }

    pub(crate) fn trait_receiver_self_ty(
        &mut self,
        receiver_ty: InternedTyId,
    ) -> Option<InternedTyId> {
        let receiver_ty = self.normalization.normalize(receiver_ty);
        match self.interner.get(receiver_ty).cloned() {
            Some(TyKind::TraitObject { .. }) => None,
            Some(TyKind::Pointer { elem, .. }) => {
                let elem = self.normalization.normalize(elem);
                if matches!(self.interner.get(elem), Some(TyKind::TraitObject { .. })) {
                    None
                } else {
                    Some(elem)
                }
            }
            Some(TyKind::Slice { elem, .. }) => {
                Some(self.interner.intern(TyKind::SlicePointee { elem }))
            }
            _ => Some(receiver_ty),
        }
    }

    pub(in crate::calls) fn single_method_candidate(
        &mut self,
        span: Span,
        name: &SymbolId,
        candidates: &[MethodCandidate],
    ) -> Option<MethodCandidate> {
        let mut selected = None;
        let mut count = 0;
        for candidate in candidates {
            if candidates.iter().any(|other| {
                other.method.def_id != candidate.method.def_id
                    && self.method_candidate_more_specific(other, candidate)
            }) {
                continue;
            }
            selected = Some(candidate.clone());
            count += 1;
            if count <= 1 {
                continue;
            }
            let name = self.symbol_name(*name);
            let receiver_ty = selected
                .as_ref()
                .map(|candidate| candidate.self_ty)
                .unwrap_or_else(|| self.error());
            self.report_method_candidates(
                span,
                format!("ambiguous method `{name}`"),
                "more than one candidate is equally specific for this receiver",
                "make the receiver type or argument types more specific, or use an explicit method/type qualification",
                receiver_ty,
                candidates,
            );
            return None;
        }
        selected
    }

    fn method_candidate_more_specific(
        &mut self,
        specific: &MethodCandidate,
        general: &MethodCandidate,
    ) -> bool {
        if !self.pattern_subsumes(general.target_ty, specific.target_ty) {
            return false;
        }
        let mut any_strict = self.strictly_more_specific(specific.target_ty, general.target_ty);
        let Some(specific_signature) = self
            .resolved_function_signature(specific.method.def_id)
            .map(|resolved| resolved.signature)
        else {
            return any_strict;
        };
        let Some(general_signature) = self
            .resolved_function_signature(general.method.def_id)
            .map(|resolved| resolved.signature)
        else {
            return any_strict;
        };
        let specific_params = self.method_candidate_param_types(specific, &specific_signature);
        let general_params = self.method_candidate_param_types(general, &general_signature);
        if specific_params.len() != general_params.len() {
            return any_strict;
        }
        for (specific_param, general_param) in specific_params.iter().zip(&general_params) {
            if !self.pattern_subsumes(*general_param, *specific_param) {
                return false;
            }
            if self.strictly_more_specific(*specific_param, *general_param) {
                any_strict = true;
            }
        }
        any_strict
    }

    pub(in crate::calls) fn method_candidate_param_types(
        &mut self,
        candidate: &MethodCandidate,
        signature: &FunctionSignature,
    ) -> Vec<InternedTyId> {
        signature
            .params
            .iter()
            .skip(usize::from(
                signature
                    .params
                    .first()
                    .is_some_and(|param| param.receiver.is_some()),
            ))
            .map(|param| {
                self.substitute_generics_and_consts_with_self(
                    param.ty,
                    &candidate.target_substitutions,
                    &candidate.target_const_substitutions,
                    candidate.self_ty,
                )
            })
            .collect()
    }

    /// Renders a bounded, source-facing method signature for candidate
    /// diagnostics. This deliberately uses canonical type names rather than
    /// definition ids or debug representations, and never performs another
    /// candidate search.
    pub(in crate::calls) fn method_candidate_signature(
        &mut self,
        candidate: &MethodCandidate,
    ) -> Option<String> {
        let signature = self
            .resolved_function_signature(candidate.method.def_id)
            .map(|resolved| resolved.signature)?;
        let params = self.method_candidate_param_types(candidate, &signature);
        let params = params
            .iter()
            .map(|param| self.ty_name(*param))
            .collect::<Vec<_>>()
            .join(", ");
        let generics = if signature.generic_params.is_empty() {
            String::new()
        } else {
            let names = signature
                .generic_params
                .iter()
                .map(|param| self.symbol_name(param.name))
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{names}]")
        };
        let return_type = self.substitute_generics_and_consts_with_self(
            signature.return_type,
            &candidate.target_substitutions,
            &candidate.target_const_substitutions,
            candidate.self_ty,
        );
        Some(format!(
            "{}{}({}) -> {}",
            self.symbol_name(candidate.method.name),
            generics,
            params,
            self.ty_name(return_type)
        ))
    }

    pub(in crate::calls::methods) fn viable_method_candidates(
        &mut self,
        call: &MethodCall<'_>,
        candidates: &[MethodCandidate],
    ) -> Vec<MethodCandidate> {
        let viable = candidates
            .iter()
            .filter(|candidate| self.method_candidate_matches_call(call, candidate))
            .cloned()
            .collect::<Vec<_>>();
        // A lone candidate still owns the detailed type/arity diagnostic.
        // Multiple rejected overloads have no honest single expected type.
        if viable.is_empty() && candidates.len() == 1 {
            candidates.to_vec()
        } else {
            viable
        }
    }

    fn method_candidate_matches_call(
        &self,
        call: &MethodCall<'_>,
        candidate: &MethodCandidate,
    ) -> bool {
        let mut probe = self.clone_for_type_compare();
        probe.local_types = self.local_types.clone();
        probe.global_types = self.global_types.clone();
        probe.const_types = self.const_types.clone();
        // Rejected overloads are speculative and must not schedule providers
        // or publish semantic facts through the shared checker state.
        probe.unowned_provider_demands =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashSet::new()));
        probe.provider_demands_by_function =
            std::rc::Rc::new(std::cell::RefCell::new(std::collections::HashMap::new()));
        probe.method_candidate_matches_call_inner(call, candidate) && probe.diagnostics.is_empty()
    }

    fn method_candidate_matches_call_inner(
        &mut self,
        call: &MethodCall<'_>,
        candidate: &MethodCandidate,
    ) -> bool {
        let Some(signature) = self
            .resolved_function_signature(candidate.method.def_id)
            .map(|resolved| resolved.signature)
        else {
            return false;
        };
        let Some((method_args, method_const_args)) =
            self.lowered_method_type_args(call.span, call.type_args, &signature.generic_params)
        else {
            return false;
        };
        let Some((mut substitutions, mut const_substitutions)) = self.method_generic_substitutions(
            MethodGenericContext {
                span: call.span,
                self_ty: candidate.self_ty,
                target_substitutions: &candidate.target_substitutions,
                target_const_substitutions: &candidate.target_const_substitutions,
                method_args: call.type_args,
                lowered_method_args: &method_args,
                lowered_method_const_args: &method_const_args,
                expected: call.expected,
            },
            &signature,
        ) else {
            return false;
        };
        let mut params = self.method_candidate_param_types(candidate, &signature);
        if call.type_args.is_none() {
            if !self.infer_extension_method_generics(
                call.span,
                candidate,
                &signature,
                ExtensionCallArgs::Inferred {
                    args: call.args,
                    params: &params,
                },
                &mut substitutions,
                &mut const_substitutions,
            ) {
                return false;
            }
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
        } else {
            self.infer_extension_method_generics(
                call.span,
                candidate,
                &signature,
                ExtensionCallArgs::Written,
                &mut substitutions,
                &mut const_substitutions,
            );
        }
        self.check_where_predicates_hold(
            &signature.where_predicates,
            &substitutions,
            &candidate.target_const_substitutions,
            call.span,
        );
        self.check_where_predicates_hold(
            &candidate.method.where_predicates,
            &substitutions,
            &candidate.target_const_substitutions,
            call.span,
        );
        let callable_params = self.method_candidate_param_types(candidate, &signature);
        let mut callable_substitutions = candidate.target_substitutions.clone();
        callable_substitutions.extend(substitutions);
        let mut callable_const_substitutions = candidate.target_const_substitutions.clone();
        callable_const_substitutions.extend(const_substitutions);
        let callable_bounds = callable_params
            .iter()
            .map(|param| {
                self.callable_bound_for_generic_parameter_with_self(
                    *param,
                    &signature.where_predicates,
                    &callable_substitutions,
                    &callable_const_substitutions,
                    Some(candidate.self_ty),
                )
                .or_else(|| {
                    self.callable_bound_for_generic_parameter_with_self(
                        *param,
                        &candidate.method.where_predicates,
                        &callable_substitutions,
                        &callable_const_substitutions,
                        Some(candidate.self_ty),
                    )
                })
                .map(|(params, return_type)| {
                    self.interner.intern(TyKind::CallablePointee {
                        params,
                        return_type,
                    })
                })
            })
            .collect::<Vec<_>>();
        self.check_direct_call_args_with_callable_bounds(
            call.span,
            CallTarget::method(candidate.method.def_id),
            call.args,
            &params,
            &callable_bounds,
            false,
        );
        true
    }

    /// Infers the generic parameters of a call of an extension method: from
    /// its arguments when the call writes no generic arguments, then from
    /// the where predicates of the method and its `extend` block, which can
    /// determine a parameter no argument mentions. Only then does every
    /// inferable parameter need a substitution; returns whether it has one,
    /// reporting each that does not.
    pub(in crate::calls::methods) fn infer_extension_method_generics(
        &mut self,
        span: Span,
        candidate: &MethodCandidate,
        signature: &FunctionSignature,
        args: ExtensionCallArgs<'_>,
        substitutions: &mut SymbolMap<InternedTyId>,
        const_substitutions: &mut SymbolMap<ConstGenericArg>,
    ) -> bool {
        let inferable = match args {
            ExtensionCallArgs::Inferred { args, params } => {
                let inferable = self.extension_method_inferable_generics(candidate, signature);
                self.profile_stage("body_check.profile.method.infer_args", |this| {
                    this.infer_method_generics_from_args(
                        args,
                        params,
                        substitutions,
                        &inferable,
                        &signature.where_predicates,
                        const_substitutions,
                    );
                });
                Some(inferable)
            }
            ExtensionCallArgs::Written => None,
        };
        self.profile_stage("body_check.profile.method.infer_where", |this| {
            this.infer_method_generics_from_where_predicates(
                signature,
                &candidate.method.where_predicates,
                substitutions,
            );
        });
        inferable.is_none_or(|inferable| {
            self.inferable_generics_are_complete(
                span,
                &inferable,
                substitutions,
                const_substitutions,
            )
        })
    }

    /// The generic parameters a call of an extension method infers when it
    /// writes no generic arguments: those of its `extend` block that the
    /// receiver's type leaves open, then the method's own.
    pub(in crate::calls::methods) fn extension_method_inferable_generics(
        &self,
        candidate: &MethodCandidate,
        signature: &FunctionSignature,
    ) -> InferableGenerics {
        let mut generics = InferableGenerics::of(&signature.generic_params);
        let declared_by_method = |name: &SymbolId| {
            signature
                .generic_params
                .iter()
                .any(|param| param.name == *name)
        };
        let method = &candidate.method;
        for name in &method.effective_generics {
            if declared_by_method(name) {
                continue;
            }
            if method.effective_const_generics.contains(name) {
                if !candidate.target_const_substitutions.contains_key(name) {
                    generics.consts.push(*name);
                }
            } else if !candidate.target_substitutions.contains_key(name) {
                generics.types.push(*name);
            }
        }
        generics
    }

    pub(in crate::calls::methods) fn lowered_method_type_args(
        &mut self,
        span: Span,
        type_args: Option<&[BracketArg]>,
        params: &[nia_item_signatures::GenericParamSignature],
    ) -> Option<(Vec<InternedTyId>, Vec<ConstGenericArg>)> {
        type_args
            .map(|args| {
                if args.len() != params.len() {
                    let expected = params.len();
                    let actual = args.len();
                    let summary = format!(
                        "generic argument count mismatch for method: expected {expected}, got {actual}"
                    );
                    let action = if actual < expected {
                        "add the missing type or const arguments to match the method signature"
                    } else {
                        "remove the extra type or const arguments to match the method signature"
                    };
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::TYPE_CHECK, summary.clone())
                            .primary(span, summary)
                            .note(format!(
                                "the method declares {expected} generic parameter(s), but this call supplies {actual}"
                            ))
                            .help(action)
                            .finish(),
                    );
                    return None;
                }
                self.lower_call_bracket_args_for_generic_params(span, params, args)
                    .map(|lowered| (lowered.type_args, lowered.const_args))
            })
            .unwrap_or(Some((Vec::new(), Vec::new())))
    }

    pub(in crate::calls::methods) fn method_generic_substitutions(
        &mut self,
        context: MethodGenericContext<'_>,
        signature: &FunctionSignature,
    ) -> Option<(SymbolMap<InternedTyId>, SymbolMap<ConstGenericArg>)> {
        let mut substitutions = context.target_substitutions.clone();
        let mut const_substitutions = context.target_const_substitutions.clone();
        let method_arg_count = context.lowered_method_args.len();
        let const_arg_count = context.lowered_method_const_args.len();
        let has_inferred_args = context.method_args.is_some_and(|args| {
            args.iter().any(|arg| {
                matches!(
                    arg.ty.as_ref().map(|ty| &ty.kind),
                    Some(nia_ast::TypeKind::Infer)
                )
            })
        });
        if context.method_args.is_some()
            && !has_inferred_args
            && signature.generic_params.len() != method_arg_count + const_arg_count
        {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::TYPE_CHECK,
                context.span,
                format!(
                    "generic argument count mismatch for method: expected {}, got {}",
                    signature.generic_params.len(),
                    method_arg_count + const_arg_count
                ),
            ));
            return None;
        }
        if context.method_args.is_some() {
            let mut type_args = context.lowered_method_args.iter().copied();
            let mut const_args = context.lowered_method_const_args.iter().cloned();
            for (param, arg) in signature
                .generic_params
                .iter()
                .zip(context.method_args.into_iter().flatten())
            {
                if matches!(
                    arg.ty.as_ref().map(|ty| &ty.kind),
                    Some(nia_ast::TypeKind::Infer)
                ) {
                    continue;
                }
                match param.kind {
                    nia_item_signatures::GenericParamSignatureKind::Type => {
                        if let Some(ty) = type_args.next() {
                            substitutions.insert(param.name, ty);
                        }
                    }
                    nia_item_signatures::GenericParamSignatureKind::Const { .. } => {
                        if let Some(value) = const_args.next() {
                            const_substitutions.insert(param.name, value);
                        }
                    }
                }
            }
        } else if let Some(expected) = context.expected {
            let return_type = self.substitute_generics_and_consts_with_self(
                signature.return_type,
                &substitutions,
                context.target_const_substitutions,
                context.self_ty,
            );
            self.infer_generics_from_type(return_type, expected, &mut substitutions, context.span);
        }
        Some((substitutions, const_substitutions))
    }

    pub(in crate::calls) fn extension_target_instance_args(
        &mut self,
        method_id: GlobalDefId,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> (Vec<InternedTyId>, Vec<ConstGenericArg>) {
        let Some(lookup) = self
            .extension_method_lookup_for_id(method_id)
            .cloned()
            .or_else(|| {
                self.ensure_extension_method_lookup_for_id(method_id)
                    .cloned()
            })
        else {
            return (Vec::new(), Vec::new());
        };
        let type_args = lookup
            .effective_generics
            .iter()
            .filter_map(|generic| substitutions.get(generic).copied())
            .collect();
        let const_args = lookup
            .effective_const_generics
            .iter()
            .filter_map(|generic| const_substitutions.get(generic).cloned())
            .collect();
        (type_args, const_args)
    }

    pub(in crate::calls::methods) fn infer_method_generics_from_args(
        &mut self,
        args: &[Expr],
        params: &[InternedTyId],
        substitutions: &mut SymbolMap<InternedTyId>,
        generics: &crate::calls::generic_args::InferableGenerics,
        where_predicates: &[nia_defs::WherePredicateSignature],
        const_substitutions: &mut SymbolMap<nia_ty::ConstGenericArg>,
    ) {
        // Publish each structurally valid argument's substitutions before
        // checking the next closure, as the ordinary function-call path does.
        for (index, arg) in args.iter().enumerate() {
            let param = params.get(index).copied();
            let callable_pattern = param.and_then(|param| {
                self.static_callable_bound_from_predicates(
                    param,
                    where_predicates,
                    substitutions,
                    const_substitutions,
                )
            });
            let callable_pattern = callable_pattern.map(|(params, return_type)| {
                self.interner.intern(TyKind::CallablePointee {
                    params,
                    return_type,
                })
            });
            let mut inferred_from_closure = callable_pattern.is_some_and(|pattern| {
                self.infer_generics_from_closure_signature(pattern, arg, substitutions, arg.span)
            }) || param.is_some_and(|param| {
                self.infer_generics_from_closure_signature(param, arg, substitutions, arg.span)
            });
            let closure_pattern = callable_pattern.or_else(|| {
                param.map(|param| {
                    self.substitute_generics_and_consts(param, substitutions, const_substitutions)
                })
            });
            let closure_params_ready = closure_pattern.is_some_and(|pattern| {
                self.seed_closure_params_from_callable_pattern(pattern, arg)
            });
            if closure_params_ready && let Some(pattern) = closure_pattern {
                inferred_from_closure |= self.infer_generics_from_closure_signature(
                    pattern,
                    arg,
                    substitutions,
                    arg.span,
                );
            }
            let callable_pattern = param
                .and_then(|param| {
                    self.static_callable_bound_from_predicates(
                        param,
                        where_predicates,
                        substitutions,
                        const_substitutions,
                    )
                })
                .map(|(params, return_type)| {
                    self.interner.intern(TyKind::CallablePointee {
                        params,
                        return_type,
                    })
                });
            let substituted_param = param.map(|param| {
                self.substitute_generics_and_consts(param, substitutions, const_substitutions)
            });
            let expected = self.generic_argument_expected(
                substituted_param,
                callable_pattern.filter(|_| matches!(arg.kind, ExprKind::Closure { .. })),
                generics,
                substitutions,
                const_substitutions,
            );
            let actual = if let Some(expected) = expected {
                self.check_expr_with_expected(arg, Some(expected))
            } else if inferred_from_closure && !closure_params_ready {
                continue;
            } else {
                self.check_expr(arg)
            };
            let inference_actual =
                self.generic_argument_inference_type(param.unwrap_or(actual), arg, actual);
            if let Some(param) = param
                && (self.inferred_closure_signature(arg).is_none()
                    || self.generic_pattern_accepts_type_shape(param, inference_actual))
            {
                if let Some(callable_pattern) = callable_pattern {
                    self.infer_generics_from_static_callable_shape(
                        callable_pattern,
                        inference_actual,
                        substitutions,
                        arg.span,
                    );
                }
                self.infer_generics_from_type(param, inference_actual, substitutions, arg.span);
                if self.generic_pattern_accepts_type_shape(param, inference_actual) {
                    let mut staged = const_substitutions.clone();
                    self.infer_const_generics_from_type(
                        param,
                        inference_actual,
                        &mut staged,
                        arg.span,
                    );
                    *const_substitutions = staged;
                }
            }
        }
    }

    pub(in crate::calls::methods) fn infer_method_generics_from_where_predicates(
        &mut self,
        signature: &FunctionSignature,
        extension_where_predicates: &[nia_defs::WherePredicateSignature],
        substitutions: &mut SymbolMap<InternedTyId>,
    ) {
        let mut changed = true;
        while changed {
            changed = false;
            for (predicate, bound) in signature
                .where_predicates
                .iter()
                .chain(extension_where_predicates)
                .flat_map(|predicate| predicate.bounds.iter().map(move |bound| (predicate, bound)))
            {
                let candidates =
                    self.infer_where_bound_candidates(predicate.ty, bound, substitutions);
                let Some(candidate) = self.single_where_candidate(&candidates) else {
                    continue;
                };
                for (generic, ty) in candidate {
                    if !substitutions.contains_key(generic) {
                        substitutions.insert(*generic, *ty);
                        changed = true;
                    }
                }
            }
        }
    }

    pub(in crate::calls) fn single_where_candidate<'b>(
        &mut self,
        candidates: &'b [SymbolMap<InternedTyId>],
    ) -> Option<&'b SymbolMap<InternedTyId>> {
        let first = candidates.first()?;
        if candidates.iter().skip(1).any(|candidate| {
            candidate.len() != first.len()
                || candidate.iter().any(|(name, ty)| {
                    first
                        .get(name)
                        .is_none_or(|first_ty| !self.types_match(*first_ty, *ty))
                })
        }) {
            return None;
        }
        Some(first)
    }

    fn reject_readonly_receiver(&mut self, receiver: &Expr) {
        self.diagnostics.push(Diagnostic::user_error_at(
            codes::TYPE_CHECK,
            receiver.span,
            "receiver cannot be matched through read-only `&T`",
        ));
    }

    pub(in crate::calls::methods) fn check_receiver_match(
        &mut self,
        receiver: &Expr,
        actual_receiver_ty: InternedTyId,
        receiver_kind: ReceiverKind,
    ) {
        if receiver_kind == ReceiverKind::Ref {
            // A nominal value reached through pointers is read-only if any of
            // them is; the receiver value's own kind decides the rest.
            let nominal_readonly = self
                .receiver_base_type(actual_receiver_ty)
                .is_some_and(|base| base.has_readonly_pointer);
            match self.receiver_access(actual_receiver_ty) {
                _ if nominal_readonly => self.reject_readonly_receiver(receiver),
                ReceiverAccess::ReadOnlyPointer => self.reject_readonly_receiver(receiver),
                ReceiverAccess::WritablePointer => {}
                ReceiverAccess::Place => self.check_reference_target(receiver, "receiver", false),
            }
        }
    }
}
