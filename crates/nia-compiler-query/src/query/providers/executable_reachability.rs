// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
mod final_body;
pub(in crate::query) use final_body::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::query) struct ExecutableCheckRootsQuery;

#[derive(PartialEq)]
pub(in crate::query) struct ExecutableCheckRoots {
    parse_ok: Vec<ModuleId>,
    versions: HashMap<ModuleId, nia_source::SourceVersion>,
    entry: ModuleId,
    functions: Vec<GlobalDefId>,
    globals: Vec<GlobalDefId>,
}

impl QueryKey<CompilerContext> for ExecutableCheckRootsQuery {
    type Value = ExecutableCheckRoots;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "executable_check_roots"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let module_ids = db.get(AnalyzableModuleIdsQuery)?;
        let parse_ok = resolve_stable_module_sequence(db, &module_ids)?;
        let versions = parse_ok
            .iter()
            .copied()
            .map(|id| {
                db.get(ModuleSourceVersionQuery(id))
                    .map(|version| (id, *version))
            })
            .collect::<QueryResult<_>>()?;
        let roots = db.get(ExecutableRootModulesQuery)?;
        let (functions, globals) = executable_root_defs(db, roots.0, &roots.1, &parse_ok)?;
        Ok(ExecutableCheckRoots {
            parse_ok,
            versions,
            entry: roots.0,
            functions,
            globals,
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

pub(in crate::query) fn provide_executable_checked_module_facts(
    db: &QueryDb<CompilerContext>,
) -> QueryResult<ExecutableCheckedModuleFacts> {
    // Compute the fixed point before finalization takes the session scheduler.
    db.get(ExecutableReachabilityPlanQuery)?;
    time_provider(
        db.context().timings(),
        "executable_checked_module_facts",
        || match executable_check(db, ExecutableCheckProduct::Modules)? {
            ExecutableCheckOutput::Modules(set) => Ok(set),
            ExecutableCheckOutput::Plan(_) => Err(QueryError::internal(
                "module executable check returned a reachability plan",
            )),
        },
    )
}

pub(in crate::query) fn provide_executable_provider_demands(
    db: &QueryDb<CompilerContext>,
) -> QueryResult<ExecutableProviderDemands> {
    time_provider(
        db.context().timings(),
        "executable_provider_demands",
        || {
            let plan = db.get(ExecutableReachabilityPlanQuery)?;
            let mut demands = plan
                .demands
                .values()
                .flatten()
                .cloned()
                .collect::<HashSet<_>>();
            let checked = plan
                .checked
                .iter()
                .copied()
                .filter(|module| !plan.type_only.contains(module))
                .filter(|module| {
                    plan.selected
                        .get(module)
                        .is_some_and(|selection| selection.body)
                })
                .collect();
            let entry = db.get(ExecutableRootModulesQuery)?.0;
            let demand_source = db.get(ModulePathQuery(entry))?;
            demands.extend(executable_module_body_demands(
                db,
                checked,
                demand_source.as_ref(),
            )?);
            Ok(ExecutableProviderDemands {
                demands: demands.into_iter().collect(),
                type_only_modules: plan.type_only.clone(),
            })
        },
    )
}

#[derive(Clone, Copy)]
enum ExecutableCheckProduct {
    Reachability,
    Modules,
}

enum ExecutableCheckOutput {
    Plan(ExecutableReachabilityPlan),
    Modules(ExecutableCheckedModuleFacts),
}

struct QueryExecutableExtensionLookup<'a> {
    db: &'a QueryDb<CompilerContext>,
    failure: RefCell<Option<QueryError>>,
    trait_impls_by_trait:
        RefCell<HashMap<nia_ty::TraitId, Arc<ExtensionTraitImplsForTraitQueryValue>>>,
    trait_impl_index_by_trait:
        RefCell<HashMap<nia_ty::TraitId, nia_item_signatures::ProgramTraitImplIndex>>,
    trait_impl_position_by_key:
        RefCell<HashMap<(ModuleId, nia_ids::TraitImplId, nia_ty::TraitId), usize>>,
    module_ids_by_trait: RefCell<HashMap<nia_ty::TraitId, Vec<ModuleId>>>,
    methods_by_trait: RefCell<HashMap<nia_ty::TraitId, Vec<nia_defs::ExtensionMethod>>>,
    methods_by_trait_impl: RefCell<
        HashMap<(nia_ty::TraitId, ModuleId, nia_ids::TraitImplId), Vec<nia_defs::ExtensionMethod>>,
    >,
}

impl QueryExecutableExtensionLookup<'_> {
    fn new(db: &QueryDb<CompilerContext>) -> QueryExecutableExtensionLookup<'_> {
        QueryExecutableExtensionLookup {
            db,
            failure: RefCell::new(None),
            trait_impls_by_trait: RefCell::new(HashMap::new()),
            trait_impl_index_by_trait: RefCell::new(HashMap::new()),
            trait_impl_position_by_key: RefCell::new(HashMap::new()),
            module_ids_by_trait: RefCell::new(HashMap::new()),
            methods_by_trait: RefCell::new(HashMap::new()),
            methods_by_trait_impl: RefCell::new(HashMap::new()),
        }
    }

    fn take_failure(&self) -> Option<QueryError> {
        self.failure.borrow_mut().take()
    }

    fn ensure_trait_impls_for_trait(&self, trait_id: nia_ty::TraitId) {
        if self.trait_impls_by_trait.borrow().contains_key(&trait_id) {
            return;
        }
        let timings = self.db.context().timings();
        let trait_impls = time_provider(timings, "executable_extensions.trait_impls", || {
            capture_query_failure(
                &self.failure,
                self.db.get(ExtensionTraitImplsForTraitQuery(trait_id)),
            )
            .unwrap_or_else(|| {
                Arc::new(ExtensionTraitImplsForTraitQueryValue {
                    trait_impls: Vec::new(),
                })
            })
        });
        let trait_impl_index =
            time_provider(timings, "executable_extensions.trait_impl_index", || {
                nia_item_signatures::ProgramTraitImplIndex::new_with_type_store(
                    &trait_impls.trait_impls,
                    &self.db.context().type_store,
                )
            });
        time_provider(
            timings,
            "executable_extensions.trait_impl_positions",
            || {
                self.trait_impl_position_by_key.borrow_mut().extend(
                    trait_impls
                        .trait_impls
                        .iter()
                        .enumerate()
                        .map(|(index, signature)| {
                            (
                                (signature.module_id, signature.impl_id, signature.trait_id),
                                index,
                            )
                        }),
                );
            },
        );
        self.trait_impls_by_trait
            .borrow_mut()
            .insert(trait_id, trait_impls);
        self.trait_impl_index_by_trait
            .borrow_mut()
            .insert(trait_id, trait_impl_index);
    }

    fn with_trait_impls_for_trait(
        &self,
        trait_id: nia_ty::TraitId,
        f: &mut dyn FnMut(&[nia_item_signatures::ProgramTraitImplSignature]),
    ) {
        self.ensure_trait_impls_for_trait(trait_id);
        let trait_impls = self.trait_impls_by_trait.borrow();
        let trait_impls = trait_impls
            .get(&trait_id)
            .map(|facts| facts.trait_impls.as_slice())
            .unwrap_or(&[]);
        f(trait_impls);
    }

    fn module_ids_for_trait(&self, trait_id: nia_ty::TraitId) -> Vec<ModuleId> {
        if let Some(modules) = self.module_ids_by_trait.borrow().get(&trait_id) {
            return modules.clone();
        }
        let modules = time_provider(
            self.db.context().timings(),
            "executable_extensions.module_ids",
            || {
                let mut modules = Vec::new();
                self.with_trait_impls_for_trait(trait_id, &mut |trait_impls| {
                    modules.extend(
                        trait_impls
                            .iter()
                            .map(|impl_signature| impl_signature.module_id),
                    );
                });
                modules.sort();
                modules.dedup();
                modules
            },
        );
        self.module_ids_by_trait
            .borrow_mut()
            .insert(trait_id, modules.clone());
        modules
    }

    fn ensure_methods_for_trait(&self, trait_id: nia_ty::TraitId) {
        if self.methods_by_trait.borrow().contains_key(&trait_id) {
            return;
        }
        let timings = self.db.context().timings();
        let methods = time_provider(timings, "executable_extensions.methods", || {
            let mut seen = HashSet::new();
            let mut methods = Vec::new();
            for module_id in self.module_ids_for_trait(trait_id) {
                let Some(facts) = capture_query_failure(
                    &self.failure,
                    self.db.get(ExtensionProviderModuleFactsQuery(module_id)),
                ) else {
                    break;
                };
                methods.extend(
                    facts
                        .methods
                        .all_methods()
                        .filter(|method| method.trait_id == Some(trait_id))
                        .filter(|method| seen.insert(method.def_id))
                        .cloned(),
                );
            }
            methods
        });
        time_provider(timings, "executable_extensions.methods_by_impl", || {
            let mut by_impl = self.methods_by_trait_impl.borrow_mut();
            for method in &methods {
                by_impl
                    .entry((trait_id, method.def_id.module_id, method.impl_id))
                    .or_default()
                    .push(method.clone());
            }
        });
        self.methods_by_trait.borrow_mut().insert(trait_id, methods);
    }

