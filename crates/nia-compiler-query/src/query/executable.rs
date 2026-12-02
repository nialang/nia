// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::ProviderDemand;
use nia_defs::DefKind;
use nia_executable_facts::{ExecutableModuleRefs, ReachableModuleInput};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

pub(super) struct ExecutableCheckCaches {
    pub(super) array_lengths:
        Arc<Mutex<HashMap<ExecutableArrayLengthCacheKey, nia_const_check::ConstArrayLengths>>>,
    pub(super) reachability_function_signatures:
        Arc<Mutex<HashMap<GlobalDefId, std::sync::Arc<ProgramFunctionSignature>>>>,
    pub(super) body_function_signatures: Arc<Mutex<HashMap<GlobalDefId, ProgramFunctionSignature>>>,
    pub(super) global_initializers: Arc<
        Mutex<
            HashMap<ExecutableGlobalInitializerCacheKey, Option<nia_const_ir::ResolvedConstExpr>>,
        >,
    >,
    pub(super) const_modules: Arc<Mutex<HashMap<ModuleId, ConstModuleLowering>>>,
    pub(super) fact_layouts: Arc<Mutex<HashMap<ModuleId, ExecutableFactLayoutCacheEntry>>>,
    pub(super) observed_value_ref_functions: RefCell<HashSet<GlobalDefId>>,
    pub(super) observed_value_ref_globals: RefCell<HashSet<GlobalDefId>>,
}

impl Default for ExecutableCheckCaches {
    fn default() -> Self {
        Self {
            array_lengths: Arc::new(Mutex::new(HashMap::new())),
            reachability_function_signatures: Arc::new(Mutex::new(HashMap::new())),
            body_function_signatures: Arc::new(Mutex::new(HashMap::new())),
            global_initializers: Arc::new(Mutex::new(HashMap::new())),
            const_modules: Arc::new(Mutex::new(HashMap::new())),
            fact_layouts: Arc::new(Mutex::new(HashMap::new())),
            observed_value_ref_functions: RefCell::new(HashSet::new()),
            observed_value_ref_globals: RefCell::new(HashSet::new()),
        }
    }
}

impl ExecutableCheckCaches {
    fn retain_modules(&mut self, modules: &HashSet<ModuleId>) {
        self.array_lengths
            .lock()
            .retain(|key, _| modules.contains(&key.module_id));
        self.reachability_function_signatures
            .lock()
            .retain(|def_id, _| modules.contains(&def_id.module_id));
        self.body_function_signatures
            .lock()
            .retain(|def_id, _| modules.contains(&def_id.module_id));
        self.global_initializers
            .lock()
            .retain(|key, _| modules.contains(&key.global_id.module_id));
        self.const_modules
            .lock()
            .retain(|module_id, _| modules.contains(module_id));
        self.fact_layouts
            .lock()
            .retain(|module_id, _| modules.contains(module_id));
        self.observed_value_ref_functions
            .get_mut()
            .retain(|def_id| modules.contains(&def_id.module_id));
        self.observed_value_ref_globals
            .get_mut()
            .retain(|def_id| modules.contains(&def_id.module_id));
    }
}

#[derive(Clone)]
pub(super) struct ExecutableFactModuleState {
    pub(super) module_id: ModuleId,
    pub(super) defs: Arc<DefCollection>,
    pub(super) active_item_tree: Arc<nia_item_tree::ActiveModuleItemTree>,
    pub(super) source_text: Arc<str>,
    pub(super) locals: Arc<nia_local_resolve::LocalResolution>,
    pub(super) body_ir: nia_body_ir::BodyIr,
    pub(super) static_init_refs: HashMap<GlobalDefId, nia_function_ir::FunctionBodyRefs>,
    pub(super) semantic_facts: nia_sema_ir::SemanticFacts,
    pub(super) global_type_issues:
        HashMap<GlobalDefId, nia_item_signatures::ProgramGlobalTypeIssue>,
    pub(super) body_check_rejections: nia_const_check::BodyCheckRejections,
    pub(super) provider_demands: HashSet<ProviderDemand>,
    pub(super) provider_demands_by_function: HashMap<GlobalDefId, HashSet<ProviderDemand>>,
    pub(super) unowned_provider_demands: HashSet<ProviderDemand>,
    pub(super) executable_refs: ExecutableModuleRefs,
    pub(super) checked_functions: Arc<HashSet<GlobalDefId>>,
    pub(super) checked_globals: HashSet<GlobalDefId>,
    pub(super) diagnostic_owners: Vec<Option<GlobalDefId>>,
    pub(super) diagnostics: Vec<nia_diagnostic::Diagnostic>,
    pub(super) verified_lowerings: Arc<HashSet<GlobalDefId>>,
    prechecked_snapshot: Option<Arc<nia_body_check::PrecheckedBodyCheck>>,
}

