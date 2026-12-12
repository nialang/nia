use super::*;

fn type_kind_or_error(store: &nia_ty::TypeStore, ty: nia_ids::InternedTyId) -> TyKind {
    store.get(ty).cloned().unwrap_or(TyKind::Error)
}

fn active_execution_frames(frames: &[ConstCallFrame]) -> impl Iterator<Item = &ConstCallFrame> {
    // `module_id` marks a function-call boundary. Lexical scopes pushed above
    // it belong to that function; frames below it belong to callers and may
    // reuse the same module-local `LocalId` or generic symbol.
    let start = frames
        .iter()
        .rposition(|frame| frame.module_id.is_some())
        .unwrap_or(0);
    frames[start..].iter().rev()
}

fn merged_execution_substitutions(
    frames: &[ConstCallFrame],
) -> (SymbolMap<InternedTyId>, SymbolMap<ConstGenericArg>) {
    let mut type_substitutions = SymbolMap::default();
    let mut const_substitutions = SymbolMap::default();
    // Merge from the function boundary towards the innermost scope. This gives
    // a nearer frame precedence if scopes ever acquire their own substitutions.
    for frame in active_execution_frames(frames)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        type_substitutions.extend(frame.type_substitutions.clone());
        const_substitutions.extend(frame.const_substitutions.clone());
    }
    (type_substitutions, const_substitutions)
}

pub(super) enum ModuleDefs<'a> {
    Borrowed(&'a DefCollection),
    Shared(std::sync::Arc<DefCollection>),
}

impl ModuleDefs<'_> {
    pub(super) fn as_ref(&self) -> &DefCollection {
        match self {
            ModuleDefs::Borrowed(defs) => defs,
            ModuleDefs::Shared(defs) => defs,
        }
    }
}

pub(super) enum ModuleSignatures<'a> {
    Borrowed(&'a ItemSignatures),
    Shared(std::sync::Arc<ItemSignatures>),
}

pub(super) enum ModuleNormalization<'a> {
    Borrowed(&'a nia_type_normalize::TypeNormalization),
    Shared(std::sync::Arc<nia_type_normalize::TypeNormalization>),
}

impl ModuleNormalization<'_> {
    pub(super) fn as_ref(&self) -> &nia_type_normalize::TypeNormalization {
        match self {
            ModuleNormalization::Borrowed(normalization) => normalization,
            ModuleNormalization::Shared(normalization) => normalization,
        }
    }
}

impl ModuleSignatures<'_> {
    pub(super) fn as_ref(&self) -> &ItemSignatures {
        match self {
            ModuleSignatures::Borrowed(signatures) => signatures,
            ModuleSignatures::Shared(signatures) => signatures,
        }
    }
}