    fn candidate_impl_keys_for_target(
        &self,
        trait_id: nia_ty::TraitId,
        target_ty: InternedTyId,
    ) -> Vec<(ModuleId, nia_ids::TraitImplId)> {
        self.ensure_trait_impls_for_trait(trait_id);
        let indexes = self.trait_impl_index_by_trait.borrow();
        let Some(index) = indexes.get(&trait_id) else {
            return Vec::new();
        };
        let mut candidate_indexes = index.indexes_for_trait_and_target(trait_id, target_ty);
        if let Some(nia_ty::TyKind::Pointer { elem, .. }) =
            self.db.context().type_store.get(target_ty)
        {
            candidate_indexes.extend(index.indexes_for_trait_and_target(trait_id, *elem));
        }
        candidate_indexes.sort_unstable();
        candidate_indexes.dedup();
        let trait_impls = self.trait_impls_by_trait.borrow();
        let Some(trait_impls) = trait_impls.get(&trait_id) else {
            return Vec::new();
        };
        candidate_indexes
            .into_iter()
            .filter_map(|index| trait_impls.trait_impls.get(index))
            .map(|signature| (signature.module_id, signature.impl_id))
            .collect()
    }
}

impl ExecutableExtensionLookup for QueryExecutableExtensionLookup<'_> {
    fn for_each_method_for_trait(
        &self,
        trait_id: nia_ty::TraitId,
        f: &mut dyn FnMut(&nia_defs::ExtensionMethod),
    ) {
        self.ensure_methods_for_trait(trait_id);
        let methods = self.methods_by_trait.borrow();
        if let Some(methods) = methods.get(&trait_id) {
            for method in methods {
                f(method);
            }
        }
    }

    fn for_each_method_for_trait_method(
        &self,
        trait_id: nia_ty::TraitId,
        method_name: &SymbolId,
        f: &mut dyn FnMut(&nia_defs::ExtensionMethod),
    ) {
        self.ensure_methods_for_trait(trait_id);
        let methods = self.methods_by_trait.borrow();
        if let Some(methods) = methods.get(&trait_id) {
            for method in methods.iter().filter(|method| method.name == *method_name) {
                f(method);
            }
        }
    }

    fn for_each_method_candidate_for_trait(
        &self,
        trait_id: nia_ty::TraitId,
        target_ty: InternedTyId,
        f: &mut dyn FnMut(&nia_defs::ExtensionMethod),
    ) {
        let candidates = self.candidate_impl_keys_for_target(trait_id, target_ty);
        self.ensure_methods_for_trait(trait_id);
        let methods = self.methods_by_trait_impl.borrow();
        for (module_id, impl_id) in candidates {
            if let Some(candidates) = methods.get(&(trait_id, module_id, impl_id)) {
                for method in candidates {
                    f(method);
                }
            }
        }
    }

    fn for_each_method_candidate_for_trait_method(
        &self,
        trait_id: nia_ty::TraitId,
        method_name: &SymbolId,
        target_ty: InternedTyId,
        f: &mut dyn FnMut(&nia_defs::ExtensionMethod),
    ) {
        let candidates = self.candidate_impl_keys_for_target(trait_id, target_ty);
        self.ensure_methods_for_trait(trait_id);
        let methods = self.methods_by_trait_impl.borrow();
        for (module_id, impl_id) in candidates {
            if let Some(candidates) = methods.get(&(trait_id, module_id, impl_id)) {
                for method in candidates
                    .iter()
                    .filter(|method| method.name == *method_name)
                {
                    f(method);
                }
            }
        }
    }

    fn with_where_predicates_for_def(
        &self,
        def_id: GlobalDefId,
        f: &mut dyn FnMut(&[nia_defs::WherePredicateSignature]),
    ) {
        let method =
            capture_query_failure(&self.failure, self.db.get(ExtensionMethodByIdQuery(def_id)));
        let predicates = method
            .as_ref()
            .and_then(|method| method.method.as_ref())
            .map(|method| method.where_predicates.as_slice())
            .unwrap_or(&[]);
        f(predicates);
    }

    fn with_const_generics_for_def(&self, def_id: GlobalDefId, f: &mut dyn FnMut(&[SymbolId])) {
        let method =
            capture_query_failure(&self.failure, self.db.get(ExtensionMethodByIdQuery(def_id)));
        let generics = method
            .as_ref()
            .and_then(|method| method.method.as_ref())
            .map(|method| method.effective_const_generics.as_slice())
            .unwrap_or(&[]);
        f(generics);
    }

    fn with_trait_impl_for_method(
        &self,
        method: &nia_defs::ExtensionMethod,
        trait_id: nia_ty::TraitId,
        f: &mut dyn FnMut(&nia_item_signatures::ProgramTraitImplSignature),
    ) -> bool {
        self.ensure_trait_impls_for_trait(trait_id);
        let Some(position) = self
            .trait_impl_position_by_key
            .borrow()
            .get(&(method.def_id.module_id, method.impl_id, trait_id))
            .copied()
        else {
            return false;
        };
        let trait_impls = self.trait_impls_by_trait.borrow();
        let Some(signature) = trait_impls
            .get(&trait_id)
            .and_then(|facts| facts.trait_impls.get(position))
        else {
            return false;
        };
        f(signature);
        true
    }
}

struct ExecutableBodyCheckBatchItem {
    module_id: ModuleId,
    checked_functions: HashSet<GlobalDefId>,
}

struct PreparedExecutableBodyCheck {
    module_id: ModuleId,
    module_functions: HashSet<GlobalDefId>,
    module_globals: HashSet<GlobalDefId>,
    already_checked_functions: Option<Arc<HashSet<GlobalDefId>>>,
    already_checked_globals: Option<HashSet<GlobalDefId>>,
    seed: Option<InferredModuleValueTypes>,
    reachable_functions: Arc<HashSet<GlobalDefId>>,
    reachable_globals: Arc<HashSet<GlobalDefId>>,
    reachable_body_modules: Arc<HashSet<ModuleId>>,
    module_has_reachable_body_items: bool,
}

#[derive(Clone)]
struct ExecutableBodyCheckCacheHandles {
    array_lengths:
        Arc<Mutex<HashMap<ExecutableArrayLengthCacheKey, nia_const_check::ConstArrayLengths>>>,
    fact_layouts: Arc<Mutex<HashMap<ModuleId, ExecutableFactLayoutCacheEntry>>>,
    global_initializers: Arc<
        Mutex<
            HashMap<ExecutableGlobalInitializerCacheKey, Option<nia_const_ir::ResolvedConstExpr>>,
        >,
    >,
    const_modules: Arc<Mutex<HashMap<ModuleId, ConstModuleLowering>>>,
    body_function_signatures: Arc<Mutex<HashMap<GlobalDefId, ProgramFunctionSignature>>>,
}

impl From<&ExecutableCheckCaches> for ExecutableBodyCheckCacheHandles {
    fn from(caches: &ExecutableCheckCaches) -> Self {
        Self {
            array_lengths: Arc::clone(&caches.array_lengths),
            fact_layouts: Arc::clone(&caches.fact_layouts),
            global_initializers: Arc::clone(&caches.global_initializers),
            const_modules: Arc::clone(&caches.const_modules),
            body_function_signatures: Arc::clone(&caches.body_function_signatures),
        }
    }
}

struct ExecutableBodyCheckResult {
    module_id: ModuleId,
    module_globals: HashSet<GlobalDefId>,
    checked_functions: HashSet<GlobalDefId>,
    body_check: BodyCheckWithResolutionInputs,
}

fn executable_body_check_for_prepared_module(
    db: &QueryDb<CompilerContext>,
    request: PreparedExecutableBodyCheck,
    caches: ExecutableBodyCheckCacheHandles,
) -> QueryResult<ExecutableBodyCheckResult> {
    let PreparedExecutableBodyCheck {
        module_id,
        module_functions,
        module_globals,
        already_checked_functions,
        already_checked_globals,
        seed,
        reachable_functions,
        reachable_globals,
        reachable_body_modules,
        module_has_reachable_body_items,
    } = request;
    let body_modules = ReachableBodyModules::new(&reachable_body_modules);
    let body_modules = if module_has_reachable_body_items {
        body_modules.with_extra(module_id)
    } else {
        body_modules
    };
    let filter = nia_body_check::BodyCheckFilter::ReachableItems {
        functions: &module_functions,
        globals: &module_globals,
        already_checked_functions: already_checked_functions.as_deref(),
        already_checked_globals: already_checked_globals.as_ref(),
    };
    let seed = seed.as_ref().map(|seed| nia_body_check::BodyCheckSeed {
        global_types: &seed.global_types,
        const_types: &seed.const_types,
        global_type_issues: Some(&seed.global_type_issues),
    });
    let layouts = time_provider(
        db.context().timings(),
        "executable_checked_modules.module_layouts",
        || -> QueryResult<_> {
            executable_layouts_for_reachable_items(
                db,
                module_id,
                &reachable_functions,
                &reachable_globals,
                ExecutableLayoutCaches {
                    array_lengths: Some(&caches.array_lengths),
                    fact_layouts: Some(&caches.fact_layouts),
                },
                None,
                Some(body_modules),
            )
        },
    )?;
    let resolution_inputs = db.get(FullBodyResolutionInputsQuery(module_id))?;
    let program_layout_cache = RefCell::new(HashMap::from([(module_id, layouts.clone())]));
    let program_layout_failure = RefCell::new(None);
    let raw_program_layouts = executable_program_layouts(
        db,
        (&program_layout_cache, &program_layout_failure),
        &reachable_functions,
        &reachable_globals,
        Some(&caches.array_lengths),
        None,
        Some(body_modules),
    );
    let program_layouts = |module_id| {
        time_provider(
            db.context().timings(),
            "executable_checked_modules.program_layout_lookup",
            || raw_program_layouts(module_id),
        )
    };
    let body_check = time_module_provider(db, "executable_fact_check", module_id, || {
        body_check_with_filter_and_layouts_with_inputs(
            db,
            ExecutableBodyCheckInput {
                module_id,
                filter,
                layouts: Some(Arc::clone(&layouts.semantic)),
                program_layouts_override: Some(&program_layouts),
                fact_mode: ExecutableFactMode::executable(body_modules),
                resolution_inputs: Some(resolution_inputs.as_ref().clone()),
                seed,
                global_initializer_cache: Some(&caches.global_initializers),
                const_module_cache: Some(&caches.const_modules),
                const_inputs: None,
                program_function_signature_cache: Some(&caches.body_function_signatures),
                product: nia_body_check::BodyCheckProduct::FactsOnly,
                prechecked: None,
            },
        )
    });
    drop(raw_program_layouts);
    let body_check = body_check?;
    if let Some(error) = program_layout_failure.into_inner() {
        return Err(error);
    }
    let checked_functions = body_check.body_check.checked_functions.clone();
    Ok(ExecutableBodyCheckResult {
        module_id,
        module_globals,
        checked_functions,
        body_check,
    })
}