pub(super) struct UnchangedBodyRetention {
    pub(super) functions: HashMap<GlobalDefId, nia_sema_ir::FunctionSemanticFacts>,
    pub(super) defs: Arc<DefCollection>,
    pub(super) active_item_tree: Arc<nia_item_tree::ActiveModuleItemTree>,
    pub(super) source_text: Arc<str>,
    pub(super) locals: Arc<nia_local_resolve::LocalResolution>,
}

#[derive(Default)]
pub(super) struct ExecutableFactSession {
    pub(super) epoch: Option<ExecutableFactEpoch>,
    pub(super) module_versions: HashMap<ModuleId, nia_source::SourceVersion>,
    pub(super) modules: HashMap<ModuleId, ExecutableFactModuleState>,
    pub(super) reachability: nia_executable_reachability::IncrementalExecutableReachability,
    pub(super) caches: ExecutableCheckCaches,
    pub(super) applied_provider_fact_revision: Option<crate::ProviderFactRevision>,
    pub(super) applied_provider_changes: HashSet<ProviderDemand>,
    pub(super) applied_body_activations: HashSet<nia_imports::StableModuleKey>,
    /// Value-reference edges already derived from unchanged checked items.
    /// These are session state because executable provider discovery can invoke
    /// the same reachability query repeatedly while settling one worklist.
    pub(super) value_ref_scanned_functions: HashSet<GlobalDefId>,
    pub(super) value_ref_scanned_globals: HashSet<GlobalDefId>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ProviderFactInvalidationStats {
    pub(super) changes: usize,
    pub(super) invalidating_changes: usize,
    pub(super) discarded_modules: usize,
    pub(super) invalidated_functions: usize,
    pub(super) reset_reachability: bool,
    pub(super) reset_session: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ModuleVersionSyncStats {
    pub(super) added_modules: usize,
    pub(super) removed_or_changed_modules: usize,
    pub(super) discarded_diagnostic_modules: usize,
    pub(super) discarded_functions: usize,
    pub(super) reused_unchanged_modules: usize,
    pub(super) reused_unchanged_functions: usize,
    pub(super) reset_reachability: bool,
}

impl ExecutableFactSession {
    fn reset_reachability(&mut self) {
        self.reachability = Default::default();
        // A scan records edges in the current reachability set. After dropping
        // that set, unchecked items must contribute their edges again.
        self.value_ref_scanned_functions.clear();
        self.value_ref_scanned_globals.clear();
    }

    pub(super) fn enter_epoch(&mut self, epoch: &ExecutableFactEpoch) {
        if self.epoch.as_ref() == Some(epoch) {
            return;
        }
        *self = Self {
            epoch: Some(epoch.clone()),
            ..Self::default()
        };
    }

    pub(super) fn synchronize_module_versions(
        &mut self,
        module_versions: &HashMap<ModuleId, nia_source::SourceVersion>,
        precise_provider_changes_applied: bool,
        mut unchanged_bodies: HashMap<ModuleId, UnchangedBodyRetention>,
    ) -> ModuleVersionSyncStats {
        if self.module_versions == *module_versions {
            return ModuleVersionSyncStats::default();
        }
        let mut stats = ModuleVersionSyncStats {
            added_modules: module_versions
                .keys()
                .filter(|module_id| !self.module_versions.contains_key(module_id))
                .count(),
            removed_or_changed_modules: self
                .module_versions
                .iter()
                .filter(|(module_id, version)| module_versions.get(module_id) != Some(*version))
                .count(),
            ..ModuleVersionSyncStats::default()
        };
        let additive_growth = self
            .module_versions
            .iter()
            .all(|(module_id, version)| module_versions.get(module_id) == Some(version));
        // Without a tracked grammar revision, a changed source can change the
        // type or constant value observed by any other module.
        let preserve_cross_module_facts = additive_growth
            || self
                .epoch
                .as_ref()
                .is_some_and(|epoch| epoch.tracks_source_grammar);
        let mut retained_modules = self
            .module_versions
            .iter()
            .filter_map(|(module_id, version)| {
                (module_versions.get(module_id) == Some(version)).then_some(*module_id)
            })
            .collect::<HashSet<_>>();
        let module_count = self.modules.len();
        // Provider-driven additive growth has already invalidated the exact
        // functions that requested the new facts. Other graph transitions must
        // remain conservative because unchanged source can still observe them.
        let discard_diagnostic_modules = !additive_growth || !precise_provider_changes_applied;
        self.modules.retain(|module_id, state| {
            let source_retained = retained_modules.contains(module_id);
            let unchanged = preserve_cross_module_facts && source_retained;
            let unchanged_bodies = unchanged_bodies.remove(module_id);
            let retained = preserve_cross_module_facts
                && ((unchanged && (!discard_diagnostic_modules || state.diagnostics.is_empty()))
                    || unchanged_bodies.is_some());
            if !retained {
                stats.discarded_functions += state.checked_functions.len();
                if preserve_cross_module_facts && source_retained {
                    stats.discarded_diagnostic_modules += 1;
                }
            } else if let Some(unchanged_bodies) = unchanged_bodies {
                stats.reused_unchanged_modules += 1;
                stats.reused_unchanged_functions += unchanged_bodies.functions.len();
                let before = state.checked_functions.len();
                state.retain_unchanged_function_bodies(unchanged_bodies);
                stats.discarded_functions += before.saturating_sub(state.checked_functions.len());
                if before != state.checked_functions.len() {
                    stats.discarded_diagnostic_modules += 1;
                }
            } else {
                state.clear_verified_lowerings();
            }
            retained
        });
        if !additive_growth || self.modules.len() != module_count {
            self.reset_reachability();
            stats.reset_reachability = true;
        }
        retained_modules.retain(|module_id| self.modules.contains_key(module_id));
        self.caches.retain_modules(&retained_modules);
        self.value_ref_scanned_functions
            .retain(|def_id| retained_modules.contains(&def_id.module_id));
        self.value_ref_scanned_globals
            .retain(|def_id| retained_modules.contains(&def_id.module_id));
        self.module_versions = module_versions.clone();
        stats
    }

    pub(super) fn can_preserve_diagnostic_facts_for_provider_growth(
        &self,
        worklist: &crate::ProviderFactSnapshot,
        module_versions: &HashMap<ModuleId, nia_source::SourceVersion>,
    ) -> bool {
        self.module_versions != *module_versions
            && self
                .module_versions
                .iter()
                .all(|(module_id, version)| module_versions.get(module_id) == Some(version))
            && !self
                .applied_provider_fact_revision
                .is_some_and(|previous| worklist.reset_revision().is_newer_than(previous))
            && worklist
                .demands()
                .difference(&self.applied_provider_changes)
                .any(provider_change_invalidates_facts)
    }

    pub(super) fn apply_body_activation_worklist(&mut self, worklist: &BodyActivationWorklist) {
        let pending_activations = worklist
            .modules
            .iter()
            .filter(|(stable_key, _)| !self.applied_body_activations.contains(*stable_key))
            .map(|(stable_key, module_id)| (stable_key.clone(), *module_id))
            .collect::<Vec<_>>();
        if pending_activations.is_empty() {
            return;
        }
        for state in self.modules.values_mut() {
            state.clear_verified_lowerings();
        }
        let pending_module_ids = pending_activations
            .iter()
            .map(|(_, module_id)| *module_id)
            .collect::<HashSet<_>>();
        if pending_module_ids
            .iter()
            .any(|module_id| self.modules.contains_key(module_id))
            || self
                .value_ref_scanned_functions
                .iter()
                .chain(&self.value_ref_scanned_globals)
                .any(|def| pending_module_ids.contains(&def.module_id))
        {
            self.reset_reachability();
        }
        let mut retained_modules = HashSet::new();
        self.modules.retain(|module_id, _| {
            let retained = !pending_module_ids.contains(module_id);
            if retained {
                retained_modules.insert(*module_id);
            }
            retained
        });
        self.caches.retain_modules(&retained_modules);
        self.applied_body_activations.extend(
            pending_activations
                .into_iter()
                .map(|(stable_key, _)| stable_key),
        );
    }

    pub(super) fn apply_provider_fact_worklist(
        &mut self,
        worklist: &crate::ProviderFactSnapshot,
        type_store: &nia_ty::TypeStore,
    ) -> ProviderFactInvalidationStats {
        if self.applied_provider_fact_revision == Some(worklist.revision()) {
            return ProviderFactInvalidationStats::default();
        }
        let reset = self
            .applied_provider_fact_revision
            .is_some_and(|previous| worklist.reset_revision().is_newer_than(previous));
        if reset {
            let epoch = self.epoch.clone();
            *self = Self {
                epoch,
                ..Self::default()
            };
        }
        let pending_changes = worklist
            .demands()
            .symmetric_difference(&self.applied_provider_changes)
            .cloned()
            .collect::<HashSet<_>>();
        let mut stats = ProviderFactInvalidationStats {
            changes: pending_changes.len(),
            invalidating_changes: pending_changes
                .iter()
                .filter(|demand| provider_change_invalidates_facts(demand))
                .count(),
            reset_reachability: reset,
            reset_session: reset,
            ..ProviderFactInvalidationStats::default()
        };
        if !pending_changes.is_empty() {
            let mut invalidates_reachability = false;
            let mut retained_modules = HashSet::new();
            self.modules.retain(|module_id, state| {
                let checked_functions = state.checked_functions.len();
                let retained = state.invalidate_provider_changes(&pending_changes, type_store);
                if retained {
                    retained_modules.insert(*module_id);
                    stats.invalidated_functions +=
                        checked_functions.saturating_sub(state.checked_functions.len());
                } else {
                    stats.discarded_modules += 1;
                    stats.invalidated_functions += checked_functions;
                }
                invalidates_reachability |=
                    !retained || checked_functions != state.checked_functions.len();
                if !retained || checked_functions != state.checked_functions.len() {
                    self.caches.fact_layouts.lock().remove(module_id);
                }
                retained
            });
            if invalidates_reachability {
                self.reset_reachability();
                stats.reset_reachability = true;
            }
            self.caches.retain_modules(&retained_modules);
            self.value_ref_scanned_functions.retain(|def_id| {
                self.modules
                    .get(&def_id.module_id)
                    .is_some_and(|state| state.checked_functions.contains(def_id))
            });
            self.value_ref_scanned_globals.retain(|def_id| {
                self.modules
                    .get(&def_id.module_id)
                    .is_some_and(|state| state.checked_globals.contains(def_id))
            });
        }
        self.applied_provider_changes.clone_from(worklist.demands());
        self.applied_provider_fact_revision = Some(worklist.revision());
        stats
    }
}

impl ExecutableFactModuleState {
    pub(super) fn record_verified_lowerings(&mut self, module: &CheckedModule) {
        // Lowering can add diagnostics and refine facts. Reuse only a completed
        // lowering whose observable facts already match the reachability facts.
        let verified = Arc::make_mut(&mut self.verified_lowerings);
        let previous = verified.len();
        verified.extend(module.body_ir.function_bodies.keys().copied().filter(|id| {
            self.semantic_facts
                .function_facts
                .get(id)
                .is_some_and(|facts| module.semantic_facts.function_facts.get(id) == Some(facts))
        }));
        if verified.len() != previous {
            self.prechecked_snapshot = None;
        }
    }

    fn clear_verified_lowerings(&mut self) {
        if !self.verified_lowerings.is_empty() {
            self.verified_lowerings = Arc::default();
            self.prechecked_snapshot = None;
        }
    }

    fn retain_unchanged_function_bodies(&mut self, retained: UnchangedBodyRetention) {
        debug_assert!(self.body_ir.function_bodies.is_empty());
        self.checked_functions = Arc::new(retained.functions.keys().copied().collect());
        Arc::make_mut(&mut self.verified_lowerings)
            .retain(|function| self.checked_functions.contains(function));
        self.executable_refs
            .functions
            .retain(|function, _| self.checked_functions.contains(function));
        self.semantic_facts =
            nia_sema_ir::SemanticFacts::with_node_store(self.semantic_facts.node_store());
        self.semantic_facts.function_facts = retained.functions;
        self.provider_demands_by_function.clear();
        self.rebuild_provider_demands();
        self.body_check_rejections.functions.clear();
        self.diagnostics.clear();
        self.diagnostic_owners.clear();
        self.defs = retained.defs;
        self.active_item_tree = retained.active_item_tree;
        self.source_text = retained.source_text;
        self.locals = retained.locals;
        self.prechecked_snapshot = None;
    }

    pub(super) fn invalidate_provider_changes(
        &mut self,
        provider_changes: &HashSet<ProviderDemand>,
        type_store: &nia_ty::TypeStore,
    ) -> bool {
        self.clear_verified_lowerings();
        if self.unowned_provider_demands.iter().any(|demand| {
            provider_change_invalidates_facts(demand) && provider_changes.contains(demand)
        }) {
            return false;
        }
        let invalidated_functions = self
            .provider_demands_by_function
            .iter()
            .filter(|(_, demands)| {
                demands.iter().any(|demand| {
                    provider_change_invalidates_facts(demand) && provider_changes.contains(demand)
                })
            })
            .map(|(function, _)| *function)
            .collect::<HashSet<_>>();
        if invalidated_functions.is_empty() {
            return true;
        }
        let checked_functions = Arc::make_mut(&mut self.checked_functions);
        for function in &invalidated_functions {
            self.body_ir.function_bodies.remove(function);
            self.semantic_facts.function_facts.remove(function);
            checked_functions.remove(function);
            self.provider_demands_by_function.remove(function);
        }
        self.prechecked_snapshot = None;
        let mut diagnostic_index = 0usize;
        self.diagnostics.retain(|_| {
            let retain = self
                .diagnostic_owners
                .get(diagnostic_index)
                .copied()
                .flatten()
                .is_none_or(|owner| !invalidated_functions.contains(&owner));
            diagnostic_index += 1;
            retain
        });
        self.diagnostic_owners
            .retain(|owner| owner.is_none_or(|owner| !invalidated_functions.contains(&owner)));
        let local_statics =
            self.defs
                .defs
                .iter()
                .filter_map(|(def_id, def)| {
                    let parent = def.parent.map(|parent| GlobalDefId {
                        module_id: self.module_id,
                        def_id: parent,
                    })?;
                    (def.kind == DefKind::Global && invalidated_functions.contains(&parent))
                        .then_some(GlobalDefId {
                            module_id: self.module_id,
                            def_id,
                        })
                })
                .collect::<Vec<_>>();
        for global in local_statics {
            self.body_ir.global_inits.remove(&global);
            self.static_init_refs.remove(&global);
            self.checked_globals.remove(&global);
        }
        self.rebuild_provider_demands();
        self.executable_refs = executable_module_refs_for_fact_state(self, type_store);
        true
    }

    fn rebuild_provider_demands(&mut self) {
        self.provider_demands = self.unowned_provider_demands.clone();
        self.provider_demands.extend(
            self.provider_demands_by_function
                .values()
                .flat_map(|demands| demands.iter().cloned()),
        );
    }

    pub(super) fn new(
        db: &QueryDb<CompilerContext>,
        module_id: ModuleId,
        body_check: BodyCheckWithResolutionInputs,
        checked_globals: HashSet<GlobalDefId>,
    ) -> QueryResult<Self> {
        let BodyCheckWithResolutionInputs {
            body_check,
            inputs,
            const_eval,
            ..
        } = body_check;
        let nia_body_check::BodyCheck {
            internal_error: _,
            ir,
            facts,
            global_type_issues,
            body_check_rejections,
            static_init_refs,
            provider_demands,
            provider_demands_by_function,
            mut unowned_provider_demands,
            checked_functions,
            diagnostic_owners,
            diagnostics,
        } = body_check;
        let mut provider_demands = Arc::unwrap_or_clone(provider_demands);
        if let Some(const_eval) = const_eval {
            unowned_provider_demands.extend(const_eval.provider_demands.iter().cloned());
            provider_demands.extend(const_eval.provider_demands.iter().cloned());
        }
        let mut state = Self {
            module_id,
            defs: full_module_defs_semantic(db, module_id)?,
            active_item_tree: Arc::clone(&db.get(FullActiveModuleItemTreeQuery(module_id))?),
            source_text: db
                .context()
                .loader_facts()
                .module_source_text(module_id)?
                .unwrap_or_else(|| Arc::from("")),
            locals: inputs.locals,
            body_ir: Arc::unwrap_or_clone(ir),
            static_init_refs,
            semantic_facts: Arc::unwrap_or_clone(facts),
            global_type_issues,
            body_check_rejections,
            provider_demands,
            provider_demands_by_function,
            unowned_provider_demands,
            executable_refs: ExecutableModuleRefs::default(),
            checked_functions: Arc::new(checked_functions),
            checked_globals,
            diagnostic_owners,
            diagnostics: Arc::unwrap_or_clone(diagnostics),
            verified_lowerings: Arc::default(),
            prechecked_snapshot: None,
        };
        state.executable_refs =
            executable_module_refs_for_fact_state(&state, &db.context().type_store);
        Ok(state)
    }

    pub(super) fn reachable_input<'a>(
        &'a self,
        type_store: &'a nia_ty::TypeStore,
    ) -> ReachableModuleInput<'a> {
        ReachableModuleInput {
            module_id: self.module_id,
            defs: &self.defs,
            type_store,
            body_ir: &self.body_ir,
            executable_refs: &self.executable_refs,
            semantic_facts: &self.semantic_facts,
        }
    }