impl Analyzer<'_> {
    pub(super) fn resolved_const_associated_target_type(
        &mut self,
        target: &ResolvedConstAssociatedTarget,
        span: Span,
    ) -> Option<InternedTyId> {
        let module_id = self.current_execution_module_id();
        match target {
            ResolvedConstAssociatedTarget::Type(target) => {
                let target_ty = self.substitute_ty_generics(target.ty());
                self.type_for_module_or_none(target_ty, module_id)
            }
            ResolvedConstAssociatedTarget::Nominal { def_id, args } => {
                let signatures = self.signatures_for_module(def_id.module_id)?;
                let generic_params = match self.def_kind_of(*def_id)? {
                    DefKind::Struct => signatures
                        .as_ref()
                        .structs
                        .get(&def_id.def_id)?
                        .generic_params
                        .clone(),
                    DefKind::Union => signatures
                        .as_ref()
                        .unions
                        .get(&def_id.def_id)?
                        .generic_params
                        .clone(),
                    DefKind::Enum => signatures
                        .as_ref()
                        .enums
                        .get(&def_id.def_id)?
                        .generic_params
                        .clone(),
                    DefKind::TypeAlias => signatures
                        .as_ref()
                        .type_aliases
                        .get(&def_id.def_id)?
                        .generic_params
                        .clone(),
                    _ => return None,
                };
                let (type_args, const_args) = self.resolve_const_aggregate_generic_args(
                    span,
                    def_id.module_id,
                    &generic_params,
                    args,
                )?;
                Some(self.type_context(module_id).intern(TyKind::Nominal {
                    def_id: *def_id,
                    args: type_args,
                    const_args,
                }))
            }
        }
    }

    pub(super) fn with_execution_module<T>(
        &mut self,
        module_id: ModuleId,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        // Some queries inspect a foreign initializer without creating a call
        // frame. The override selects that module's signatures, normalization,
        // source path, and type context for precisely the duration of `f`.
        self.execution_module_overrides
            .push((self.call_locals.len(), module_id));
        let diagnostic_start = self.diagnostics.len();
        let result = f(self);
        // What was found checking the foreign code is located in its file.
        if module_id != self.input.defs.module_id
            && let Some(path) = self.current_execution_source_path()
        {
            self.diagnostics
                .locate_unlocated_since(diagnostic_start, path.as_str());
        }
        self.execution_module_overrides.pop();
        result
    }

    pub(super) fn explicit_type_for_key(&mut self, key: ConstKey) -> Option<InternedTyId> {
        match key {
            ConstKey::Global(global_id) => {
                if global_id.module_id != self.input.defs.module_id
                    && let Some(signatures) = self.input.program.value_signatures
                    && let Some(signatures) = signatures(global_id.module_id)
                {
                    return signatures.consts.get(&global_id.def_id)?.explicit_type;
                }
                let signatures = self.signatures_for_module(global_id.module_id)?;
                signatures
                    .as_ref()
                    .consts
                    .get(&global_id.def_id)?
                    .explicit_type
            }
            ConstKey::Local(local_id) => self.find_local_binding_type(local_id),
        }
    }

    pub(super) fn find_local_binding_type(&mut self, local_id: LocalId) -> Option<InternedTyId> {
        // Local ids are allocated per module, while a const call can execute a
        // function from any module. Once a function frame is active, searching
        // unrelated module functions can re-enter type inference through a
        // different match target (and can bind a payload local to the wrong
        // function). Restrict the fallback to the active function body.
        if let Some(function_id) = self.current_execution_function_id() {
            let body = self.const_function_body(function_id)?.body().clone();
            return self.find_local_binding_type_in_resolved_block(&body, local_id);
        }
        // A const binding's only explicit type is its declared one. Searching
        // initializers would type an untyped binding from its own uses, such
        // as the scrutinee of a `match` that binds pattern locals.
        if let Some(initializer) = self.input.module.local_initializers().get(&local_id) {
            return initializer.explicit_type();
        }
        if self.input.module.failed_locals().contains(&local_id) {
            return None;
        }
        let global_initializers = self
            .input
            .module
            .global_initializers()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for expr in &global_initializers {
            if let Some(ty) = self.find_local_binding_type_in_resolved_expr(expr, local_id) {
                return Some(ty);
            }
        }
        let local_initializers = self
            .input
            .module
            .local_initializers()
            .values()
            .map(|initializer| initializer.value().clone())
            .collect::<Vec<_>>();
        for expr in &local_initializers {
            if let Some(ty) = self.find_local_binding_type_in_resolved_expr(expr, local_id) {
                return Some(ty);
            }
        }
        None
    }

    pub(super) fn find_local_binding_type_in_resolved_block(
        &mut self,
        block: &ResolvedConstBlock,
        local_id: LocalId,
    ) -> Option<InternedTyId> {
        for stmt in block.stmts() {
            match stmt.kind() {
                ResolvedConstStmtKind::Binding(binding) if binding.local_id() == local_id => {
                    return binding.explicit_type();
                }
                ResolvedConstStmtKind::PatternBinding(binding) => {
                    if let Some(target_ty) = binding.explicit_type()
                        && let Some(ty) = self.resolved_pattern_binding_type(
                            binding.pattern(),
                            target_ty,
                            local_id,
                        )
                    {
                        return Some(ty);
                    }
                }
                ResolvedConstStmtKind::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    if let Some(ty) =
                        self.find_local_binding_type_in_resolved_block(then_branch, local_id)
                    {
                        return Some(ty);
                    }
                    if let Some(else_branch) = else_branch
                        && let Some(ty) =
                            self.find_local_binding_type_in_resolved_block(else_branch, local_id)
                    {
                        return Some(ty);
                    }
                }
                ResolvedConstStmtKind::ForIn(for_in) => {
                    if let Some(ty) =
                        self.find_local_binding_type_in_resolved_block(for_in.body(), local_id)
                    {
                        return Some(ty);
                    }
                }
                ResolvedConstStmtKind::While { body, .. }
                | ResolvedConstStmtKind::Loop { body } => {
                    if let Some(ty) = self.find_local_binding_type_in_resolved_block(body, local_id)
                    {
                        return Some(ty);
                    }
                }
                ResolvedConstStmtKind::Expr(expr) | ResolvedConstStmtKind::Return(Some(expr)) => {
                    if let Some(ty) = self.find_local_binding_type_in_resolved_expr(expr, local_id)
                    {
                        return Some(ty);
                    }
                }
                ResolvedConstStmtKind::Binding(_)
                | ResolvedConstStmtKind::Return(None)
                | ResolvedConstStmtKind::Break
                | ResolvedConstStmtKind::Continue => {}
            }
        }
        block
            .tail()
            .and_then(|tail| self.find_local_binding_type_in_resolved_expr(tail, local_id))
    }

    pub(super) fn find_local_binding_type_in_resolved_expr(
        &mut self,
        expr: &ResolvedConstExpr,
        local_id: LocalId,
    ) -> Option<InternedTyId> {
        match expr.kind() {
            ResolvedConstExprKind::If {
                then_branch,
                else_branch,
                ..
            } => self
                .find_local_binding_type_in_resolved_block(then_branch, local_id)
                .or_else(|| {
                    else_branch.as_deref().and_then(|else_branch| {
                        self.find_local_binding_type_in_resolved_expr(else_branch, local_id)
                    })
                }),
            ResolvedConstExprKind::Match(matched) => {
                if let Some(ty) = self.find_resolved_pattern_local_type(matched, local_id) {
                    return Some(ty);
                }
                matched
                    .arms()
                    .iter()
                    .find_map(|arm| match arm.body().kind() {
                        ResolvedConstMatchArmBodyKind::Expr(expr) => {
                            self.find_local_binding_type_in_resolved_expr(expr, local_id)
                        }
                        ResolvedConstMatchArmBodyKind::Stmt(stmt) => match stmt.kind() {
                            ResolvedConstStmtKind::Binding(binding)
                                if binding.local_id() == local_id =>
                            {
                                binding.explicit_type()
                            }
                            ResolvedConstStmtKind::PatternBinding(binding) => {
                                binding.explicit_type().and_then(|target_ty| {
                                    self.resolved_pattern_binding_type(
                                        binding.pattern(),
                                        target_ty,
                                        local_id,
                                    )
                                })
                            }
                            ResolvedConstStmtKind::Expr(expr)
                            | ResolvedConstStmtKind::Return(Some(expr)) => {
                                self.find_local_binding_type_in_resolved_expr(expr, local_id)
                            }
                            _ => None,
                        },
                        ResolvedConstMatchArmBodyKind::Block(block) => {
                            self.find_local_binding_type_in_resolved_block(block, local_id)
                        }
                    })
            }
            ResolvedConstExprKind::Block(block) => {
                self.find_local_binding_type_in_resolved_block(block, local_id)
            }
            _ => None,
        }
    }

    pub(super) fn push_engine_error(&mut self, err: ConstError) {
        let origin = self
            .const_error_origin
            .as_ref()
            .filter(|(error, _)| error == &err);
        let source_path = origin.map(|(_, path)| path.clone());
        // An error that arose executing a function body belongs to it.
        let function = origin.and(self.const_error_function);
        let mut diagnostic = Diagnostic::user_error_at(codes::CONST, err.span, err.message);
        diagnostic.source_path = source_path.map(|path| path.as_str().to_owned());
        match function {
            Some(function_id) => self.diagnostics.push_for_function(diagnostic, function_id),
            None => self.diagnostics.push(diagnostic),
        }
    }

    pub(super) fn initializer_for_key(&self, key: ConstKey) -> Option<ResolvedConstExpr> {
        match key {
            ConstKey::Global(global_id) => self.global_initializer(global_id),
            ConstKey::Local(local_id) => self.local_initializer(local_id).cloned(),
        }
    }

    pub(super) fn global_initializer(&self, global_id: GlobalDefId) -> Option<ResolvedConstExpr> {
        if global_id.module_id == self.input.defs.module_id {
            self.input
                .module
                .global_initializers()
                .get(&global_id)
                .or_else(|| {
                    self.input
                        .module
                        .deferred_global_initializers()
                        .get(&global_id)
                })
                .cloned()
        } else if let Some(global_initializer) = self.input.program.global_initializer {
            if !self
                .program_global_initializers
                .borrow()
                .contains_key(&global_id)
            {
                let initializer = global_initializer(global_id);
                self.program_global_initializers
                    .borrow_mut()
                    .insert(global_id, initializer);
            }
            self.program_global_initializers
                .borrow()
                .get(&global_id)
                .cloned()
                .flatten()
        } else {
            let module = (self.input.program.module?)(global_id.module_id)?;
            module
                .global_initializers()
                .get(&global_id)
                .or_else(|| module.deferred_global_initializers().get(&global_id))
                .cloned()
        }
    }

    pub(super) fn global_defs(&self, module_id: ModuleId) -> Option<ModuleDefs<'_>> {
        if module_id == self.input.defs.module_id {
            Some(ModuleDefs::Borrowed(self.input.defs))
        } else {
            Some(ModuleDefs::Shared((self.input.program.defs?)(module_id)?))
        }
    }

    pub(super) fn local_initializer(&self, local_id: LocalId) -> Option<&ResolvedConstExpr> {
        self.input
            .module
            .local_initializers()
            .get(&local_id)
            .map(|initializer| initializer.value())
    }

    pub(super) fn call_local_value(&self, local_id: LocalId) -> Option<ConstValue> {
        nia_const_eval::ResolvedConstEnv::resolved_local_value(self, local_id).cloned()
    }

    pub(super) fn call_local_allocation(&self, local_id: LocalId) -> Option<ConstAllocationId> {
        self.active_execution_frames()
            .find_map(|frame| frame.allocation_ids.get(&local_id).copied())
    }

    pub(super) fn active_execution_frames(&self) -> impl Iterator<Item = &ConstCallFrame> {
        active_execution_frames(&self.call_locals)
    }

    /// Returns substitutions visible to the currently executing const function.
    ///
    /// Caller frames are deliberately excluded. Generic symbols and local ids
    /// are module-local identities, so allowing a caller substitution to leak
    /// across the nearest function boundary could rewrite an unrelated callee
    /// type that happens to carry the same symbol id.
    pub(super) fn current_execution_substitutions(
        &self,
    ) -> (SymbolMap<InternedTyId>, SymbolMap<ConstGenericArg>) {
        merged_execution_substitutions(&self.call_locals)
    }

    pub(super) fn def_kind_of(&self, global_id: GlobalDefId) -> Option<DefKind> {
        if let Some(kind) = self
            .global_defs(global_id.module_id)
            .and_then(|defs| defs.as_ref().defs.get(global_id.def_id).map(|def| def.kind))
        {
            return Some(kind);
        }
        // Foreign backend evaluation can receive a function signature without
        // the complete declaration collection. The signature map is still a
        // sound namespace witness for this query: only function definitions
        // are published there, so it is sufficient for direct const-call
        // resolution while preserving the normal DefCollection path when it
        // is available.
        self.function_signature(global_id)
            .map(|_| DefKind::Function)
    }

    /// The extension method `function_id` defines, with the trait it
    /// implements.
    pub(super) fn trait_impl_method(
        &self,
        function_id: GlobalDefId,
    ) -> Option<nia_defs::VisibleExtensionMethod> {
        let visible_extensions = (self.input.program.visible_extensions?)(function_id.module_id)?;
        visible_extensions.targets().iter().find_map(|target| {
            target
                .methods
                .iter()
                .find(|method| method.def_id == function_id)
                .cloned()
        })
    }

    pub(super) fn extension_method_target_ty(
        &self,
        function_id: GlobalDefId,
    ) -> Option<InternedTyId> {
        let visible_extensions = (self.input.program.visible_extensions?)(function_id.module_id)?;
        visible_extensions.targets().iter().find_map(|target| {
            target
                .methods
                .iter()
                .any(|method| method.def_id == function_id)
                .then_some(target.target_ty)
        })
    }

    pub(super) fn resolved_const_callee(
        &mut self,
        callee: &ResolvedConstExpr,
    ) -> ResolvedConstCalleeSelection {
        if let Some(ConstNameResolution::Global(global_id)) = callee.name_resolution()
            && self.def_kind_of(global_id) == Some(DefKind::Function)
        {
            return ResolvedConstCalleeSelection::Unique(ResolvedConstCallee {
                function_id: global_id,
                receiver: None,
                target_instantiation: ConstGenericInstantiation::default(),
            });
        }
        let (target_ty, name, receiver) = match callee.kind() {
            ResolvedConstExprKind::Method { receiver, name } => {
                let Some(target_ty) = self.resolved_const_arg_runtime_type(receiver, None) else {
                    return ResolvedConstCalleeSelection::NoMatch;
                };
                (target_ty, *name, Some(receiver.clone()))
            }
            ResolvedConstExprKind::AssociatedFunction { target, name } => {
                let Some(target_ty) =
                    self.resolved_const_associated_target_type(target, callee.span())
                else {
                    return ResolvedConstCalleeSelection::NoMatch;
                };
                (target_ty, *name, None)
            }
            _ => return ResolvedConstCalleeSelection::NoMatch,
        };
        let Some(visible_extensions) = self
            .input
            .program
            .visible_extensions
            .and_then(|query| query(self.current_execution_module_id()))
        else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        let Some(normalization) =
            self.type_normalization_for_module(self.current_execution_module_id())
        else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        let actual_receiver_ty = normalization.as_ref().normalize(target_ty);
        let actual_target_tys = if let Some(receiver) = &receiver {
            self.const_method_receiver_targets(receiver, actual_receiver_ty)
        } else {
            vec![(0, actual_receiver_ty)]
        };
        let mut visible_methods = visible_extensions.all_methods_named(&name);
        visible_methods.extend(visible_extensions.all_trait_witnesses_named(&name));
        // Body checking has already resolved and checked this call, including
        // a path call such as `module::Type::method`, which needs no `using`.
        // Methods visible where the target type is defined complete the set,
        // so selection does not depend on the imports of whichever module is
        // executing.
        let defining_modules = actual_target_tys
            .iter()
            .filter_map(|(_, ty)| match self.ty_kind(*ty) {
                Some(TyKind::Nominal { def_id, .. }) => Some(def_id.module_id),
                _ => None,
            })
            .filter(|module_id| *module_id != self.current_execution_module_id())
            .collect::<HashSet<_>>();
        for module_id in defining_modules {
            if let Some(extensions) = self
                .input
                .program
                .visible_extensions
                .and_then(|query| query(module_id))
            {
                visible_methods.extend(extensions.all_methods_named(&name));
                visible_methods.extend(extensions.all_trait_witnesses_named(&name));
            }
        }
        visible_methods.sort_by_key(|(_, method)| method.def_id);
        visible_methods.dedup_by_key(|(_, method)| method.def_id);
        let mut candidates = visible_methods
            .into_iter()
            .filter_map(|(candidate_target_ty, method)| {
                let function_id = method.def_id;
                self.type_context(function_id.module_id);
                self.function_signature(function_id).filter(|signature| {
                    signature
                        .params
                        .first()
                        .is_some_and(|param| param.receiver.is_some())
                        == receiver.is_some()
                })?;
                actual_target_tys
                    .iter()
                    .copied()
                    .find_map(|(priority, actual_target_ty)| {
                        let mut target_instantiation = ConstGenericInstantiation::default();
                        self.infer_generic_substitutions_from_tys(
                            callee.span(),
                            function_id.module_id,
                            candidate_target_ty,
                            actual_target_ty,
                            &mut target_instantiation.type_substitutions,
                            &mut target_instantiation.const_substitutions,
                        )
                        .ok()?;
                        let substituted_target = self.const_expected_param_type(
                            function_id.module_id,
                            candidate_target_ty,
                            &target_instantiation.type_substitutions,
                            &target_instantiation.const_substitutions,
                        )?;
                        self.const_function_types_match(substituted_target, actual_target_ty)
                            .then_some((
                                priority,
                                candidate_target_ty == actual_target_ty,
                                ResolvedConstCallee {
                                    function_id,
                                    receiver: receiver.clone(),
                                    target_instantiation,
                                },
                            ))
                    })
            })
            .collect::<Vec<_>>();
        if let Some(priority) = candidates.iter().map(|(priority, _, _)| *priority).min() {
            candidates.retain(|(candidate_priority, _, _)| *candidate_priority == priority);
        }
        if candidates.len() > 1 {
            let exact = candidates
                .iter()
                .filter(|(_, is_exact, _)| *is_exact)
                .count();
            if exact == 1 {
                candidates.retain(|(_, is_exact, _)| *is_exact);
            }
        }
        match candidates.len() {
            0 => {
                // The provider may simply not be loaded yet: demand it, so a
                // later round can find it.
                self.record_const_method_provider_demand(actual_receiver_ty, name);
                ResolvedConstCalleeSelection::NoMatch
            }
            1 => ResolvedConstCalleeSelection::Unique(candidates.remove(0).2),
            _ => ResolvedConstCalleeSelection::Ambiguous,
        }
    }

    pub(super) fn resolved_const_range_method(
        &mut self,
        callee: &ResolvedConstExpr,
        generic_args: &[ResolvedConstGenericArg],
        args: &[ResolvedConstExpr],
    ) -> Option<(bool, Option<InternedTyId>)> {
        if !generic_args.is_empty() || !args.is_empty() {
            return None;
        }
        let ResolvedConstExprKind::Method { receiver, name } = callee.kind() else {
            return None;
        };
        let want_start = match *name {
            nia_symbol::known::START => true,
            nia_symbol::known::END => false,
            _ => return None,
        };
        let receiver_ty = self.resolved_const_arg_runtime_type(receiver, None)?;
        // A pointer receiver, such as `&self` in a range method, reaches the
        // range through one dereference, as method calls do at runtime.
        let receiver_ty = match self.ty_kind(receiver_ty)? {
            TyKind::Pointer { elem, .. } => elem,
            _ => receiver_ty,
        };
        let TyKind::Range { kind, bound } = self.ty_kind(receiver_ty)? else {
            return None;
        };
        let has_bound = if want_start {
            kind.has_start_bound()
        } else {
            kind.has_end_bound()
        };
        let bound = has_bound.then_some(bound).flatten().and_then(|bound| {
            self.type_for_module_or_none(bound, self.current_execution_module_id())
        });
        Some((want_start, bound))
    }

    pub(super) fn resolved_const_slice_pointer_method(
        &mut self,
        callee: &ResolvedConstExpr,
        generic_args: &[ResolvedConstGenericArg],
        args: &[ResolvedConstExpr],
    ) -> Option<(bool, InternedTyId)> {
        if !generic_args.is_empty() || !args.is_empty() {
            return None;
        }
        let ResolvedConstExprKind::Method { receiver, name } = callee.kind() else {
            return None;
        };
        let mutable = match *name {
            nia_symbol::known::PTR => false,
            nia_symbol::known::PTR_MUT => true,
            _ => return None,
        };
        let receiver_ty = self.resolved_const_arg_runtime_type(receiver, None)?;
        let receiver_kind = self.ty_kind(receiver_ty)?;
        let pointer_element = match &receiver_kind {
            TyKind::Pointer { elem, .. } => self.ty_kind(*elem),
            _ => None,
        };
        // Whether the receiver is writable is a static rule body checking
        // owns; evaluation refuses a mutable reference to storage that is not.
        let elem = nia_sema::slice_method_receiver_element(
            &receiver_kind,
            pointer_element.as_ref(),
            !mutable,
        )?;
        let elem = self.type_for_module_or_none(elem, self.current_execution_module_id())?;
        Some((mutable, elem))
    }

    fn const_method_target_tys(&self, receiver_ty: InternedTyId) -> Vec<InternedTyId> {
        let mut targets = vec![receiver_ty];
        let mut current = receiver_ty;
        loop {
            let next = match self.ty_kind(current) {
                Some(TyKind::Pointer { elem, .. }) => elem,
                Some(TyKind::Slice { elem, .. }) => self.intern_type_for_module(
                    self.current_execution_module_id(),
                    TyKind::SlicePointee { elem },
                ),
                _ => break,
            };
            if targets.contains(&next) {
                break;
            }
            targets.push(next);
            current = next;
        }
        targets
    }

    fn const_method_receiver_targets(
        &mut self,
        receiver: &ResolvedConstExpr,
        receiver_ty: InternedTyId,
    ) -> Vec<(usize, InternedTyId)> {
        let mut targets = self
            .const_method_target_tys(receiver_ty)
            .into_iter()
            .map(|ty| (0, ty))
            .collect::<Vec<_>>();
        let Some(receiver_kind) = self.ty_kind(receiver_ty) else {
            return targets;
        };
        let pointer_element = match &receiver_kind {
            TyKind::Pointer { elem, .. } => self.ty_kind(*elem),
            _ => None,
        };
        let array_value = matches!(receiver_kind, TyKind::Array { .. });
        let writable = !array_value || self.resolved_const_place_is_writable(receiver);
        for (index, is_readonly) in [false, true].into_iter().enumerate() {
            if !is_readonly && !writable {
                continue;
            }
            let Some(elem) = nia_sema::slice_method_receiver_element(
                &receiver_kind,
                pointer_element.as_ref(),
                is_readonly,
            ) else {
                continue;
            };
            let priority = index * 2 + 1;
            if array_value {
                targets.push((
                    priority,
                    self.intern_type_for_module(
                        self.current_execution_module_id(),
                        TyKind::Pointer {
                            is_readonly,
                            elem: receiver_ty,
                        },
                    ),
                ));
            } else if !matches!(pointer_element, Some(TyKind::Array { .. })) {
                continue;
            }
            let slice_ty = self.intern_type_for_module(
                self.current_execution_module_id(),
                TyKind::Slice { is_readonly, elem },
            );
            let slice_priority = priority + usize::from(array_value);
            targets.extend(
                self.const_method_target_tys(slice_ty)
                    .into_iter()
                    .map(|ty| (slice_priority, ty)),
            );
        }
        targets
    }

    pub(super) fn resolved_const_builtin_trait_method(
        &mut self,
        span: Span,
        target_ty: InternedTyId,
        trait_id: nia_ty::BuiltinTrait,
        name: SymbolId,
    ) -> Option<ResolvedConstCallee> {
        let visible_extensions =
            (self.input.program.visible_extensions?)(self.current_execution_module_id())?;
        let actual_target_ty = self
            .type_normalization_for_module(self.current_execution_module_id())?
            .as_ref()
            .normalize(target_ty);
        // Trait witnesses apply wherever their trait is visible, whether or
        // not their methods are callable by name here, so they are looked up
        // among the witnesses rather than the callable methods.
        let mut candidates = visible_extensions
            .all_trait_witnesses_named(&name)
            .into_iter()
            .filter(|(_, method)| method.trait_id == Some(TraitId::Builtin(trait_id)))
            .filter_map(|(candidate_target_ty, method)| {
                let function_id = method.def_id;
                self.type_context(function_id.module_id);
                self.function_signature(function_id)
                    .filter(|signature| signature.is_const)?;
                let mut target_instantiation = ConstGenericInstantiation::default();
                self.infer_generic_substitutions_from_tys(
                    span,
                    function_id.module_id,
                    candidate_target_ty,
                    actual_target_ty,
                    &mut target_instantiation.type_substitutions,
                    &mut target_instantiation.const_substitutions,
                )
                .ok()?;
                let substituted_target = self.const_expected_param_type(
                    function_id.module_id,
                    candidate_target_ty,
                    &target_instantiation.type_substitutions,
                    &target_instantiation.const_substitutions,
                )?;
                self.const_function_types_match(substituted_target, actual_target_ty)
                    .then_some((
                        candidate_target_ty == actual_target_ty,
                        ResolvedConstCallee {
                            function_id,
                            receiver: None,
                            target_instantiation,
                        },
                    ))
            })
            .collect::<Vec<_>>();
        if candidates.len() > 1 {
            let exact = candidates.iter().filter(|(is_exact, _)| *is_exact).count();
            if exact == 1 {
                candidates.retain(|(is_exact, _)| *is_exact);
            }
        }
        // A const for-in can execute before the receiver's impl module
        // joins the witness scope. Let provider settlement retry the call
        // with the impl and its associated types visible together.
        if candidates.is_empty() {
            self.record_const_trait_provider_demand(
                actual_target_ty,
                TraitId::Builtin(trait_id),
                &[],
            );
        }
        (candidates.len() == 1).then(|| candidates.remove(0).1)
    }

    pub(super) fn resolved_const_into_error_method(
        &mut self,
        source_ty: InternedTyId,
        target_ty: InternedTyId,
    ) -> ResolvedConstCalleeSelection {
        let execution_module_id = self.current_execution_module_id();
        let Some(visible_extensions) = self
            .input
            .program
            .visible_extensions
            .and_then(|query| query(execution_module_id))
        else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        let trait_id = TraitId::Builtin(nia_ty::BuiltinTrait::IntoError);
        let user_impl = match self.resolve_trait_obligation(source_ty, trait_id, vec![target_ty]) {
            TraitResolution::User(user_impl) => user_impl,
            TraitResolution::Ambiguous => return ResolvedConstCalleeSelection::Ambiguous,
            TraitResolution::Intrinsic(_)
            | TraitResolution::Assumed(_)
            | TraitResolution::Unsatisfied => return ResolvedConstCalleeSelection::NoMatch,
        };
        let Some(solver_module_id) = self.ensure_trait_solver_module(source_ty, &[target_ty])
        else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        let Some(impl_signature) = self
            .trait_impls_for_solver_module(solver_module_id)
            .get(user_impl.impl_index)
            .cloned()
        else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        if impl_signature.trait_id != trait_id {
            return ResolvedConstCalleeSelection::NoMatch;
        }
        let methods = {
            let witnesses =
                visible_extensions.all_trait_witnesses_named(&nia_symbol::known::INTO_ERROR);
            if witnesses.is_empty() {
                visible_extensions.all_methods_named(&nia_symbol::known::INTO_ERROR)
            } else {
                witnesses
            }
        };
        let witness = methods
            .iter()
            .find(|(_, witness)| {
                witness.def_id.module_id == impl_signature.module_id
                    && witness.impl_id == impl_signature.impl_id
                    && witness.trait_id == Some(trait_id)
            })
            .map(|(_, witness)| witness)
            .or_else(|| {
                methods
                    .iter()
                    .find(|(_, witness)| {
                        witness.def_id.module_id == impl_signature.module_id
                            && witness.impl_id == impl_signature.impl_id
                            && witness.trait_id.is_none()
                    })
                    .map(|(_, witness)| witness)
            })
            .or_else(|| {
                methods
                    .iter()
                    .find(|(_, witness)| {
                        witness.def_id.module_id == impl_signature.module_id
                            && witness.impl_id == impl_signature.impl_id
                    })
                    .map(|(_, witness)| witness)
            });
        let Some(witness) = witness else {
            let Some((_, fallback)) = methods.iter().find(|(_, candidate)| {
                candidate.def_id.module_id == impl_signature.module_id
                    && candidate.impl_id == impl_signature.impl_id
            }) else {
                return ResolvedConstCalleeSelection::NoMatch;
            };
            let function_id = fallback.def_id;
            let Some(signature) = self.function_signature(function_id) else {
                return ResolvedConstCalleeSelection::NoMatch;
            };
            if !signature.is_const {
                return ResolvedConstCalleeSelection::NoMatch;
            }
            return ResolvedConstCalleeSelection::Unique(ResolvedConstCallee {
                function_id,
                receiver: None,
                target_instantiation: ConstGenericInstantiation::default(),
            });
        };
        let function_id = witness.def_id;
        let Some(signature) = self.function_signature(function_id) else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        if signature.params.len() != 1
            || signature.params[0].receiver != Some(nia_ids::ReceiverKind::Value)
            || signature.is_variadic
        {
            return ResolvedConstCalleeSelection::NoMatch;
        }
        let instantiation = ConstGenericInstantiation {
            type_substitutions: user_impl.substitutions,
            const_substitutions: user_impl.const_substitutions,
        };
        let Some(return_ty) = self.const_expected_param_type(
            function_id.module_id,
            signature.return_type,
            &instantiation.type_substitutions,
            &instantiation.const_substitutions,
        ) else {
            return ResolvedConstCalleeSelection::NoMatch;
        };
        let return_ty = self.normalize_projection(return_ty);
        if !self.const_function_types_match(return_ty, target_ty) {
            return ResolvedConstCalleeSelection::NoMatch;
        }
        ResolvedConstCalleeSelection::Unique(ResolvedConstCallee {
            function_id,
            receiver: None,
            target_instantiation: instantiation,
        })
    }

    pub(super) fn resolved_const_enum_variant(
        &mut self,
        expr: &ResolvedConstExpr,
    ) -> Option<(GlobalDefId, nia_item_signatures::EnumVariantSignature)> {
        if let Some(ConstNameResolution::Global(variant_id)) = expr.name_resolution() {
            return self.const_enum_variant_signature(variant_id);
        }
        let ResolvedConstExprKind::AssociatedFunction { target, name } = expr.kind() else {
            return None;
        };
        let variant_id = nia_const_eval::ConstCommonEnv::enum_variant_for_associated_target(
            self,
            expr.span(),
            target,
            *name,
        )?;
        self.const_enum_variant_signature(variant_id)
    }

    /// The enum instance a variant constructor builds, by the shared rule
    /// ([`nia_sema::constructor_generic_args`]):
    ///
    /// - `.B` takes the expected instance of its enum.
    /// - `E[i32]::B`, and `Q::B` for `type Q = E[i32]`, take the instance
    ///   their prefix writes. An alias names that instance transparently, so
    ///   the result is normalized like body checking's `enum_prefix_instance`.
    /// - `E::B` names its enum, which has an instance only when not generic.
    ///
    /// A spelling the constructor check rejected gives no type.
    pub(super) fn resolved_const_constructor_type(
        &mut self,
        expr: &ResolvedConstExpr,
        expected: Option<InternedTyId>,
    ) -> Option<InternedTyId> {
        let (enum_id, _) = self.resolved_const_enum_variant(expr)?;
        let (spelling, declared) = match expr.kind() {
            ResolvedConstExprKind::OmittedVariant(_) => (
                nia_sema::ConstructorSpelling::Omitted,
                self.def_generic_count(enum_id)?,
            ),
            ResolvedConstExprKind::AssociatedFunction {
                target: ResolvedConstAssociatedTarget::Nominal { def_id, args },
                ..
            } => (
                nia_sema::ConstructorSpelling::Prefix {
                    written: args.len(),
                },
                self.def_generic_count(*def_id)?,
            ),
            // A type spelled in a type position is counted by type lowering.
            ResolvedConstExprKind::AssociatedFunction { .. } => {
                (nia_sema::ConstructorSpelling::Prefix { written: 0 }, 0)
            }
            _ => (
                nia_sema::ConstructorSpelling::Prefix { written: 0 },
                self.def_generic_count(enum_id)?,
            ),
        };
        match nia_sema::constructor_generic_args(spelling, declared) {
            nia_sema::ConstructorGenericArgs::FromExpected => {
                let expected = self.normalized_ty(expected?);
                let (expected_enum, _, _) = self.expected_nominal_parts(expected)?;
                (expected_enum == enum_id).then_some(expected)
            }
            nia_sema::ConstructorGenericArgs::Written => match expr.kind() {
                ResolvedConstExprKind::AssociatedFunction { target, .. } => {
                    let ty = self.resolved_const_associated_target_type(target, expr.span())?;
                    Some(self.normalized_ty(ty))
                }
                _ => self.enum_ty_in_current_module(enum_id),
            },
            nia_sema::ConstructorGenericArgs::Mismatch { .. } => None,
        }
    }

    /// Generic parameters a type definition declares; an alias counts its
    /// own, not its target's.
    fn def_generic_count(&self, def_id: GlobalDefId) -> Option<usize> {
        Some(
            self.global_defs(def_id.module_id)?
                .as_ref()
                .defs
                .get(def_id.def_id)?
                .generics
                .len(),
        )
    }

    pub(super) fn const_enum_variant_signature(
        &self,
        variant_id: GlobalDefId,
    ) -> Option<(GlobalDefId, nia_item_signatures::EnumVariantSignature)> {
        if self.def_kind_of(variant_id) != Some(DefKind::EnumVariant) {
            return None;
        }
        let enum_def = self
            .global_defs(variant_id.module_id)?
            .as_ref()
            .defs
            .get(variant_id.def_id)?
            .parent?;
        let enum_id = GlobalDefId {
            module_id: variant_id.module_id,
            def_id: enum_def,
        };
        let variant = self
            .signatures_for_module(enum_id.module_id)?
            .as_ref()
            .enums
            .get(&enum_id.def_id)?
            .variants
            .iter()
            .find(|variant| variant.def_id == variant_id.def_id)?
            .clone();
        Some((enum_id, variant))
    }

    /// The type of a variant named without an instance: its enum's, when
    /// the enum is not generic. A generic enum's constructor must write its
    /// arguments, and the constructor check reports a missing one, so it has
    /// none.
    pub(super) fn enum_ty_in_current_module(&self, enum_id: GlobalDefId) -> Option<InternedTyId> {
        self.signatures_for_module(enum_id.module_id)?
            .as_ref()
            .enums
            .get(&enum_id.def_id)?
            .generic_params
            .is_empty()
            .then(|| {
                self.intern_type_for_module(
                    self.current_execution_module_id(),
                    TyKind::Nominal {
                        def_id: enum_id,
                        args: Vec::new(),
                        const_args: Vec::new(),
                    },
                )
            })
    }

    pub(super) fn const_function_body(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_const_ir::ResolvedConstFunction> {
        if def_id.module_id == self.input.defs.module_id {
            self.input.module.functions().get(&def_id).cloned()
        } else {
            (self.input.program.module?)(def_id.module_id)?
                .functions()
                .get(&def_id)
                .cloned()
        }
    }

    pub(super) fn current_execution_module_id(&self) -> ModuleId {
        let function = self
            .call_locals
            .iter()
            .enumerate()
            .rev()
            .find_map(|(depth, frame)| frame.module_id.map(|module| (depth + 1, module)));
        if let Some((depth, module)) = self.execution_module_overrides.last().copied()
            && function.is_none_or(|(function_depth, _)| depth >= function_depth)
        {
            return module;
        }
        function
            .map(|(_, module)| module)
            .unwrap_or(self.input.defs.module_id)
    }

    pub(super) fn current_execution_function_id(&self) -> Option<GlobalDefId> {
        self.active_execution_frames()
            .find_map(|frame| frame.function_id)
    }

    pub(super) fn current_execution_source_path(&self) -> Option<nia_source::SourcePath> {
        let module_id = self.current_execution_module_id();
        if module_id == self.input.defs.module_id {
            Some(self.input.source_path.clone())
        } else {
            (self.input.program.source_path?)(module_id)
        }
    }

    pub(super) fn current_execution_source_text(&self) -> Option<std::sync::Arc<str>> {
        let module_id = self.current_execution_module_id();
        if module_id == self.input.defs.module_id {
            Some(std::sync::Arc::from(self.input.source_text))
        } else {
            (self.input.program.source_text?)(module_id)
        }
    }

    pub(super) fn current_caller_location(&self) -> Option<nia_source::SourceLocation> {
        self.call_locals
            .iter()
            .rev()
            .find_map(|frame| frame.caller_location.clone())
    }

    pub(super) fn primitive_ty_for_module(
        &self,
        module_id: ModuleId,
        primitive: nia_ty::PrimitiveTy,
    ) -> nia_ids::InternedTyId {
        self.intern_type_for_module(module_id, TyKind::Primitive(primitive))
    }

    pub(super) fn active_ty_kind(&self, ty: nia_ids::InternedTyId) -> TyKind {
        // A stale handle can arrive from an incremental or cross-module
        // product. Treat it as the existing error type so callers preserve
        // their normal diagnostic paths instead of aborting the analysis.
        // Shape queries must see transparent aliases consistently, including
        // literal checking, indexing, pointer adaptation and generic inference.
        type_kind_or_error(self.input.type_store, self.normalized_ty(ty))
    }

    pub(super) fn type_context(&self, module_id: ModuleId) -> super::ConstTypeCx<'_> {
        super::ConstTypeCx::new(
            self.input.type_store,
            module_id,
            std::sync::Arc::clone(&self.internal_error),
        )
    }

    pub(super) fn signatures_for_module(
        &self,
        module_id: ModuleId,
    ) -> Option<ModuleSignatures<'_>> {
        if module_id == self.input.defs.module_id {
            Some(ModuleSignatures::Borrowed(self.input.signatures))
        } else {
            (self.input.program.signatures?)(module_id).map(ModuleSignatures::Shared)
        }
    }

    pub(super) fn function_signature(
        &self,
        function_id: GlobalDefId,
    ) -> Option<nia_item_signatures::FunctionSignature> {
        if function_id.module_id == self.input.defs.module_id
            && let Some(signature) = self.input.signatures.functions.get(&function_id.def_id)
        {
            return Some(signature.clone());
        }
        if let Some(provider) = self.input.program.function_signature {
            return provider(function_id);
        }
        self.signatures_for_module(function_id.module_id)?
            .as_ref()
            .functions
            .get(&function_id.def_id)
            .cloned()
    }

    // A module's base layout product contains only instances rooted in that
    // module. Const evaluation may request a new foreign generic instance, so
    // the layout computer also needs declaration signatures as a fallback.
    fn program_struct_signature_for_layout(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_item_signatures::ProgramStructSignature> {
        self.struct_signature_for(def_id)
            .map(|signature| nia_item_signatures::ProgramStructSignature { signature })
    }

    fn program_union_signature_for_layout(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_item_signatures::ProgramUnionSignature> {
        self.union_signature_for(def_id)
            .map(|signature| nia_item_signatures::ProgramUnionSignature { signature })
    }

    fn program_enum_signature_for_layout(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_item_signatures::ProgramEnumSignature> {
        self.signatures_for_module(def_id.module_id)
            .and_then(|signatures| signatures.as_ref().enums.get(&def_id.def_id).cloned())
            .map(|signature| nia_item_signatures::ProgramEnumSignature { signature })
    }

    pub(super) fn program_type_alias_signature(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_item_signatures::ProgramTypeAliasSignature> {
        self.signatures_for_module(def_id.module_id)
            .and_then(|signatures| {
                signatures
                    .as_ref()
                    .type_aliases
                    .get(&def_id.def_id)
                    .cloned()
            })
            .map(|signature| nia_item_signatures::ProgramTypeAliasSignature { signature })
    }

    pub(super) fn type_normalization_for_module(
        &self,
        module_id: ModuleId,
    ) -> Option<ModuleNormalization<'_>> {
        if module_id == self.input.defs.module_id {
            return Some(ModuleNormalization::Borrowed(self.input.normalization));
        }
        if !self
            .program_type_normalizations
            .borrow()
            .contains_key(&module_id)
        {
            let normalization = (self.input.program.type_normalizations?)(module_id)?;
            self.program_type_normalizations
                .borrow_mut()
                .insert(module_id, normalization);
        }
        self.program_type_normalizations
            .borrow()
            .get(&module_id)
            .cloned()
            .map(ModuleNormalization::Shared)
    }

    pub(super) fn trait_impls_for_solver_module(
        &self,
        module_id: ModuleId,
    ) -> Vec<nia_item_signatures::ProgramTraitImplSignature> {
        let Some(trait_impls_for_module) = self.input.program.trait_impls_for_module else {
            return Vec::new();
        };
        if !self.program_trait_impls.borrow().contains_key(&module_id) {
            let trait_impls = trait_impls_for_module(module_id).unwrap_or_default();
            self.program_trait_impls
                .borrow_mut()
                .insert(module_id, trait_impls);
        }
        self.program_trait_impls
            .borrow()
            .get(&module_id)
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn resolve_layout_builtin_for_ty(
        &mut self,
        span: Span,
        builtin: LayoutBuiltin,
        ty: nia_ids::InternedTyId,
    ) -> Result<ConstValue, ConstError> {
        let module_id = self.current_execution_module_id();
        let layout_array_lengths = self.program_array_lengths_for_layout(ty);
        self.type_context(module_id);
        let defs = if module_id == self.input.defs.module_id {
            ModuleDefs::Borrowed(self.input.defs)
        } else if let Some(defs) = self.input.program.defs.and_then(|defs| defs(module_id)) {
            ModuleDefs::Shared(defs)
        } else {
            return Err(ConstError {
                span,
                message: "cannot compute layout without module definitions".to_string(),
            });
        };
        let signatures = if module_id == self.input.defs.module_id {
            ModuleSignatures::Borrowed(self.input.signatures)
        } else if let Some(signatures) = self
            .input
            .program
            .signatures
            .and_then(|signatures| signatures(module_id))
        {
            ModuleSignatures::Shared(signatures)
        } else {
            return Err(ConstError {
                span,
                message: "cannot compute layout without module signatures".to_string(),
            });
        };
        let Some(normalization) = self.type_normalization_for_module(module_id) else {
            return Err(ConstError {
                span,
                message: "cannot compute layout without normalized module types".to_string(),
            });
        };
        let mut root_types = signatures.as_ref().type_roots();
        root_types.push(ty);
        let array_lengths =
            |id| crate::array_length_value(&layout_array_lengths, &self.failed_const_exprs, &id);
        let layout_query =
            |module_id| self.compute_program_layout(module_id, &layout_array_lengths);
        let program_struct = |def_id| self.program_struct_signature_for_layout(def_id);
        let program_union = |def_id| self.program_union_signature_for_layout(def_id);
        let program_enum = |def_id| self.program_enum_signature_for_layout(def_id);
        let program_type_alias = |def_id| self.program_type_alias_signature(def_id);
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let Some(layouts) = self.recover_internal(
            nia_layout::compute_layouts_with_program_context(nia_layout::LayoutComputationInput {
                type_store: self.input.type_store,
                defs: defs.as_ref(),
                signatures: signatures.as_ref(),
                root_types: &root_types,
                normalized: &normalization.as_ref().normalized,
                array_lengths: &array_lengths,
                target,
                program: nia_layout::ProgramLayoutContext {
                    symbols: Some(self.input.symbols),
                    layouts: Some(&layout_query),
                    array_lengths: Some(&array_lengths),
                    struct_: Some(&program_struct),
                    union: Some(&program_union),
                    enum_: Some(&program_enum),
                    type_alias: Some(&program_type_alias),
                    ..Default::default()
                },
            }),
        ) else {
            return Err(ConstError {
                span,
                message: "cannot compute layout after an internal compiler error".to_string(),
            });
        };
        let ty = normalization
            .as_ref()
            .normalized
            .get(&ty)
            .copied()
            .unwrap_or(ty);
        let Some(layout) = layouts.types.get(&ty) else {
            return Err(ConstError {
                span,
                message: format!(
                    "cannot compute layout for const builtin `@{}`",
                    builtin.name()
                ),
            });
        };
        Ok(ConstValue::Int(IntConst::unsigned(
            layout.builtin_value(builtin) as u128,
        )))
    }

    pub(super) fn resolve_field_offset_builtin_for_ty(
        &mut self,
        span: Span,
        ty: nia_ids::InternedTyId,
        field: &SymbolId,
    ) -> Result<ConstValue, ConstError> {
        let module_id = self.current_execution_module_id();
        let layout_array_lengths = self.program_array_lengths_for_layout(ty);
        self.type_context(module_id);
        let defs = if module_id == self.input.defs.module_id {
            ModuleDefs::Borrowed(self.input.defs)
        } else if let Some(defs) = self.input.program.defs.and_then(|defs| defs(module_id)) {
            ModuleDefs::Shared(defs)
        } else {
            return Err(ConstError {
                span,
                message: "cannot compute field offset without module definitions".to_string(),
            });
        };
        let signatures = if module_id == self.input.defs.module_id {
            ModuleSignatures::Borrowed(self.input.signatures)
        } else if let Some(signatures) = self
            .input
            .program
            .signatures
            .and_then(|signatures| signatures(module_id))
        {
            ModuleSignatures::Shared(signatures)
        } else {
            return Err(ConstError {
                span,
                message: "cannot compute field offset without module signatures".to_string(),
            });
        };
        let Some(normalization) = self.type_normalization_for_module(module_id) else {
            return Err(ConstError {
                span,
                message: "cannot compute field offset without normalized module types".to_string(),
            });
        };
        let ty = normalization
            .as_ref()
            .normalized
            .get(&ty)
            .copied()
            .unwrap_or(ty);
        let Some(TyKind::Nominal {
            def_id,
            args,
            const_args,
        }) = self.ty_kind(ty)
        else {
            return Err(ConstError {
                span,
                message: "builtin `offset` requires a struct or union type argument".to_string(),
            });
        };
        let Some(field_def) = self.field_def_for_nominal(def_id, field) else {
            let field = self.symbol_name(*field);
            return Err(ConstError {
                span,
                message: format!("type has no field `{field}` for builtin `offset`"),
            });
        };
        let array_lengths =
            |id| crate::array_length_value(&layout_array_lengths, &self.failed_const_exprs, &id);
        let layout_query =
            |module_id| self.compute_program_layout(module_id, &layout_array_lengths);
        let program_struct = |def_id| self.program_struct_signature_for_layout(def_id);
        let program_union = |def_id| self.program_union_signature_for_layout(def_id);
        let program_enum = |def_id| self.program_enum_signature_for_layout(def_id);
        let program_type_alias = |def_id| self.program_type_alias_signature(def_id);
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let input = nia_layout::LayoutComputationInput {
            type_store: self.input.type_store,
            defs: defs.as_ref(),
            signatures: signatures.as_ref(),
            root_types: &[],
            normalized: &normalization.as_ref().normalized,
            array_lengths: &array_lengths,
            target,
            program: nia_layout::ProgramLayoutContext {
                symbols: Some(self.input.symbols),
                layouts: Some(&layout_query),
                array_lengths: Some(&array_lengths),
                struct_: Some(&program_struct),
                union: Some(&program_union),
                enum_: Some(&program_enum),
                type_alias: Some(&program_type_alias),
                ..Default::default()
            },
        };
        // Field details for foreign generic instances are not part of the
        // owner module's base `Layouts` product. Compute the requested
        // instantiation directly so `const_args` remain part of the cache key.
        let request = nia_layout::InstanceLayoutRequest {
            def_id,
            args: &args,
            const_args: &const_args,
        };
        let mut layout = self
            .recover_internal(
                nia_layout::compute_struct_instance_layout_with_program_context(&input, request),
            )
            .flatten();
        if layout.is_none() {
            layout = self
                .recover_internal(
                    nia_layout::compute_union_instance_layout_with_program_context(&input, request),
                )
                .flatten();
        }
        let offset = layout.and_then(|layout| {
            layout
                .fields
                .iter()
                .find(|candidate| candidate.def_id == field_def.def_id)
                .map(|field| field.offset)
        });
        let Some(offset) = offset else {
            return Err(ConstError {
                span,
                message: "cannot compute field offset for const builtin `offset`".to_string(),
            });
        };
        Ok(ConstValue::Int(IntConst::unsigned(offset as u128)))
    }

    fn field_def_for_nominal(&self, def_id: GlobalDefId, name: &SymbolId) -> Option<GlobalDefId> {
        let defs = self.global_defs(def_id.module_id)?;
        let defs = defs.as_ref();
        defs.scopes
            .struct_members
            .get(&def_id.def_id)
            .and_then(|members| members.fields.get(name))
            .or_else(|| {
                defs.scopes
                    .union_members
                    .get(&def_id.def_id)
                    .and_then(|members| members.fields.get(name))
            })
            .map(|field| GlobalDefId {
                module_id: def_id.module_id,
                def_id: field,
            })
    }

    pub(super) fn program_array_lengths_for_layout(
        &mut self,
        ty: InternedTyId,
    ) -> HashMap<GlobalConstExprId, u64> {
        let mut array_lengths = self.array_lengths.clone();
        let mut needed = TypeConstSites::new();
        self.collect_array_len_const_exprs_in_ty(ty, &mut needed);
        for (id, site) in needed {
            if array_lengths.contains_key(&id) {
                continue;
            }
            if let Some(value) = self.eval_type_const_site(&id, site) {
                array_lengths.insert(id, value);
            }
        }
        array_lengths
    }

    /// Analyzes one const expression written in a type with its declared
    /// type; a closed length is returned as its value.
    pub(super) fn eval_type_const_site(
        &mut self,
        id: &GlobalConstExprId,
        site: TypeConstSite,
    ) -> Option<u64> {
        match site {
            TypeConstSite::Length => self.eval_array_len_const_expr_id(id),
            TypeConstSite::Argument(ty) => self.eval_type_const_expr_id(id, ty),
        }
    }

    pub(super) fn collect_array_len_const_exprs_in_ty(
        &self,
        ty: InternedTyId,
        out: &mut TypeConstSites,
    ) {
        self.collect_array_len_const_exprs_in_ty_inner(ty, out, &mut HashSet::new());
    }

    pub(super) fn collect_array_len_const_exprs_in_ty_inner(
        &self,
        ty: InternedTyId,
        out: &mut TypeConstSites,
        seen: &mut HashSet<InternedTyId>,
    ) {
        if !seen.insert(ty) {
            return;
        }
        let raw = self.input.type_store.get(ty).cloned();
        let normalized = self.ty_kind(ty);
        // Normalization interns equal computations, discarding the spelling's
        // source identity. Schedule the original const-expression sites before
        // following normalized aliases and their semantic dependencies. These
        // are separate obligations even when their resulting types are equal.
        if raw != normalized {
            self.collect_array_len_const_exprs_in_kind(raw, out, seen);
        }
        self.collect_array_len_const_exprs_in_kind(normalized, out, seen);
    }

    fn collect_array_len_const_exprs_in_kind(
        &self,
        kind: Option<TyKind>,
        out: &mut TypeConstSites,
        seen: &mut HashSet<InternedTyId>,
    ) {
        match kind {
            Some(TyKind::Array { len, elem }) => {
                if let ArrayLenTy::ConstExpr(id) = len {
                    out.insert(id, TypeConstSite::Length);
                }
                self.collect_array_len_const_exprs_in_ty_inner(elem, out, seen);
            }
            Some(TyKind::Optional { elem })
            | Some(TyKind::Pointer { elem, .. })
            | Some(TyKind::VolatilePointer { elem, .. })
            | Some(TyKind::Slice { elem, .. })
            | Some(TyKind::SlicePointee { elem }) => {
                self.collect_array_len_const_exprs_in_ty_inner(elem, out, seen);
            }
            Some(TyKind::Tuple(elems)) => {
                for elem in elems {
                    self.collect_array_len_const_exprs_in_ty_inner(elem, out, seen);
                }
            }
            Some(TyKind::ClosureState {
                owner_instance,
                captures,
                params,
                return_type,
                ..
            }) => {
                if let Some(owner) = owner_instance {
                    if let Some(ty) = owner.self_arg {
                        self.collect_array_len_const_exprs_in_ty_inner(ty, out, seen);
                    }
                    for ty in owner.args {
                        self.collect_array_len_const_exprs_in_ty_inner(ty, out, seen);
                    }
                    for arg in owner.const_args {
                        self.collect_const_arg_sites(&arg, out, seen);
                    }
                }
                for ty in captures.into_iter().chain(params).chain([return_type]) {
                    self.collect_array_len_const_exprs_in_ty_inner(ty, out, seen);
                }
            }
            Some(TyKind::ErrorUnion { error, value }) => {
                self.collect_array_len_const_exprs_in_ty_inner(error, out, seen);
                self.collect_array_len_const_exprs_in_ty_inner(value, out, seen);
            }
            Some(TyKind::Range {
                bound: Some(bound), ..
            }) => {
                self.collect_array_len_const_exprs_in_ty_inner(bound, out, seen);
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
                    self.collect_array_len_const_exprs_in_ty_inner(param, out, seen);
                }
                self.collect_array_len_const_exprs_in_ty_inner(return_type, out, seen);
            }
            Some(TyKind::FunctionItem {
                self_arg,
                args,
                const_args,
                params,
                return_type,
                ..
            }) => {
                if let Some(self_arg) = self_arg {
                    self.collect_array_len_const_exprs_in_ty_inner(self_arg, out, seen);
                }
                for arg in args {
                    self.collect_array_len_const_exprs_in_ty_inner(arg, out, seen);
                }
                for arg in const_args {
                    self.collect_const_arg_sites(&arg, out, seen);
                }
                for param in params {
                    self.collect_array_len_const_exprs_in_ty_inner(param, out, seen);
                }
                self.collect_array_len_const_exprs_in_ty_inner(return_type, out, seen);
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                for arg in args {
                    self.collect_array_len_const_exprs_in_ty_inner(arg, out, seen);
                }
                for arg in const_args {
                    self.collect_const_arg_sites(&arg, out, seen);
                }
                let Some(signatures) = self.signatures_for_module(def_id.module_id) else {
                    return;
                };
                if let Some(signature) = signatures.as_ref().structs.get(&def_id.def_id) {
                    for field in &signature.fields {
                        self.collect_array_len_const_exprs_in_ty_inner(field.ty, out, seen);
                    }
                }
                if let Some(signature) = signatures.as_ref().unions.get(&def_id.def_id) {
                    for field in &signature.fields {
                        self.collect_array_len_const_exprs_in_ty_inner(field.ty, out, seen);
                    }
                }
            }
            Some(TyKind::BuiltinTrait { args, .. }) => {
                for arg in args {
                    self.collect_array_len_const_exprs_in_ty_inner(arg, out, seen);
                }
            }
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
                for arg in trait_args {
                    self.collect_array_len_const_exprs_in_ty_inner(arg, out, seen);
                }
                for arg in trait_const_args {
                    self.collect_const_arg_sites(&arg, out, seen);
                }
                for binding in associated_type_bindings {
                    for arg in &binding.trait_args {
                        self.collect_array_len_const_exprs_in_ty_inner(*arg, out, seen);
                    }
                    for arg in &binding.trait_const_args {
                        self.collect_const_arg_sites(arg, out, seen);
                    }
                    self.collect_array_len_const_exprs_in_ty_inner(binding.ty, out, seen);
                }
            }
            Some(TyKind::Projection {
                self_ty,
                trait_args,
                trait_const_args,
                ..
            }) => {
                self.collect_array_len_const_exprs_in_ty_inner(self_ty, out, seen);
                for arg in trait_args {
                    self.collect_array_len_const_exprs_in_ty_inner(arg, out, seen);
                }
                for arg in trait_const_args {
                    self.collect_const_arg_sites(&arg, out, seen);
                }
            }
            Some(
                TyKind::Range { bound: None, .. }
                | TyKind::Error
                | TyKind::ConstOnly
                | TyKind::Opaque
                | TyKind::GenericParam(_)
                | TyKind::SelfParam
                | TyKind::Primitive(_)
                | TyKind::BuiltinType(_)
                | TyKind::Vector { .. },
            )
            | None => {}
        }
    }

    pub(super) fn collect_const_arg_sites(
        &self,
        arg: &nia_ty::ConstGenericArg,
        out: &mut TypeConstSites,
        seen: &mut HashSet<InternedTyId>,
    ) {
        // Every const argument written as an expression is a site, whatever
        // its type: `H[K + 1]` with `M: isize` is a term as `[u8; N + 1]` is.
        if let nia_ty::ConstGenericValue::ConstExpr(id) = &arg.value {
            out.insert(
                id.clone(),
                if self.const_generic_arg_type_is_array_len(arg.ty) {
                    TypeConstSite::Length
                } else {
                    TypeConstSite::Argument(arg.ty)
                },
            );
        }
        // A layout const argument carries the queried operand type in its
        // value.  Traverse both handles so const expressions nested inside
        // that operand are scheduled before the trait/layout queries that
        // consume the argument.
        arg.visit_referenced_types(|ty| {
            self.collect_array_len_const_exprs_in_ty_inner(ty, out, seen);
        });
    }

    fn const_generic_arg_type_is_array_len(&self, ty: InternedTyId) -> bool {
        matches!(
            self.ty_kind(ty),
            Some(TyKind::Primitive(PrimitiveTy::Usize))
        )
    }

    /// Whether a concrete type that no layout product holds can be laid out,
    /// in the context of `module_id`. The trait solver asks this to decide
    /// `Sized` for a type created while checking. Like
    /// [`Self::compute_program_layout`], it lays foreign types out from their
    /// program signatures and takes no other module's product.
    pub(super) fn concrete_type_has_layout(
        &self,
        module_id: ModuleId,
        ty: InternedTyId,
        array_lengths: &HashMap<GlobalConstExprId, u64>,
    ) -> bool {
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let (Some(defs), Some(signatures), Some(normalization)) = (
            self.global_defs(module_id),
            self.signatures_for_module(module_id),
            self.type_normalization_for_module(module_id),
        ) else {
            return false;
        };
        let array_lengths_for_layout = |id: GlobalConstExprId| {
            crate::array_length_value(array_lengths, &self.failed_const_exprs, &id)
        };
        let program_struct = |def_id| self.program_struct_signature_for_layout(def_id);
        let program_union = |def_id| self.program_union_signature_for_layout(def_id);
        let program_enum = |def_id| self.program_enum_signature_for_layout(def_id);
        let program_type_alias = |def_id| self.program_type_alias_signature(def_id);
        let normalized = &normalization.as_ref().normalized;
        self.recover_internal(nia_layout::compute_layouts_for_roots_with_program_context(
            nia_layout::LayoutComputationInput {
                type_store: self.input.type_store,
                defs: defs.as_ref(),
                signatures: signatures.as_ref(),
                root_types: &[],
                normalized,
                array_lengths: &array_lengths_for_layout,
                target,
                program: nia_layout::ProgramLayoutContext {
                    symbols: Some(self.input.symbols),
                    array_lengths: Some(&array_lengths_for_layout),
                    struct_: Some(&program_struct),
                    union: Some(&program_union),
                    enum_: Some(&program_enum),
                    type_alias: Some(&program_type_alias),
                    ..Default::default()
                },
            },
            nia_layout::LayoutRoots {
                types: &[ty],
                structs: &[],
                unions: &[],
            },
        ))
        .is_some_and(|layouts| {
            layouts
                .types
                .contains_key(normalized.get(&ty).unwrap_or(&ty))
        })
    }

    /// Lays out the signature roots of `module_id`.
    ///
    /// A type of another module is laid out from its program signature, as
    /// signature layouts in the query layer are. This takes no other
    /// module's product: two modules whose roots name each other's types,
    /// such as `std::process` and the error-union machinery of `ExitCode!()`,
    /// would otherwise compute each other's roots without end.
    pub(super) fn compute_program_layout(
        &self,
        module_id: ModuleId,
        array_lengths: &HashMap<GlobalConstExprId, u64>,
    ) -> Option<Arc<nia_layout::Layouts>> {
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let defs = self.global_defs(module_id)?;
        let signatures = self.signatures_for_module(module_id)?;
        let root_types = signatures.as_ref().type_roots();
        let normalization = self.type_normalization_for_module(module_id)?;
        let array_lengths_for_layout = |id: GlobalConstExprId| {
            crate::array_length_value(array_lengths, &self.failed_const_exprs, &id)
        };
        let program_struct = |def_id| self.program_struct_signature_for_layout(def_id);
        let program_union = |def_id| self.program_union_signature_for_layout(def_id);
        let program_enum = |def_id| self.program_enum_signature_for_layout(def_id);
        let program_type_alias = |def_id| self.program_type_alias_signature(def_id);
        let layouts = self.recover_internal(nia_layout::compute_layouts_with_program_context(
            nia_layout::LayoutComputationInput {
                type_store: self.input.type_store,
                defs: defs.as_ref(),
                signatures: signatures.as_ref(),
                root_types: &root_types,
                normalized: &normalization.as_ref().normalized,
                array_lengths: &array_lengths_for_layout,
                target,
                program: nia_layout::ProgramLayoutContext {
                    symbols: Some(self.input.symbols),
                    array_lengths: Some(&array_lengths_for_layout),
                    struct_: Some(&program_struct),
                    union: Some(&program_union),
                    enum_: Some(&program_enum),
                    type_alias: Some(&program_type_alias),
                    ..Default::default()
                },
            },
        ))?;
        Some(Arc::new(layouts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_owner_collects_const_argument_values_and_nested_array_lengths() {
        crate::tests::test_support::check_source_with_input("", |input| {
            let module_id = input.defs.module_id;
            let append = input.type_store.append_for_module(module_id);
            let usize_ty = append.primitive(PrimitiveTy::Usize).expect("usize type");
            let ids: Vec<_> = (0..4)
                .map(|index| GlobalConstExprId {
                    module_id,
                    const_expr_id: nia_ids::ConstExprId::synthetic(index),
                })
                .collect();
            let arrays: Vec<_> = ids[..3]
                .iter()
                .map(|id| {
                    append
                        .intern(TyKind::Array {
                            len: ArrayLenTy::ConstExpr(id.clone()),
                            elem: usize_ty,
                        })
                        .expect("array type")
                })
                .collect();
            let closure = append
                .intern(TyKind::ClosureState {
                    closure_id: nia_ids::ClosureId {
                        owner: GlobalDefId {
                            module_id,
                            def_id: DefId(0),
                        },
                        ordinal: 0,
                    },
                    owner_instance: Some(nia_ty::ClosureOwnerInstance {
                        arg_module_id: module_id,
                        self_arg: Some(arrays[0]),
                        args: vec![arrays[1]],
                        const_args: vec![
                            ConstGenericArg {
                                ty: arrays[2],
                                value: ConstGenericValue::Int(IntConst::unsigned(0)),
                            },
                            ConstGenericArg {
                                ty: usize_ty,
                                value: ConstGenericValue::ConstExpr(ids[3].clone()),
                            },
                        ],
                    }),
                    captures: Vec::new(),
                    params: Vec::new(),
                    return_type: usize_ty,
                })
                .expect("closure type");
            let analyzer = Analyzer::new(input);
            let mut dependencies = TypeConstSites::new();
            analyzer.collect_array_len_const_exprs_in_ty(closure, &mut dependencies);
            assert_eq!(
                dependencies.into_keys().collect::<HashSet<_>>(),
                ids.into_iter().collect()
            );
        });
    }

    #[test]
    fn execution_frames_stop_at_nearest_function_boundary() {
        let modules = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
        let outer_module = modules.allocate().expect("allocate module ID");
        let inner_module = modules.allocate().expect("allocate module ID");
        let frames = vec![
            ConstCallFrame {
                module_id: Some(outer_module),
                ..ConstCallFrame::default()
            },
            ConstCallFrame::default(),
            ConstCallFrame {
                module_id: Some(inner_module),
                ..ConstCallFrame::default()
            },
            ConstCallFrame::default(),
        ];

        let active = active_execution_frames(&frames).collect::<Vec<_>>();

        assert_eq!(active.len(), 2);
        assert!(std::ptr::eq(active[0], &frames[3]));
        assert!(std::ptr::eq(active[1], &frames[2]));
    }

    #[test]
    fn innermost_execution_substitution_wins() {
        let modules = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = modules.allocate().expect("allocate module ID");
        let store = nia_ty::TypeStore::new().expect("create type store");
        let append = store.append_for_module(module_id);
        let outer_ty = append
            .primitive(PrimitiveTy::I32)
            .expect("intern outer type");
        let function_ty = append
            .primitive(PrimitiveTy::U32)
            .expect("intern function type");
        let scope_ty = append
            .primitive(PrimitiveTy::Bool)
            .expect("intern scope type");
        let name = SymbolId::from_stable_hash(nia_symbol::stable_hash("T"));

        let mut outer = ConstCallFrame {
            module_id: Some(module_id),
            ..ConstCallFrame::default()
        };
        outer.type_substitutions.insert(name, outer_ty);
        let mut function = ConstCallFrame {
            module_id: Some(module_id),
            ..ConstCallFrame::default()
        };
        function.type_substitutions.insert(name, function_ty);
        let mut scope = ConstCallFrame::default();
        scope.type_substitutions.insert(name, scope_ty);

        let (types, _) = merged_execution_substitutions(&[outer, function, scope]);

        assert_eq!(types.get(&name), Some(&scope_ty));
    }

    #[test]
    fn missing_type_handles_recover_as_error_types() {
        let store = nia_ty::TypeStore::new().expect("create type store");
        let missing = nia_ids::InternedTyId::new(
            nia_ids::TypeStoreId::fresh().expect("allocate type store ID"),
            nia_ids::TypeStoreIndex::from_store_index(0),
        );

        assert_eq!(type_kind_or_error(&store, missing), TyKind::Error);
    }
}

/// How a const expression written in a type is used: as an array length,
/// which is a `usize`, or as a const argument of the given declared type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TypeConstSite {
    Length,
    Argument(InternedTyId),
}

/// The const expressions written in types, by site.
pub(super) type TypeConstSites = HashMap<GlobalConstExprId, TypeConstSite>;