fn executable_check(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
) -> QueryResult<ExecutableCheckOutput> {
    let non_function_signatures = matches!(product, ExecutableCheckProduct::Modules)
        .then(|| executable_program_non_function_signatures(db))
        .transpose()?;
    let _scheduler = db.context().executable_fact_scheduler.lock();
    let session = std::mem::take(&mut *db.context().executable_fact_session.lock());
    let (output, session) =
        executable_check_in_session(db, product, session, non_function_signatures);
    *db.context().executable_fact_session.lock() = session;
    output
}

pub(in crate::query) fn prepare_unchanged_body_retention(
    db: &QueryDb<CompilerContext>,
    session: &ExecutableFactSession,
    module_versions: &HashMap<ModuleId, nia_source::SourceVersion>,
    tracks_source_grammar: bool,
    provider_facts: &crate::ProviderFactSnapshot,
    body_activations: &BodyActivationWorklist,
) -> QueryResult<HashMap<ModuleId, UnchangedBodyRetention>> {
    if !tracks_source_grammar
        || session.module_versions.len() != module_versions.len()
        || provider_facts.demands() != &session.applied_provider_changes
        || session
            .applied_provider_fact_revision
            .is_some_and(|revision| provider_facts.reset_revision().is_newer_than(revision))
        || body_activations.modules.len() != session.applied_body_activations.len()
        || body_activations
            .modules
            .keys()
            .any(|key| !session.applied_body_activations.contains(key))
    {
        return Ok(HashMap::new());
    }
    let mut changed_modules = session
        .module_versions
        .iter()
        .filter(|(module, version)| module_versions.get(module) != Some(*version));
    let Some((&module_id, old_version)) = changed_modules.next() else {
        return Ok(HashMap::new());
    };
    let Some(&version) = module_versions.get(&module_id) else {
        return Ok(HashMap::new());
    };
    if changed_modules.next().is_some() || old_version.id != version.id {
        return Ok(HashMap::new());
    }
    let Some(previous) = session.modules.get(&module_id) else {
        return Ok(HashMap::new());
    };
    // The session holds facts used to plan reachability. Its final typed IR
    // is lowered separately, so source locations come from the current AST.
    if !previous.checked_globals.is_empty()
        || !previous.body_ir.function_bodies.is_empty()
        || !previous.body_ir.global_inits.is_empty()
        || !previous.unowned_provider_demands.is_empty()
        || !previous.global_type_issues.is_empty()
        || !previous.body_check_rejections.initializers.is_empty()
        || previous.diagnostic_owners.len() != previous.diagnostics.len()
        || previous.diagnostic_owners.iter().any(Option::is_none)
    {
        return Ok(HashMap::new());
    }

    let active_item_tree = Arc::clone(&db.get(FullActiveModuleItemTreeQuery(module_id))?);
    if !previous.active_item_tree.declaration_eq(&active_item_tree)
        || active_item_tree.items.iter().any(|item| {
            !matches!(
                item.kind,
                nia_item_tree::ItemTreeNodeKind::Function(_)
                    | nia_item_tree::ItemTreeNodeKind::Using(_)
            )
        })
    {
        return Ok(HashMap::new());
    }
    let Some(source_text) = db.context().loader_facts().module_source_text(module_id)? else {
        return Ok(HashMap::new());
    };
    let edit = nia_syntax::TextEdit::between(&previous.source_text, &source_text);
    let defs = full_module_defs_semantic(db, module_id)?;
    if [&previous.defs, &defs].iter().any(|defs| {
        defs.defs
            .iter()
            .any(|(_, def)| def.kind == nia_defs::DefKind::Global)
    }) {
        return Ok(HashMap::new());
    }
    let old_functions = function_items_by_global_id(&previous.active_item_tree, &previous.defs);
    let new_functions = function_items_by_global_id(&active_item_tree, &defs);
    if old_functions.len() != new_functions.len()
        || old_functions
            .keys()
            .any(|id| !new_functions.contains_key(id))
    {
        return Ok(HashMap::new());
    }
    // Restrict the edit to one runtime body in both trees. Text and item
    // position checks then prove that the other functions' child paths remain
    // valid, and that neither declarations nor const bodies were edited.
    let replacement_end = edit.span.start + edit.replacement.len();
    let edited_function = old_functions.iter().find_map(|(id, old)| {
        let old_body = old.body.as_ref()?;
        let new_body = new_functions[id].body.as_ref()?;
        (!old.is_const
            && old_body.span.start < edit.span.start
            && edit.span.end < old_body.span.end
            && new_body.span.start < edit.span.start
            && replacement_end < new_body.span.end)
            .then_some(*id)
    });
    let Some(edited_function) = edited_function else {
        return Ok(HashMap::new());
    };

    // Const expression handles can be embedded in interned types. They carry
    // a source revision, so these products need fresh type facts.
    if !db
        .get(TypeLoweringQuery(module_id))?
        .semantic
        .const_exprs
        .is_empty()
    {
        return Ok(HashMap::new());
    }
    let map_node = |key: nia_node_id::VersionedNodeKey| {
        key.with_source_edit(version.revision, edit.span, edit.replacement.len())
    };
    let resolution = db.get(FullBodyResolutionInputsQuery(module_id))?;
    let local_defs = &resolution.locals.node_local_defs;
    let mut local_ids = vec![None; previous.locals.locals.len()];
    for (key, &old_id) in previous.locals.node_local_defs.iter() {
        let Some(new_id) = local_defs.get(&map_node(key)) else {
            continue;
        };
        local_ids[old_id.0 as usize] = Some(*new_id);
    }
    let diagnosed = previous
        .diagnostic_owners
        .iter()
        .copied()
        .flatten()
        .collect::<HashSet<_>>();
    let functions = previous
        .semantic_facts
        .function_facts
        .iter()
        .filter_map(|(&id, facts)| {
            let old = old_functions.get(&id)?;
            let new = new_functions.get(&id)?;
            if id == edited_function
                || old.is_const
                || old.body.is_none()
                || !old.generics.is_empty()
                || diagnosed.contains(&id)
                || previous.body_check_rejections.functions.contains(&id)
                || !previous.checked_functions.contains(&id)
                || map_node(old.node_key.clone()) != new.node_key
                || old
                    .span
                    .shifted_after_edit(edit.span, edit.replacement.len())
                    != new.span
                || previous.source_text.get(old.span.start..old.span.end)?
                    != source_text.get(new.span.start..new.span.end)?
                || !function_facts_can_cross_source_edit(previous, id, facts)
            {
                return None;
            }
            let facts = facts.remap_source(map_node, |id| {
                local_ids.get(id.0 as usize).copied().flatten()
            })?;
            Some((id, facts))
        })
        .collect::<HashMap<_, _>>();
    if functions.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(HashMap::from([(
        module_id,
        UnchangedBodyRetention {
            functions,
            defs,
            active_item_tree,
            source_text,
            locals: Arc::clone(&resolution.locals),
        },
    )]))
}

fn function_facts_can_cross_source_edit(
    module: &ExecutableFactModuleState,
    function: GlobalDefId,
    facts: &nia_sema_ir::FunctionSemanticFacts,
) -> bool {
    facts.generic_instantiations.is_empty()
        && facts.node_array_repeat_counts.is_empty()
        && facts.node_associated_const_projections.is_empty()
        && module
            .provider_demands_by_function
            .get(&function)
            .is_none_or(HashSet::is_empty)
        && facts.global_value_uses.iter().all(|reference| {
            reference.module_id == module.module_id
                && module
                    .defs
                    .defs
                    .get(reference.def_id)
                    .is_some_and(|definition| definition.kind == nia_defs::DefKind::Function)
        })
        && facts
            .node_function_references
            .values()
            .all(|reference| reference.args.is_empty() && reference.const_args.is_empty())
        && facts.node_resolved_calls.values().all(|call| {
            matches!(
                call,
                nia_sema_ir::ResolvedCall::BuiltinFunction { .. }
                    | nia_sema_ir::ResolvedCall::Function(_)
                    | nia_sema_ir::ResolvedCall::BuiltinTraitMethod { .. }
                    | nia_sema_ir::ResolvedCall::BuiltinMethod { .. }
                    | nia_sema_ir::ResolvedCall::BuiltinTraitMethodCall { .. }
            )
        })
}