    pub(super) fn prechecked_snapshot(&mut self) -> Arc<nia_body_check::PrecheckedBodyCheck> {
        Arc::clone(self.prechecked_snapshot.get_or_insert_with(|| {
            Arc::new(nia_body_check::PrecheckedBodyCheck {
                ir: self.body_ir.clone(),
                facts: self.semantic_facts.clone(),
                global_type_issues: self.global_type_issues.clone(),
                body_check_rejections: self.body_check_rejections.clone(),
                checked_functions: self.checked_functions.as_ref().clone(),
                verified_lowerings: Arc::clone(&self.verified_lowerings),
                diagnostic_owners: self.diagnostic_owners.clone(),
                diagnostics: self.diagnostics.clone(),
            })
        }))
    }

    pub(super) fn extend(
        &mut self,
        increment: BodyCheckWithResolutionInputs,
        checked_globals: HashSet<GlobalDefId>,
        type_store: &nia_ty::TypeStore,
    ) -> nia_ice::IceResult<()> {
        let BodyCheckWithResolutionInputs {
            body_check,
            inputs: _,
            const_eval,
            ..
        } = increment;
        let nia_body_check::BodyCheck {
            internal_error: _,
            ir,
            facts,
            global_type_issues,
            body_check_rejections,
            static_init_refs,
            provider_demands: _,
            provider_demands_by_function,
            unowned_provider_demands,
            checked_functions,
            diagnostic_owners,
            diagnostics,
        } = body_check;
        self.prechecked_snapshot = None;
        let mut ir = Arc::unwrap_or_clone(ir);
        let facts = Arc::unwrap_or_clone(facts);
        let executable_refs = executable_module_refs_for_increment(
            self.module_id,
            &self.defs,
            type_store,
            &ir,
            &facts,
            &static_init_refs,
        );
        self.body_ir
            .function_bodies
            .extend(ir.function_bodies.drain());
        if !ir.global_inits.is_empty() {
            return Err(nia_ice::Ice::new(
                "incremental executable body check unexpectedly produced global initializers",
            ));
        }
        self.static_init_refs.extend(static_init_refs);
        self.semantic_facts.extend(facts);
        self.global_type_issues.extend(global_type_issues);
        self.body_check_rejections.extend(&body_check_rejections);
        self.unowned_provider_demands
            .extend(unowned_provider_demands);
        if let Some(const_eval) = const_eval {
            self.unowned_provider_demands
                .extend(const_eval.provider_demands.iter().cloned());
        }
        for (function, demands) in provider_demands_by_function {
            self.provider_demands_by_function
                .entry(function)
                .or_default()
                .extend(demands);
        }
        self.diagnostic_owners.extend(diagnostic_owners);
        self.rebuild_provider_demands();
        self.executable_refs.extend(executable_refs);
        Arc::make_mut(&mut self.checked_functions).extend(checked_functions);
        self.checked_globals.extend(checked_globals);
        self.diagnostics.extend(Arc::unwrap_or_clone(diagnostics));
        Ok(())
    }
}