fn function_items_by_global_id<'a>(
    tree: &'a nia_item_tree::ActiveModuleItemTree,
    defs: &nia_defs::DefCollection,
) -> HashMap<GlobalDefId, &'a nia_ast::FunctionItem> {
    tree.items
        .iter()
        .filter_map(|item| {
            let nia_item_tree::ItemTreeNodeKind::Function(function) = &item.kind else {
                return None;
            };
            let def_id = defs.def_nodes.get(&function.node_key)?;
            Some((
                GlobalDefId {
                    module_id: defs.module_id,
                    def_id,
                },
                function,
            ))
        })
        .collect()
}

fn executable_check_in_session(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
    mut session: ExecutableFactSession,
    mut non_function_signatures: Option<ProgramExecutableNonFunctionSignatures>,
) -> (QueryResult<ExecutableCheckOutput>, ExecutableFactSession) {
    let initial_inputs = time_provider(
        db.context().timings(),
        "executable_checked_modules.initial_inputs",
        || {
            let provider_fact_worklist = db.get(ProviderFactWorklistQuery)?;
            let body_activation_worklist = db.get(BodyActivationWorklistQuery)?;
            let executable_fact_epoch = db.get(ExecutableFactEpochQuery)?;
            let roots = db.get(ExecutableCheckRootsQuery)?;
            Ok((
                provider_fact_worklist,
                body_activation_worklist,
                executable_fact_epoch,
                roots,
            ))
        },
    );
    let (provider_fact_worklist, body_activation_worklist, executable_fact_epoch, roots) =
        match initial_inputs {
            Ok(inputs) => inputs,
            Err(error) => return (Err(error), session),
        };
    let parse_ok = roots.parse_ok.as_slice();
    let module_versions = &roots.versions;
    let entry_module = roots.entry;
    if session
        .epoch
        .as_ref()
        .is_some_and(|previous| previous != executable_fact_epoch.as_ref())
    {
        emit_executable_check_counter(db, product, "epoch_session_resets", 1);
    }
    session.enter_epoch(&executable_fact_epoch);
    emit_executable_check_counter(
        db,
        product,
        "source_grammar_tracking_available",
        u64::from(executable_fact_epoch.tracks_source_grammar),
    );
    let unchanged_bodies = match prepare_unchanged_body_retention(
        db,
        &session,
        module_versions,
        executable_fact_epoch.tracks_source_grammar,
        &provider_fact_worklist,
        &body_activation_worklist,
    ) {
        Ok(retention) => retention,
        Err(error) => return (Err(error), session),
    };
    let precise_provider_growth = session.can_preserve_diagnostic_facts_for_provider_growth(
        &provider_fact_worklist,
        module_versions,
    );
    let (module_sync, invalidation) = if precise_provider_growth {
        let invalidation =
            session.apply_provider_fact_worklist(&provider_fact_worklist, &db.context().type_store);
        let module_sync =
            session.synchronize_module_versions(module_versions, true, unchanged_bodies);
        (module_sync, invalidation)
    } else {
        let module_sync =
            session.synchronize_module_versions(module_versions, false, unchanged_bodies);
        session.apply_body_activation_worklist(&body_activation_worklist);
        let invalidation =
            session.apply_provider_fact_worklist(&provider_fact_worklist, &db.context().type_store);
        (module_sync, invalidation)
    };
    emit_module_version_sync_counters(db, product, module_sync);
    emit_provider_fact_invalidation_counters(db, product, invalidation);
    if precise_provider_growth {
        session.apply_body_activation_worklist(&body_activation_worklist);
    }
    let ExecutableFactSession {
        epoch,
        module_versions,
        mut modules,
        reachability,
        caches,
        applied_provider_fact_revision,
        applied_provider_changes,
        applied_body_activations,
        value_ref_scanned_functions,
        value_ref_scanned_globals,
    } = session;
    let query_failure = RefCell::new(None);
    let mut value_ref_scan_progress = ValueRefScanProgress {
        functions: value_ref_scanned_functions,
        globals: value_ref_scanned_globals,
    };
    let function_signature = |def_id: GlobalDefId| {
        if let Some(signature) = caches
            .reachability_function_signatures
            .lock()
            .get(&def_id)
            .cloned()
        {
            return Some(signature);
        }
        let signatures = capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Functions,
            )),
        )?;
        let signature = signatures.semantic.functions.get(&def_id.def_id).cloned()?;
        let defs =
            capture_query_failure(&query_failure, module_defs_semantic(db, def_id.module_id))?;
        let signature = ProgramFunctionSignature {
            name: defs
                .defs
                .get(def_id.def_id)
                .map(|def| def.name)
                .unwrap_or_default(),
            signature,
        };
        let signature = Arc::new(signature);
        caches
            .reachability_function_signatures
            .lock()
            .insert(def_id, signature.clone());
        Some(signature)
    };
    let struct_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )?
        .semantic
        .structs
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| ProgramStructSignature { signature })
    };
    let union_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )?
        .semantic
        .unions
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| ProgramUnionSignature { signature })
    };
    let enum_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )?
        .semantic
        .enums
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| ProgramEnumSignature { signature })
    };
    let type_alias_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )?
        .semantic
        .type_aliases
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| ProgramTypeAliasSignature { signature })
    };
    let trait_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Traits,
            )),
        )?
        .semantic
        .traits
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| ProgramTraitSignature { signature })
    };
    let trait_default_method = |def_id: GlobalDefId| {
        let signatures = capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Traits,
            )),
        )?;
        signatures
            .semantic
            .traits
            .iter()
            .find_map(|(trait_def_id, signature)| {
                signature
                    .methods
                    .iter()
                    .any(|method| method.def_id == def_id.def_id && method.has_default)
                    .then(|| {
                        (
                            GlobalDefId {
                                module_id: def_id.module_id,
                                def_id: *trait_def_id,
                            },
                            ProgramTraitSignature {
                                signature: signature.clone(),
                            },
                        )
                    })
            })
    };
    let parse_ok_set = parse_ok.iter().copied().collect::<HashSet<_>>();
    modules.retain(|module_id, _| parse_ok_set.contains(module_id));
    let mut fact_by_id = modules;
    let mut reachability_state = reachability;
    macro_rules! return_session_error {
        ($error:expr) => {
            return (
                Err($error.into()),
                ExecutableFactSession {
                    epoch,
                    module_versions: module_versions.clone(),
                    modules: fact_by_id,
                    reachability: reachability_state,
                    caches,
                    applied_provider_fact_revision,
                    applied_provider_changes,
                    applied_body_activations,
                    value_ref_scanned_functions: value_ref_scan_progress.functions,
                    value_ref_scanned_globals: value_ref_scan_progress.globals,
                },
            )
        };
    }
    let extension_lookup = QueryExecutableExtensionLookup::new(db);
    if matches!(product, ExecutableCheckProduct::Reachability) {
        loop {
            emit_executable_check_counter(db, product, "iterations", 1);
            let reachable_inputs = time_provider(
                db.context().timings(),
                "executable_checked_modules.inputs",
                || reachable_fact_module_inputs(&fact_by_id, &db.context().type_store),
            );
            let reachability_result = time_provider(
                db.context().timings(),
                "executable_checked_modules.reachability_compute",
                || {
                    compute_executable_reachability_incremental_with_timings(
                        &mut reachability_state,
                        nia_executable_reachability::ExecutableReachabilityInput {
                            parse_ok,
                            entry_module,
                            root_defs: ExecutableRootDefs {
                                functions: &roots.functions,
                                globals: &roots.globals,
                            },
                            program_signatures:
                                nia_executable_reachability::ExecutableSignatureIndex {
                                    function: &function_signature,
                                    struct_: &struct_signature,
                                    union: &union_signature,
                                    enum_: &enum_signature,
                                    type_alias: &type_alias_signature,
                                    trait_: &trait_signature,
                                    trait_default_method: &trait_default_method,
                                },
                            modules: &reachable_inputs,
                        },
                        &extension_lookup,
                        db.context().timings(),
                    )
                },
            );
            if let Err(error) = reachability_result {
                return_session_error!(error);
            }
            if let Some(error) = query_failure.borrow_mut().take() {
                return_session_error!(error);
            }
            let (value_edges_changed, value_ref_stats) = match time_provider(
                db.context().timings(),
                "executable_checked_modules.value_ref_edges",
                || {
                    let reachability = reachability_state.reachability_mut();
                    extend_reachability_from_value_ref_edges(
                        db,
                        parse_ok,
                        reachability,
                        &function_signature,
                        &fact_by_id,
                        &caches,
                        &mut value_ref_scan_progress,
                    )
                },
            ) {
                Ok(changed) => changed,
                Err(error) => return_session_error!(error),
            };
            emit_value_ref_scan_counters(db, product, &value_ref_stats);
            if let Some(error) = query_failure.borrow_mut().take() {
                return_session_error!(error);
            }
            if value_edges_changed {
                emit_executable_check_counter(db, product, "value_edge_restarts", 1);
                continue;
            }
            let reachability_by_module = reachability_state.reachability().by_module();
            let stale = match time_provider(
                db.context().timings(),
                "executable_checked_modules.stale_select",
                || {
                    stale_executable_fact_modules(
                        db,
                        parse_ok,
                        reachability_state.reachability(),
                        &reachability_by_module,
                        &fact_by_id,
                    )
                },
            ) {
                Ok(stale) => stale,
                Err(error) => return_session_error!(error),
            };
            if stale.is_empty() {
                break;
            }
            emit_executable_check_counter(db, product, "stale_modules", stale.len() as u64);
            let round_reachable_body_modules = match time_provider(
                db.context().timings(),
                "executable_checked_modules.reachable_body_modules",
                || executable_reachable_body_modules(db, &reachability_by_module),
            ) {
                Ok(modules) => modules,
                Err(error) => return_session_error!(error),
            };
            let round_reachable_body_modules = Arc::new(round_reachable_body_modules);
            let mut prepared_checks = Vec::with_capacity(stale.len());
            let mut reachable_snapshot = None;
            for module_id in stale {
                let already_checked_functions = fact_by_id
                    .get(&module_id)
                    .map(|state| Arc::clone(&state.checked_functions));
                let already_checked_globals = fact_by_id
                    .get(&module_id)
                    .map(|state| state.checked_globals.clone());
                let (module_functions, module_globals) =
                    unchecked_executable_items(&reachability_by_module, module_id, &fact_by_id);
                let (module_functions, static_owner_added) = match time_module_provider(
                    db,
                    "executable_checked_modules.extend_local_static_owners",
                    module_id,
                    || {
                        extend_module_functions_from_local_static_globals(
                            db,
                            module_id,
                            module_functions,
                            &module_globals,
                            already_checked_functions.as_deref(),
                        )
                    },
                ) {
                    Ok(functions) => functions,
                    Err(error) => return_session_error!(error),
                };
                let module_functions = if static_owner_added {
                    match time_module_provider(
                        db,
                        "executable_checked_modules.extend_value_refs",
                        module_id,
                        || {
                            extend_module_functions_from_filtered_value_refs(
                                db,
                                module_id,
                                module_functions,
                                &module_globals,
                                already_checked_functions.as_deref(),
                            )
                        },
                    ) {
                        Ok(functions) => functions,
                        Err(error) => return_session_error!(error),
                    }
                } else {
                    module_functions
                };
                reachability_state
                    .reachability_mut()
                    .insert_functions(module_functions.iter().copied());
                let mut has_reachable_body_items = !module_functions.is_empty();
                if !has_reachable_body_items && !module_globals.is_empty() {
                    let defs = match module_defs_semantic(db, module_id) {
                        Ok(defs) => defs,
                        Err(error) => return_session_error!(error),
                    };
                    has_reachable_body_items = module_globals.iter().any(|def_id| {
                        defs.defs
                            .get(def_id.def_id)
                            .is_some_and(|def| def.kind == DefKind::Global)
                    });
                }
                let seed = fact_by_id
                    .get(&module_id)
                    .map(|state| InferredModuleValueTypes {
                        global_types: state.semantic_facts.global_types.clone(),
                        const_types: state.semantic_facts.const_types.clone(),
                        global_type_issues: state.global_type_issues.clone(),
                    });
                let reachability = reachability_state.reachability();
                let snapshot_key = (reachability.functions().len(), reachability.globals().len());
                let (reachable_functions, reachable_globals) = match &reachable_snapshot {
                    Some((key, functions, globals)) if *key == snapshot_key => {
                        (Arc::clone(functions), Arc::clone(globals))
                    }
                    _ => {
                        let functions = Arc::new(reachability.functions().clone());
                        let globals = Arc::new(reachability.globals().clone());
                        reachable_snapshot =
                            Some((snapshot_key, Arc::clone(&functions), Arc::clone(&globals)));
                        (functions, globals)
                    }
                };
                prepared_checks.push(PreparedExecutableBodyCheck {
                    module_id,
                    module_functions,
                    module_globals,
                    already_checked_functions,
                    already_checked_globals,
                    seed,
                    reachable_functions,
                    reachable_globals,
                    reachable_body_modules: Arc::clone(&round_reachable_body_modules),
                    module_has_reachable_body_items: has_reachable_body_items,
                });
            }
            let cache_handles = ExecutableBodyCheckCacheHandles::from(&caches);
            let checked_modules = match db.map_tasks(prepared_checks.into_iter().map(|request| {
                let cache_handles = cache_handles.clone();
                move |db| executable_body_check_for_prepared_module(&db, request, cache_handles)
            })) {
                Ok(checked_modules) => checked_modules,
                Err(error) => return_session_error!(error),
            };
            let mut batch_items = Vec::with_capacity(checked_modules.len());
            for checked_module in checked_modules {
                let ExecutableBodyCheckResult {
                    module_id,
                    module_globals,
                    checked_functions: checked_this_round,
                    body_check,
                } = checked_module;
                reachability_state
                    .reachability_mut()
                    .insert_functions(checked_this_round.iter().copied());
                let merge_result = time_module_provider(
                    db,
                    "executable_checked_modules.fact_merge",
                    module_id,
                    || -> QueryResult<()> {
                        match fact_by_id.get_mut(&module_id) {
                            Some(state) => {
                                state.extend(
                                    body_check,
                                    module_globals,
                                    &db.context().type_store,
                                )?;
                            }
                            None => {
                                fact_by_id.insert(
                                    module_id,
                                    ExecutableFactModuleState::new(
                                        db,
                                        module_id,
                                        body_check,
                                        module_globals,
                                    )?,
                                );
                            }
                        }
                        Ok(())
                    },
                );
                if let Err(error) = merge_result {
                    return_session_error!(error);
                }
                batch_items.push(ExecutableBodyCheckBatchItem {
                    module_id,
                    checked_functions: checked_this_round,
                });
            }
            let checked_inputs = time_provider(
                db.context().timings(),
                "executable_checked_modules.batch_inputs",
                || reachable_fact_module_inputs(&fact_by_id, &db.context().type_store),
            );
            let checked_inputs_by_id = time_provider(
                db.context().timings(),
                "executable_checked_modules.batch_inputs_by_id",
                || reachable_module_inputs_by_id(&checked_inputs),
            );
            for batch_item in batch_items {
                let Some(module_input) = checked_inputs_by_id.get(&batch_item.module_id).copied()
                else {
                    return_session_error!(QueryError::internal(format!(
                        "checked module {:?} has no reachable input",
                        batch_item.module_id
                    )))
                };
                let incremental_result = time_module_provider(
                    db,
                    "executable_checked_modules.incremental_extend",
                    batch_item.module_id,
                    || {
                        extend_incremental_executable_reachability_from_checked_module_with_timings(
                            &mut reachability_state,
                            nia_executable_reachability::CheckedModuleReachabilityInput {
                                parse_ok,
                                program_signatures:
                                    nia_executable_reachability::ExecutableSignatureIndex {
                                        function: &function_signature,
                                        struct_: &struct_signature,
                                        union: &union_signature,
                                        enum_: &enum_signature,
                                        type_alias: &type_alias_signature,
                                        trait_: &trait_signature,
                                        trait_default_method: &trait_default_method,
                                    },
                                module: module_input,
                                checked_functions: &batch_item.checked_functions,
                                modules_by_id: &checked_inputs_by_id,
                            },
                            &extension_lookup,
                            db.context().timings(),
                        )
                    },
                );
                if let Err(error) = incremental_result {
                    return_session_error!(error);
                }
                if let Some(error) = query_failure.borrow_mut().take() {
                    return_session_error!(error);
                }
            }
        }
        let reachability_by_module = reachability_state.reachability().by_module();
        let checked_modules = executable_checked_module_ids(
            parse_ok,
            entry_module,
            reachability_state.reachability(),
            &reachability_by_module,
        );
        let body_modules = match executable_reachable_body_modules(db, &reachability_by_module) {
            Ok(ids) => ids,
            Err(error) => return_session_error!(error),
        };
        let selected = checked_modules
            .iter()
            .copied()
            .map(|id| {
                let items = reachability_by_module.get(id).cloned().unwrap_or_default();
                (
                    id,
                    ExecutableFinalSelection {
                        checked: true,
                        functions: items.functions,
                        globals: items.globals,
                        body: body_modules.contains(&id),
                    },
                )
            })
            .collect();
        let output = match extension_lookup.take_failure() {
            Some(error) => Err(error),
            None => {
                let plan_demands = time_provider(
                    db.context().timings(),
                    "executable_reachability_plan.demands_snapshot",
                    || {
                        fact_by_id
                            .iter()
                            .map(|(id, state)| (*id, state.provider_demands.clone()))
                            .collect()
                    },
                );
                let plan_checks = time_provider(
                    db.context().timings(),
                    "executable_reachability_plan.prechecked_snapshot",
                    || {
                        fact_by_id
                            .iter_mut()
                            .map(|(&id, state)| (id, state.prechecked_snapshot()))
                            .collect()
                    },
                );
                Ok(ExecutableCheckOutput::Plan(ExecutableReachabilityPlan {
                    reachable: reachability_state.reachability().clone(),
                    demands: plan_demands,
                    checks: plan_checks,
                    selected,
                    checked: checked_modules,
                    type_only: executable_type_only_modules(
                        parse_ok,
                        reachability_state.reachability(),
                    )
                    .collect(),
                }))
            }
        };
        return (
            output,
            ExecutableFactSession {
                epoch,
                module_versions: module_versions.clone(),
                modules: fact_by_id,
                reachability: reachability_state,
                caches,
                applied_provider_fact_revision,
                applied_provider_changes,
                applied_body_activations,
                value_ref_scanned_functions: value_ref_scan_progress.functions,
                value_ref_scanned_globals: value_ref_scan_progress.globals,
            },
        );
    }
    let plan = match db.get(ExecutableReachabilityPlanQuery) {
        Ok(plan) => plan,
        Err(error) => return_session_error!(error),
    };
    let reachability = &plan.reachable;
    let reachability_by_module = reachability.by_module();
    let analyzable_modules = parse_ok;
    let (mut checked_modules_by_id, const_modules) = match time_provider(
        db.context().timings(),
        "executable_checked_module_facts.finalize",
        || {
            final_executable_checked_modules(
                db,
                analyzable_modules,
                entry_module,
                reachability,
                &reachability_by_module,
                &plan.demands,
            )
        },
    ) {
        Ok(modules) => modules,
        Err(error) => return_session_error!(error),
    };
    let mut codegen_modules = time_provider(
        db.context().timings(),
        "executable_checked_modules.final.codegen_modules",
        || {
            analyzable_modules
                .iter()
                .copied()
                .filter(|module_id| reachability.modules().contains(module_id))
                .filter_map(|module_id| checked_modules_by_id.remove(&module_id))
                .collect::<Vec<_>>()
        },
    );
    let codegen_layout_cache = time_provider(
        db.context().timings(),
        "executable_checked_modules.final.layout_cache",
        || {
            RefCell::new(
                codegen_modules
                    .iter()
                    .map(|module| {
                        (
                            module.id,
                            ModuleLayouts {
                                semantic: Arc::clone(&module.layouts),
                                diagnostics: module.layout_diagnostics.clone(),
                            },
                        )
                    })
                    .collect::<HashMap<_, _>>(),
            )
        },
    );
    let codegen_layout_failure = RefCell::new(None);
    let non_function_signatures = time_provider(
        db.context().timings(),
        "executable_checked_modules.final.non_function_signatures",
        || non_function_signatures.as_mut(),
    );
    let Some(non_function_signatures) = non_function_signatures else {
        return_session_error!(QueryError::internal(
            "module executable check did not preload non-function signatures",
        ));
    };
    let executable_program_layouts = executable_program_layouts(
        db,
        (&codegen_layout_cache, &codegen_layout_failure),
        reachability.functions(),
        reachability.globals(),
        Some(&caches.array_lengths),
        Some(&*non_function_signatures),
        None,
    );
    let mut type_only_modules = Vec::new();
    for module_id in executable_type_only_modules(analyzable_modules, reachability) {
        let layouts = match executable_program_layouts(module_id) {
            Some(_) => {
                let layouts = codegen_layout_cache.borrow().get(&module_id).cloned();
                let Some(layouts) = layouts else {
                    drop(executable_program_layouts);
                    return_session_error!(QueryError::internal(format!(
                        "executable layout callback did not cache module {module_id:?}",
                    )))
                };
                layouts
            }
            None => {
                match signature_layouts_for_types(db, module_id, Some(&*non_function_signatures)) {
                    Ok(layouts) => match store_module_layouts(db.context(), layouts) {
                        Ok(layouts) => layouts,
                        Err(error) => {
                            drop(executable_program_layouts);
                            return_session_error!(error)
                        }
                    },
                    Err(error) => {
                        drop(executable_program_layouts);
                        return_session_error!(error)
                    }
                }
            }
        };
        let module = match executable_signature_checked_module(
            db,
            module_id,
            layouts,
            non_function_signatures,
        ) {
            Ok(module) => module,
            Err(error) => {
                drop(executable_program_layouts);
                return_session_error!(error)
            }
        };
        type_only_modules.push(module);
    }
    codegen_modules.extend(type_only_modules);
    let codegen_array_lengths = time_provider(
        db.context().timings(),
        "executable_checked_modules.final.array_lengths",
        || {
            codegen_modules
                .iter()
                .map(|module| (module.id, Arc::clone(&module.const_eval)))
                .collect::<HashMap<_, _>>()
        },
    );
    let executable_program_array_lengths = |id: nia_ids::GlobalConstExprId| {
        codegen_array_lengths
            .get(&id.module_id)
            .and_then(|const_eval| const_eval.array_length(&id))
            .or_else(|| {
                caches
                    .array_lengths
                    .lock()
                    .get(&ExecutableArrayLengthCacheKey {
                        module_id: id.module_id,
                        uses_body_facts: false,
                    })
                    .and_then(|array_lengths| array_lengths.length(&id))
            })
    };
    let codegen_modules = time_provider(
        db.context().timings(),
        "executable_checked_modules.final.filter_codegen",
        || {
            codegen_modules
                .into_iter()
                .map(|module| {
                    let empty_functions = HashSet::new();
                    let empty_globals = HashSet::new();
                    let module_items = reachability_by_module.get(module.id);
                    let reachable_functions = module_items
                        .map(|items| &items.functions)
                        .unwrap_or(&empty_functions);
                    let reachable_globals = module_items
                        .map(|items| &items.globals)
                        .unwrap_or(&empty_globals);
                    filter_checked_module_for_codegen(
                        module,
                        db,
                        reachable_functions,
                        reachable_globals,
                        Some(&executable_program_layouts),
                        Some(&executable_program_array_lengths),
                    )
                })
                .collect::<QueryResult<Vec<_>>>()
        },
    );
    let mut codegen_modules = match codegen_modules {
        Ok(modules) => modules,
        Err(error) => {
            drop(executable_program_layouts);
            return_session_error!(error)
        }
    };
    if let Some(error) = codegen_layout_failure.borrow_mut().take() {
        drop(executable_program_layouts);
        return_session_error!(error);
    }
    let aggregate_roots = match time_provider(
        db.context().timings(),
        "executable_checked_modules.final.aggregate_roots",
        || {
            executable_reachable_aggregate_roots(
                &db.context().type_store,
                &function_signature,
                &struct_signature,
                &union_signature,
                &codegen_modules,
            )
        },
    ) {
        Ok(roots) => roots,
        Err(error) => {
            drop(executable_program_layouts);
            return_session_error!(QueryError::Internal(error))
        }
    };
    if let Some(error) = query_failure.borrow_mut().take() {
        drop(executable_program_layouts);
        return_session_error!(error);
    }
    time_provider(
        db.context().timings(),
        "executable_checked_modules.final.store_aggregate_roots",
        || {
            let reachable_structs = std::sync::Arc::new(aggregate_roots.structs);
            let reachable_unions = std::sync::Arc::new(aggregate_roots.unions);
            for module in &mut codegen_modules {
                module.executable_reachable_structs =
                    Some(std::sync::Arc::clone(&reachable_structs));
                module.executable_reachable_unions = Some(std::sync::Arc::clone(&reachable_unions));
            }
        },
    );
    let checked_module_ids = executable_checked_module_ids(
        analyzable_modules,
        entry_module,
        reachability,
        &reachability_by_module,
    );
    let demand_source = match db
        .get(ExecutableRootModulesQuery)
        .and_then(|roots| db.get(ModulePathQuery(roots.0)))
    {
        Ok(path) => path,
        Err(error) => {
            drop(executable_program_layouts);
            return_session_error!(error)
        }
    };
    let module_body_demands =
        match executable_module_body_demands(db, checked_module_ids, demand_source.as_ref()) {
            Ok(demands) => demands,
            Err(error) => {
                drop(executable_program_layouts);
                return_session_error!(error)
            }
        };
    if let Some(module) = codegen_modules.first_mut() {
        Arc::make_mut(&mut module.provider_demands).extend(module_body_demands);
    }
    drop(executable_program_layouts);
    let mut runtime_functions = reachability.functions().iter().copied().collect::<Vec<_>>();
    runtime_functions.sort_unstable();
    let mut runtime_globals = reachability.globals().iter().copied().collect::<Vec<_>>();
    runtime_globals.sort_unstable();
    let reachable_body_modules =
        match executable_reachable_body_modules(db, &reachability_by_module) {
            Ok(modules) => modules,
            Err(error) => return_session_error!(error),
        };
    let mut function_bodies = HashMap::new();
    for module in &mut codegen_modules {
        let body_ir = Arc::make_mut(&mut module.body_ir);
        function_bodies.extend(body_ir.function_bodies.drain());
    }
    let output = match extension_lookup.take_failure() {
        Some(error) => Err(error),
        None => Ok(ExecutableCheckOutput::Modules(
            ExecutableCheckedModuleFacts {
                modules: codegen_modules.into_iter().map(Arc::new).collect(),
                function_bodies,
                const_modules,
                runtime_functions,
                runtime_globals,
                reachable_body_modules,
            },
        )),
    };
    (
        output,
        ExecutableFactSession {
            epoch,
            module_versions,
            modules: fact_by_id,
            reachability: reachability_state,
            caches,
            applied_provider_fact_revision,
            applied_provider_changes,
            applied_body_activations,
            value_ref_scanned_functions: value_ref_scan_progress.functions,
            value_ref_scanned_globals: value_ref_scan_progress.globals,
        },
    )
}

fn emit_executable_check_counter(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
    name: &str,
    value: u64,
) {
    if !db.context().timings().enabled() {
        return;
    }
    let product = match product {
        ExecutableCheckProduct::Reachability => "reachability",
        ExecutableCheckProduct::Modules => "modules",
    };
    nia_timing::emit_counter(
        format!("compiler.executable_checked_modules.{product}.{name}"),
        value,
    );
}

fn emit_provider_fact_invalidation_counters(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
    stats: ProviderFactInvalidationStats,
) {
    emit_executable_check_counter(
        db,
        product,
        "provider_session_resets",
        u64::from(stats.reset_session),
    );
    emit_executable_check_counter(db, product, "provider_changes", stats.changes as u64);
    emit_executable_check_counter(
        db,
        product,
        "invalidating_provider_changes",
        stats.invalidating_changes as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "provider_discarded_modules",
        stats.discarded_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "provider_invalidated_functions",
        stats.invalidated_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "provider_reachability_resets",
        u64::from(stats.reset_reachability),
    );
}

fn emit_module_version_sync_counters(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
    stats: ModuleVersionSyncStats,
) {
    emit_executable_check_counter(
        db,
        product,
        "module_sync_added_modules",
        stats.added_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_removed_or_changed_modules",
        stats.removed_or_changed_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_discarded_diagnostic_modules",
        stats.discarded_diagnostic_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_discarded_functions",
        stats.discarded_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_reused_unchanged_modules",
        stats.reused_unchanged_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_reused_unchanged_functions",
        stats.reused_unchanged_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "module_sync_reachability_resets",
        u64::from(stats.reset_reachability),
    );
}