fn provider_change_invalidates_facts(demand: &ProviderDemand) -> bool {
    demand.request.invalidates_resolved_body_facts()
}

pub(super) fn unchecked_executable_items(
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
    module_id: ModuleId,
    fact_by_id: &HashMap<ModuleId, ExecutableFactModuleState>,
) -> (HashSet<GlobalDefId>, HashSet<GlobalDefId>) {
    let Some(items) = reachability_by_module.get(module_id) else {
        return (HashSet::new(), HashSet::new());
    };
    let already_checked_functions = fact_by_id
        .get(&module_id)
        .map(|state| &state.checked_functions);
    let already_checked_globals = fact_by_id
        .get(&module_id)
        .map(|state| &state.checked_globals);
    let functions = items
        .functions
        .iter()
        .copied()
        .filter(|def_id| already_checked_functions.is_none_or(|checked| !checked.contains(def_id)))
        .collect();
    let globals = items
        .globals
        .iter()
        .copied()
        .filter(|def_id| already_checked_globals.is_none_or(|checked| !checked.contains(def_id)))
        .collect();
    (functions, globals)
}

pub(super) fn executable_reachability_has_pending_body_items(
    db: &QueryDb<CompilerContext>,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
    module_id: ModuleId,
) -> QueryResult<bool> {
    let query_failure = RefCell::new(None);
    let has_pending = reachability_by_module.get(module_id).is_some_and(|items| {
        items.has_body_items(|def_id| match is_runtime_global_def(db, def_id) {
            Ok(is_runtime) => is_runtime,
            Err(error) => {
                let mut failure = query_failure.borrow_mut();
                if failure.is_none() {
                    *failure = Some(error);
                }
                false
            }
        })
    });
    match query_failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(has_pending),
    }
}