#[derive(Default)]
struct ValueRefScanProgress {
    functions: HashSet<GlobalDefId>,
    globals: HashSet<GlobalDefId>,
}

#[derive(Default)]
struct ValueRefScanStats {
    candidate_functions: usize,
    candidate_globals: usize,
    work_modules: usize,
    scanned_functions: usize,
    scanned_globals: usize,
    first_scanned_functions: usize,
    repeated_scanned_functions: usize,
    first_scanned_globals: usize,
    repeated_scanned_globals: usize,
    discovered_function_edges: usize,
    discovered_global_edges: usize,
    new_function_edges: usize,
    new_global_edges: usize,
}

fn emit_value_ref_scan_counters(
    db: &QueryDb<CompilerContext>,
    product: ExecutableCheckProduct,
    stats: &ValueRefScanStats,
) {
    emit_executable_check_counter(
        db,
        product,
        "value_ref_candidate_functions",
        stats.candidate_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_candidate_globals",
        stats.candidate_globals as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_work_modules",
        stats.work_modules as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_scanned_functions",
        stats.scanned_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_scanned_globals",
        stats.scanned_globals as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_first_scanned_functions",
        stats.first_scanned_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_repeated_scanned_functions",
        stats.repeated_scanned_functions as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_first_scanned_globals",
        stats.first_scanned_globals as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_repeated_scanned_globals",
        stats.repeated_scanned_globals as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_discovered_function_edges",
        stats.discovered_function_edges as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_discovered_global_edges",
        stats.discovered_global_edges as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_new_function_edges",
        stats.new_function_edges as u64,
    );
    emit_executable_check_counter(
        db,
        product,
        "value_ref_new_global_edges",
        stats.new_global_edges as u64,
    );
}

/// The modules final checking produces, in `parse_ok` order: the entry
/// module, whose consts and types are the program even when nothing in it is
/// executable, and every reachable module with a reachable function or
/// global, constants included.
fn executable_checked_module_ids(
    parse_ok: &[ModuleId],
    entry_module: ModuleId,
    reachability: &nia_executable_reachability::ExecutableReachability,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
) -> Vec<ModuleId> {
    parse_ok
        .iter()
        .copied()
        .filter(|module_id| reachability.modules().contains(module_id))
        .filter(|module_id| {
            *module_id == entry_module
                || reachability_by_module
                    .get(*module_id)
                    .is_some_and(|items| !items.functions.is_empty() || !items.globals.is_empty())
        })
        .collect()
}

fn executable_type_only_modules<'a>(
    parse_ok: &'a [ModuleId],
    reachability: &'a nia_executable_reachability::ExecutableReachability,
) -> impl Iterator<Item = ModuleId> + 'a {
    parse_ok.iter().copied().filter(|id| {
        reachability.type_modules().contains(id) && !reachability.modules().contains(id)
    })
}

pub(in crate::query) fn const_declaration_demands(
    db: &QueryDb<CompilerContext>,
) -> QueryResult<Vec<crate::ProviderDemand>> {
    let plan = db.get(ExecutableReachabilityPlanQuery)?;
    let mut checks = Vec::new();
    for &module_id in plan.checks.keys() {
        if super::body_executable::module_has_const_declarations(db, module_id)? {
            checks.push(ConstDeclarationCheckQuery(module_id));
        }
    }
    Ok(db
        .get_many(checks)?
        .iter()
        .flat_map(|check| check.provider_demands.iter().cloned())
        .collect())
}

fn executable_module_body_demands(
    db: &QueryDb<CompilerContext>,
    module_ids: Vec<ModuleId>,
    source_path: &nia_source::SourcePath,
) -> QueryResult<Vec<crate::ProviderDemand>> {
    let module_paths = db.get_many(module_ids.iter().copied().map(ModulePathQuery))?;
    Ok(module_paths
        .into_iter()
        .map(|module_path| {
            let module_path = module_path.as_ref().clone();
            crate::ProviderDemand {
                source_path: source_path.clone(),
                request: crate::ProviderRequest::ModuleBody { module_path },
            }
        })
        .collect())
}

/// The functions and globals reachability starts from; see `RootScope`.
fn executable_root_defs(
    db: &QueryDb<CompilerContext>,
    entry: ModuleId,
    runtime_root_modules: &[ModuleId],
    parse_ok: &[ModuleId],
) -> QueryResult<(Vec<GlobalDefId>, Vec<GlobalDefId>)> {
    let (mut functions, mut globals) = entry_root_defs(db, entry, runtime_root_modules, parse_ok)?;
    if *db.get(CompilerRootScopeQuery)? == crate::RootScope::Tree {
        let (tree_functions, tree_globals) = tree_root_defs(db, parse_ok)?;
        functions.extend(tree_functions);
        globals.extend(tree_globals);
        functions.sort_unstable();
        functions.dedup();
        globals.sort_unstable();
        globals.dedup();
    }
    Ok((functions, globals))
}

/// What the entry reaches: its top-level functions and globals under the
/// bare runtime, or the runtime's entry point and required exports.
fn entry_root_defs(
    db: &QueryDb<CompilerContext>,
    entry: ModuleId,
    runtime_root_modules: &[ModuleId],
    parse_ok: &[ModuleId],
) -> QueryResult<(Vec<GlobalDefId>, Vec<GlobalDefId>)> {
    match db.get(CompilerRuntimeQuery)?.as_ref() {
        RuntimeSpec::Bare => {
            let defs = full_module_defs_semantic(db, entry)?;
            let signatures = db.get(SignatureItemSignaturesQuery(
                entry,
                nia_item_tree::SignatureItemSet::Functions,
            ))?;
            let mut functions = Vec::new();
            let mut globals = Vec::new();
            for (def_id, def) in defs.defs.iter().filter(|(_, def)| def.parent.is_none()) {
                match def.kind {
                    DefKind::Function
                        if signatures
                            .semantic
                            .functions
                            .get(&def_id)
                            .is_some_and(|signature| !signature.is_const) =>
                    {
                        functions.push(GlobalDefId {
                            module_id: entry,
                            def_id,
                        });
                    }
                    DefKind::Global => globals.push(GlobalDefId {
                        module_id: entry,
                        def_id,
                    }),
                    _ => {}
                }
            }
            Ok((functions, globals))
        }
        RuntimeSpec::Source(runtime) => {
            let graph = db.get(ModuleGraphQuery)?;
            let identity = nia_source::SourceIdentity::new(runtime.entry_point().module_identity());
            let key = nia_imports::StableModuleKey::from_source_identity(identity);
            let module_id = graph.module_id_for_stable_key(&key).ok_or_else(|| {
                db.invalid_input(
                    &CompilerRuntimeQuery,
                    format!(
                        "runtime entry module is not loaded: {}",
                        runtime.entry_point().module_identity()
                    ),
                )
            })?;
            if !runtime_root_modules.contains(&module_id) || !parse_ok.contains(&module_id) {
                return Ok((Vec::new(), Vec::new()));
            }
            let symbol = db
                .context()
                .loader_facts()
                .symbols()
                .intern(runtime.entry_point().definition_name())
                .map_err(|error| {
                    db.invalid_input(
                        &CompilerRuntimeQuery,
                        format!("runtime entry definition name is invalid: {error}"),
                    )
                })?;
            let start = named_top_level_function(db, module_id, symbol)?.ok_or_else(|| {
                db.invalid_input(
                    &CompilerRuntimeQuery,
                    format!(
                        "runtime entry `{}` is absent from {}",
                        runtime.entry_point().definition_name(),
                        runtime.entry_point().module_identity()
                    ),
                )
            })?;
            let mut functions = vec![start];
            let reports = reports_failed_checks(db)?;
            for export in runtime.required_exports() {
                // The reporter is code only reports call.
                if export.definition_name() == nia_toolchain::TRAP_REPORT_SYMBOL && !reports {
                    continue;
                }
                let identity = nia_source::SourceIdentity::new(export.module_identity());
                let key = nia_imports::StableModuleKey::from_source_identity(identity);
                let export_module = graph.module_id_for_stable_key(&key).ok_or_else(|| {
                    db.invalid_input(
                        &CompilerRuntimeQuery,
                        format!(
                            "runtime export module is not loaded: {}",
                            export.module_identity()
                        ),
                    )
                })?;
                if !runtime_root_modules.contains(&export_module) {
                    return Err(db.invalid_input(
                        &CompilerRuntimeQuery,
                        format!(
                            "runtime export module is outside the runtime package: {}",
                            export.module_identity()
                        ),
                    ));
                }
                if !parse_ok.contains(&export_module) {
                    return Ok((Vec::new(), Vec::new()));
                }
                let symbol = db
                    .context()
                    .loader_facts()
                    .symbols()
                    .intern(export.definition_name())
                    .map_err(|error| {
                        db.invalid_input(
                            &CompilerRuntimeQuery,
                            format!("runtime export name is invalid: {error}"),
                        )
                    })?;
                let definition =
                    named_top_level_function(db, export_module, symbol)?.ok_or_else(|| {
                        db.invalid_input(
                            &CompilerRuntimeQuery,
                            format!(
                                "runtime export `{}` is absent from {}",
                                export.definition_name(),
                                export.module_identity()
                            ),
                        )
                    })?;
                functions.push(definition);
            }
            functions.extend(exported_extern_definitions(db, entry, parse_ok)?);
            Ok((functions, Vec::new()))
        }
    }
}