pub(super) fn executable_reachable_body_modules(
    db: &QueryDb<CompilerContext>,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
) -> QueryResult<HashSet<ModuleId>> {
    let query_failure = RefCell::new(None);
    let modules =
        reachability_by_module.reachable_body_modules(|def_id| {
            match is_runtime_global_def(db, def_id) {
                Ok(is_runtime) => is_runtime,
                Err(error) => {
                    let mut failure = query_failure.borrow_mut();
                    if failure.is_none() {
                        *failure = Some(error);
                    }
                    false
                }
            }
        });
    match query_failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(modules),
    }
}

pub(super) fn is_runtime_global_def(
    db: &QueryDb<CompilerContext>,
    def_id: GlobalDefId,
) -> QueryResult<bool> {
    Ok(module_defs_semantic(db, def_id.module_id)?
        .defs
        .get(def_id.def_id)
        .is_some_and(|def| def.kind == DefKind::Global))
}

fn executable_module_refs_for_fact_state(
    state: &ExecutableFactModuleState,
    type_store: &nia_ty::TypeStore,
) -> ExecutableModuleRefs {
    let input = state.reachable_input(type_store);
    let mut refs = nia_executable_facts::executable_module_refs_from_typed_ir(&input);
    refs.extend(nia_executable_facts::executable_module_refs_from_semantic_facts(&input));
    refs.extend(executable_module_refs_from_static_init_refs(
        &state.static_init_refs,
    ));
    refs
}

fn executable_module_refs_for_increment(
    module_id: ModuleId,
    defs: &DefCollection,
    type_store: &nia_ty::TypeStore,
    body_ir: &nia_body_ir::BodyIr,
    semantic_facts: &nia_sema_ir::SemanticFacts,
    static_init_refs: &HashMap<GlobalDefId, nia_function_ir::FunctionBodyRefs>,
) -> ExecutableModuleRefs {
    let empty_refs = ExecutableModuleRefs::default();
    let input = ReachableModuleInput {
        module_id,
        defs,
        type_store,
        body_ir,
        executable_refs: &empty_refs,
        semantic_facts,
    };
    let mut refs = nia_executable_facts::executable_module_refs_from_typed_ir(&input);
    refs.extend(nia_executable_facts::executable_module_refs_from_semantic_facts(&input));
    refs.extend(executable_module_refs_from_static_init_refs(
        static_init_refs,
    ));
    refs
}

fn executable_module_refs_from_static_init_refs(
    refs_by_global: &HashMap<GlobalDefId, nia_function_ir::FunctionBodyRefs>,
) -> ExecutableModuleRefs {
    ExecutableModuleRefs {
        functions: HashMap::new(),
        globals: refs_by_global
            .iter()
            .map(|(def_id, refs)| {
                (
                    *def_id,
                    nia_executable_facts::executable_item_refs_from_function_body_refs(refs),
                )
            })
            .collect(),
    }
}