/// The C interface an executable exports: every top-level `pub extern fn`
/// definition of the entry package. Foreign code linked into the executable
/// may call them by name, so they are roots even when no Nia code does.
fn exported_extern_definitions(
    db: &QueryDb<CompilerContext>,
    entry: ModuleId,
    parse_ok: &[ModuleId],
) -> QueryResult<Vec<GlobalDefId>> {
    let graph = db.get(ModuleGraphQuery)?;
    let package_root = graph.current_package_root(entry);
    let mut functions = Vec::new();
    for module_id in parse_ok.iter().copied() {
        if graph.current_package_root(module_id) != package_root {
            continue;
        }
        let defs = full_module_defs_semantic(db, module_id)?;
        let signatures = db.get(SignatureItemSignaturesQuery(
            module_id,
            nia_item_tree::SignatureItemSet::Functions,
        ))?;
        for (def_id, signature) in &signatures.semantic.functions {
            let Some(definition) = defs.defs.get(*def_id) else {
                continue;
            };
            if definition.kind == DefKind::Function
                && definition.parent.is_none()
                && definition.visibility == nia_ids::Visibility::Public
                && signature.is_extern
                && signature.has_body
            {
                functions.push(GlobalDefId {
                    module_id,
                    def_id: *def_id,
                });
            }
        }
    }
    functions.sort_unstable();
    Ok(functions)
}

/// Every runtime body of the program's own module tree: functions and
/// methods with bodies, generic or not, and top-level globals. A generic
/// body is checked once, against its parameters.
fn tree_root_defs(
    db: &QueryDb<CompilerContext>,
    parse_ok: &[ModuleId],
) -> QueryResult<(Vec<GlobalDefId>, Vec<GlobalDefId>)> {
    let graph = db.get(ModuleGraphQuery)?;
    let mut functions = Vec::new();
    let mut globals = Vec::new();
    for module_id in parse_ok.iter().copied() {
        if !graph
            .get(module_id)
            .is_some_and(|module| module.module_path.is_program_tree())
        {
            continue;
        }
        let defs = full_module_defs_semantic(db, module_id)?;
        let signatures = db.get(SignatureItemSignaturesQuery(
            module_id,
            nia_item_tree::SignatureItemSet::Functions,
        ))?;
        for (def_id, signature) in &signatures.semantic.functions {
            let Some(definition) = defs.defs.get(*def_id) else {
                continue;
            };
            if matches!(definition.kind, DefKind::Function | DefKind::Method)
                && signature.has_body
                && !signature.is_const
            {
                functions.push(GlobalDefId {
                    module_id,
                    def_id: *def_id,
                });
            }
        }
        // A trait's default method bodies, checked once against `Self`.
        let trait_signatures = db.get(SignatureItemSignaturesQuery(
            module_id,
            nia_item_tree::SignatureItemSet::Traits,
        ))?;
        for signature in trait_signatures.semantic.traits.values() {
            functions.extend(
                signature
                    .methods
                    .iter()
                    .filter(|method| method.has_default)
                    .map(|method| GlobalDefId {
                        module_id,
                        def_id: method.def_id,
                    }),
            );
        }
        globals.extend(defs.defs.iter().filter_map(|(def_id, definition)| {
            (definition.kind == DefKind::Global && definition.parent.is_none())
                .then_some(GlobalDefId { module_id, def_id })
        }));
    }
    Ok((functions, globals))
}

fn named_top_level_function(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    name: SymbolId,
) -> QueryResult<Option<GlobalDefId>> {
    let defs = full_module_defs_semantic(db, module_id)?;
    Ok(defs.defs.iter().find_map(|(def_id, def)| {
        (def.kind == DefKind::Function && def.parent.is_none() && def.name == name)
            .then_some(GlobalDefId { module_id, def_id })
    }))
}

type FinalModuleProducts = (
    HashMap<ModuleId, CheckedModule>,
    HashMap<ModuleId, Arc<nia_const_ir::ResolvedConstModule>>,
);

fn final_executable_checked_modules(
    db: &QueryDb<CompilerContext>,
    parse_ok: &[ModuleId],
    entry_module: ModuleId,
    reachability: &nia_executable_reachability::ExecutableReachability,
    reachability_by_module: &nia_executable_reachability::ExecutableReachabilityByModule,
    demands: &HashMap<ModuleId, HashSet<crate::ProviderDemand>>,
) -> QueryResult<FinalModuleProducts> {
    let ids =
        executable_checked_module_ids(parse_ok, entry_module, reachability, reachability_by_module);
    let modules = db.get_many(ids.iter().copied().map(ExecutableFinalBodyQuery))?;
    let mut lowered = HashMap::new();
    let checked = ids
        .into_iter()
        .zip(modules)
        .map(|(id, checked)| {
            let mut module = checked.0.clone();
            lowered.insert(id, Arc::clone(&checked.1));
            if let Some(demands) = demands.get(&id) {
                Arc::make_mut(&mut module.provider_demands).extend(demands.iter().cloned());
            }
            (id, module)
        })
        .collect();
    Ok((checked, lowered))
}

fn extend_reachability_from_value_ref_edges(
    db: &QueryDb<CompilerContext>,
    parse_ok: &[ModuleId],
    reachability: &mut nia_executable_reachability::ExecutableReachability,
    function_signature: &dyn Fn(GlobalDefId) -> Option<Arc<ProgramFunctionSignature>>,
    fact_by_id: &HashMap<ModuleId, ExecutableFactModuleState>,
    caches: &ExecutableCheckCaches,
    progress: &mut ValueRefScanProgress,
) -> QueryResult<(bool, ValueRefScanStats)> {
    let mut work_by_module =
        HashMap::<ModuleId, (HashSet<GlobalDefId>, HashSet<GlobalDefId>)>::new();
    for def_id in reachability.functions().iter().copied() {
        if progress.functions.contains(&def_id) || !parse_ok.contains(&def_id.module_id) {
            continue;
        }
        if fact_by_id
            .get(&def_id.module_id)
            .is_some_and(|state| state.checked_functions.contains(&def_id))
        {
            continue;
        }
        work_by_module
            .entry(def_id.module_id)
            .or_default()
            .0
            .insert(def_id);
    }
    for def_id in reachability.globals().iter().copied() {
        if progress.globals.contains(&def_id) || !parse_ok.contains(&def_id.module_id) {
            continue;
        }
        if fact_by_id
            .get(&def_id.module_id)
            .is_some_and(|state| state.checked_globals.contains(&def_id))
        {
            continue;
        }
        work_by_module
            .entry(def_id.module_id)
            .or_default()
            .1
            .insert(def_id);
    }
    let mut work = work_by_module
        .into_iter()
        .map(|(module_id, (functions, globals))| (module_id, functions, globals))
        .collect::<Vec<_>>();
    let mut stats = ValueRefScanStats {
        candidate_functions: work.iter().map(|(_, functions, _)| functions.len()).sum(),
        candidate_globals: work.iter().map(|(_, _, globals)| globals.len()).sum(),
        work_modules: work.len(),
        ..ValueRefScanStats::default()
    };
    work.sort_unstable_by_key(|(module_id, _, _)| *module_id);
    let tasks = work
        .into_iter()
        .map(|(module_id, module_functions, module_globals)| {
            let db = db.clone();
            let already_checked = fact_by_id
                .get(&module_id)
                .map(|state| Arc::clone(&state.checked_functions));
            move || {
                Ok(executable_value_ref_edges_from_reachable_items(
                    &db,
                    module_id,
                    &module_functions,
                    &module_globals,
                    already_checked.as_deref(),
                )
                .map(|(edges, closure_functions)| {
                    (module_id, module_globals, closure_functions, edges)
                }))
            }
        });
    let results = db.session().run_tasks_bounded(tasks, 4)?;
    let mut changed = false;
    for result in results {
        let (_, module_globals, closure_functions, edges) = result?;
        stats.scanned_functions += closure_functions.len();
        stats.scanned_globals += module_globals.len();
        if db.context().timings().enabled() {
            let mut observed = caches.observed_value_ref_functions.borrow_mut();
            for function in &closure_functions {
                if observed.insert(*function) {
                    stats.first_scanned_functions += 1;
                } else {
                    stats.repeated_scanned_functions += 1;
                }
            }
            let mut observed = caches.observed_value_ref_globals.borrow_mut();
            for global in &module_globals {
                if observed.insert(*global) {
                    stats.first_scanned_globals += 1;
                } else {
                    stats.repeated_scanned_globals += 1;
                }
            }
        }
        stats.discovered_function_edges += edges.functions.len();
        stats.discovered_global_edges += edges.globals.len();
        progress.functions.extend(closure_functions);
        progress.globals.extend(module_globals);
        for def_id in edges.functions {
            if (function_signature)(def_id).is_none() {
                continue;
            }
            let inserted = reachability.insert_function(def_id);
            changed |= inserted;
            stats.new_function_edges += usize::from(inserted);
        }
        for def_id in edges.globals {
            let inserted = reachability.insert_global(def_id);
            changed |= inserted;
            stats.new_global_edges += usize::from(inserted);
        }
    }
    Ok((changed, stats))
}