pub(super) fn reachable_fact_module_inputs<'a>(
    fact_by_id: &'a HashMap<ModuleId, ExecutableFactModuleState>,
    type_store: &'a nia_ty::TypeStore,
) -> Vec<ReachableModuleInput<'a>> {
    fact_by_id
        .values()
        .map(|state| state.reachable_input(type_store))
        .collect()
}

pub(super) fn reachable_module_inputs_by_id<'a>(
    inputs: &'a [ReachableModuleInput<'a>],
) -> HashMap<ModuleId, ReachableModuleInput<'a>> {
    inputs
        .iter()
        .copied()
        .map(|input| (input.module_id, input))
        .collect()
}

pub(super) fn stale_executable_fact_modules(
    db: &QueryDb<CompilerContext>,
    parse_ok: &[ModuleId],
    reachability: &nia_executable_reachability::ExecutableReachability,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
    fact_by_id: &HashMap<ModuleId, ExecutableFactModuleState>,
) -> QueryResult<std::collections::VecDeque<ModuleId>> {
    let mut stale = std::collections::VecDeque::new();
    for module_id in parse_ok
        .iter()
        .copied()
        .filter(|module_id| reachability.modules().contains(module_id))
    {
        if executable_fact_module_is_stale(module_id, reachability_by_module, fact_by_id)
            && executable_reachability_has_pending_body_items(
                db,
                reachability_by_module,
                module_id,
            )?
        {
            stale.push_back(module_id);
        }
    }
    Ok(stale)
}

fn executable_fact_module_is_stale(
    module_id: ModuleId,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
    fact_by_id: &HashMap<ModuleId, ExecutableFactModuleState>,
) -> bool {
    let Some(items) = reachability_by_module.get(module_id) else {
        return false;
    };
    match fact_by_id.get(&module_id) {
        Some(state) => {
            items
                .functions
                .iter()
                .any(|def_id| !state.checked_functions.contains(def_id))
                || items
                    .globals
                    .iter()
                    .any(|def_id| !state.checked_globals.contains(def_id))
        }
        None => true,
    }
}
