// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
mod function_body;
mod layouts;
mod static_init;
mod value_refs;

pub(in crate::query) use function_body::provide_executable_function_body;
use layouts::{
    ExecutableLayoutModule, executable_layout_roots, has_reachable_executable_body_items,
    rooted_layouts_for_checked_module,
};
pub(in crate::query) use static_init::provide_executable_static_init;
use value_refs::walk_executable_value_ref_closure;
pub(in crate::query) use value_refs::{
    ExecutableValueRefEdges, provide_executable_value_ref_edges,
};

fn type_contains_error_recovery(type_store: &nia_ty::TypeStore, root: InternedTyId) -> bool {
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(ty) = pending.pop() {
        if !seen.insert(ty) {
            continue;
        }
        let Some(kind) = type_store.get(ty) else {
            continue;
        };
        if matches!(kind, TyKind::Error) {
            return true;
        }
        kind.visit_referenced_types(|referenced| pending.push(referenced));
    }
    false
}

fn checked_type_normalization(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    lowered: &nia_type_lower::TypeLowering,
    normalization: &Arc<TypeNormalization>,
    symbolic_const_exprs: &HashMap<nia_ids::GlobalConstExprId, nia_ty::ConstGenericArg>,
) -> QueryResult<Arc<TypeNormalization>> {
    if symbolic_const_exprs.is_empty() {
        return Ok(Arc::clone(normalization));
    }
    let resolved = normalization.resolve_array_lengths(
        module_id,
        &db.context().type_store,
        &lowered.explicit_type_roots(),
        &|id| symbolic_const_exprs.get(id).map(|arg| arg.value.clone()),
    )?;
    Ok(Arc::new(resolved))
}

pub(in crate::query) struct ExecutableFactLayoutCacheEntry {
    inputs: ExecutableFactLayoutInputs,
    layouts: ModuleLayouts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::query) struct ExecutableArrayLengthCacheKey {
    pub(in crate::query) module_id: ModuleId,
    pub(in crate::query) uses_body_facts: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::query) struct ExecutableGlobalInitializerCacheKey {
    pub(in crate::query) global_id: GlobalDefId,
    pub(in crate::query) uses_signature_facts: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct ExecutableLayoutCaches<'a> {
    pub(super) array_lengths: Option<
        &'a Mutex<HashMap<ExecutableArrayLengthCacheKey, nia_const_check::ConstArrayLengths>>,
    >,
    pub(super) fact_layouts: Option<&'a Mutex<HashMap<ModuleId, ExecutableFactLayoutCacheEntry>>>,
}

#[derive(Debug, PartialEq, Eq)]
struct ExecutableFactLayoutInputs {
    types: Vec<InternedTyId>,
    structs: Vec<DefId>,
    unions: Vec<DefId>,
    array_lengths: Arc<HashMap<nia_ids::GlobalConstExprId, u64>>,
}

impl ExecutableFactLayoutInputs {
    fn new(
        roots: &CollectedLayoutRoots,
        array_lengths: &nia_const_check::ConstArrayLengths,
    ) -> Self {
        let mut types = roots.types.clone();
        let mut structs = roots.structs.clone();
        let mut unions = roots.unions.clone();
        types.sort_unstable();
        types.dedup();
        structs.sort_unstable();
        structs.dedup();
        unions.sort_unstable();
        unions.dedup();
        Self {
            types,
            structs,
            unions,
            array_lengths: Arc::clone(&array_lengths.values),
        }
    }
}

struct BodyCheckConstInputs {
    module: ConstModuleLowering,
    array_lengths: nia_const_check::ConstArrayLengths,
    enum_values: nia_const_check::ConstEnumValues,
    values: nia_const_check::ConstValues,
}

#[derive(Clone, Copy)]
pub(super) struct ReachableBodyModules<'a> {
    base: Option<&'a HashSet<ModuleId>>,
    lookup: Option<&'a dyn Fn(ModuleId) -> bool>,
    extra: Option<ModuleId>,
}

impl<'a> ReachableBodyModules<'a> {
    pub(super) fn new(base: &'a HashSet<ModuleId>) -> Self {
        Self {
            base: Some(base),
            lookup: None,
            extra: None,
        }
    }
    pub(super) fn tracked(lookup: &'a dyn Fn(ModuleId) -> bool) -> Self {
        Self {
            base: None,
            lookup: Some(lookup),
            extra: None,
        }
    }

    pub(super) fn with_extra(self, module_id: ModuleId) -> Self {
        Self {
            extra: Some(module_id),
            ..self
        }
    }

    fn contains(self, module_id: ModuleId) -> bool {
        self.extra == Some(module_id)
            || self.base.is_some_and(|base| base.contains(&module_id))
            || self.lookup.is_some_and(|lookup| lookup(module_id))
    }
}

#[derive(Clone, Copy)]
pub(super) struct ExecutableFactMode<'a> {
    finalizing: bool,
    non_function_signatures: Option<&'a ProgramExecutableNonFunctionSignatures>,
    reachable_body_modules: Option<ReachableBodyModules<'a>>,
}

impl<'a> ExecutableFactMode<'a> {
    pub(super) fn finalizing(reachable_body_modules: ReachableBodyModules<'a>) -> Self {
        Self {
            finalizing: true,
            ..Self::executable(reachable_body_modules)
        }
    }
    fn visible_trait_impls(
        self,
        db: &QueryDb<CompilerContext>,
        id: ModuleId,
    ) -> QueryResult<Arc<VisibleTraitImplsValue>> {
        if self.finalizing {
            Ok(db.get(FinalVisibleTraitImplsQuery(id))?.as_ref().clone())
        } else {
            db.get(VisibleTraitImplsQuery(id))
        }
    }
    fn const_module(
        self,
        db: &QueryDb<CompilerContext>,
        id: ModuleId,
    ) -> QueryResult<Arc<ConstModuleLowering>> {
        if self.finalizing {
            Ok(db.get(FinalConstModuleQuery(id))?.as_ref().clone())
        } else {
            db.get(ConstModuleQuery(id))
        }
    }
    fn trait_method_index(
        self,
        db: &QueryDb<CompilerContext>,
    ) -> QueryResult<Arc<ProgramTraitMethodIndex>> {
        if self.finalizing {
            Ok(db.get(FinalTraitMethodIndexQuery)?.as_ref().clone())
        } else {
            db.get(ProgramTraitMethodIndexQuery)
        }
    }
    fn full() -> Self {
        Self {
            finalizing: false,
            non_function_signatures: None,
            reachable_body_modules: None,
        }
    }

    pub(super) fn executable(reachable_body_modules: ReachableBodyModules<'a>) -> Self {
        Self {
            finalizing: false,
            non_function_signatures: None,
            reachable_body_modules: Some(reachable_body_modules),
        }
    }

    fn signature_facts_for(self, module_id: ModuleId) -> bool {
        if let Some(reachable_body_modules) = self.reachable_body_modules {
            return !reachable_body_modules.contains(module_id);
        }
        self.non_function_signatures.is_some()
    }
}

impl BodyCheckConstInputs {
    fn into_check(self) -> ConstCheck {
        nia_const_check::check_module_const_with_all_phases(
            self.array_lengths,
            self.enum_values,
            self.values,
        )
    }
}

/// A module's const diagnostics to report, given what its body checking
/// `rejected`.
fn reported_const_diagnostics(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    diagnostics: &nia_const_check::ConstDiagnostics,
    rejected: &nia_const_check::BodyCheckRejections,
) -> QueryResult<nia_diagnostic::DiagnosticBundle> {
    let reported = const_diagnostics_to_report(db, module_id, diagnostics, rejected)?;
    Ok(db.context().diagnostic_store.bundle(reported)?)
}

/// A module's const diagnostics given what its body checking `rejected`.
///
/// What executing a function of another module found is decided by that
/// module's `const fun` check, which this module's report may not include:
/// when it rejected the function, its errors are reported here in place of
/// the consequences, located in their file, so a program reporting both
/// modules reports them once. Only modules whose functions found something
/// are consulted.
fn const_diagnostics_to_report(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    diagnostics: &nia_const_check::ConstDiagnostics,
    rejected: &nia_const_check::BodyCheckRejections,
) -> QueryResult<Vec<Diagnostic>> {
    let mut rejections = rejected.clone();
    let mut verdicts = Vec::new();
    for other in diagnostics.function_modules() {
        if other == module_id {
            continue;
        }
        let other_check = db.get(ConstQuery(other))?;
        for (function, errors) in other_check.rejected_const_functions.iter() {
            if diagnostics.found_in_function(*function) {
                rejections.functions.insert(*function);
                verdicts.extend(errors.iter().cloned());
            }
        }
    }
    let mut reported: Vec<_> = diagnostics.reported(&rejections).cloned().collect();
    reported.extend(verdicts);
    Ok(reported)
}

fn merge_provider_demands(
    body: &Arc<HashSet<crate::ProviderDemand>>,
    const_eval: &Arc<HashSet<crate::ProviderDemand>>,
) -> Arc<HashSet<crate::ProviderDemand>> {
    if const_eval.is_empty() {
        return Arc::clone(body);
    }
    if body.is_empty() {
        return Arc::clone(const_eval);
    }
    Arc::new(body.iter().chain(const_eval.iter()).cloned().collect())
}

fn filtered_const_global_initializer_for_body_check(
    db: &QueryDb<CompilerContext>,
    global_id: GlobalDefId,
) -> QueryResult<Option<nia_const_ir::ResolvedConstExpr>> {
    let query_failure = RefCell::new(None);
    let defs = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.defs",
        global_id.module_id,
        || full_module_defs_semantic(db, global_id.module_id),
    )?;
    let source_path = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.source_path",
        global_id.module_id,
        || db.get(ModulePathQuery(global_id.module_id)),
    )?;
    let active_item_tree = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.active_item_tree",
        global_id.module_id,
        || db.get(FullActiveModuleItemTreeQuery(global_id.module_id)),
    )?;
    let filtered_active_item_tree = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.filter_item_tree",
        global_id.module_id,
        || {
            active_item_tree_for_body_check_filter(
                global_id.module_id,
                &defs,
                &active_item_tree,
                nia_body_check::BodyCheckFilter::ReachableItems {
                    functions: &HashSet::new(),
                    globals: &HashSet::from([global_id]),
                    already_checked_functions: None,
                    already_checked_globals: None,
                },
            )
        },
    );
    let graph = QueryModuleGraphLookup::new(db)?;
    let program_defs =
        |module_id| capture_query_failure(&query_failure, full_module_defs_semantic(db, module_id));
    let program_signatures =
        |module_id| capture_query_failure(&query_failure, item_signatures_semantic(db, module_id));
    let program_visible_extensions = |module_id| {
        capture_query_failure(&query_failure, db.get(VisibleExtensionsQuery(module_id)))
            .map(|facts| Arc::clone(&facts.methods))
    };
    let public_surfaces = QueryPublicSurfaceLookup::new(db);
    let using_scope = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.module_using_scope",
        global_id.module_id,
        || db.get(ModuleLexicalUsingScopesQuery(global_id.module_id)),
    )?;
    let source_version = *db.get(ModuleSourceVersionQuery(global_id.module_id))?;
    let origins = db.get(ModuleOriginsQuery(global_id.module_id))?;
    let lowered = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.type_lowering",
        global_id.module_id,
        || type_lowering_semantic(db, global_id.module_id),
    )?;
    let type_resolution = type_resolution_semantic(db, global_id.module_id)?;
    let signatures = item_signatures_semantic(db, global_id.module_id)?;
    let needed_const_exprs = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.needed_const_exprs",
        global_id.module_id,
        || {
            needed_const_exprs_for_active_item_tree(
                &db.context().type_store,
                &filtered_active_item_tree,
                &lowered,
            )
        },
    );
    let symbols = db.context().symbols();
    let const_expr_value_resolution = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.const_expr_value_resolution",
        global_id.module_id,
        || {
            let visible_extensions = || db.get(VisibleExtensionsQuery(global_id.module_id));
            let associated_values =
                LazyAssociatedValueResolver::new(&db.context().type_store, &visible_extensions);
            let values = nia_value_resolve::resolve_module_values_from_exprs_with_associated_values_and_symbols_in_store(
                lowered.const_exprs.iter().filter_map(|(id, expr)| {
                    needed_const_exprs.contains(id).then_some(expr.clone())
                }),
                &defs,
                nia_value_resolve::ProgramDefsContext {
                    defs: Some(&program_defs),
                    graph: Some(&graph),
                },
                &public_surfaces,
                &using_scope.scopes,
                nia_value_resolve::ValueResolveOptions::with_store(
                    Some(&associated_values),
                    Some(&symbols),
                    db.context().node_store(),
                ),
            );
            if let Some(error) = associated_values.take_failure() {
                let _ = capture_query_failure(&query_failure, Err::<(), _>(error));
            }
            values
        },
    );
    let filtered_const_exprs = const_expr_subset_for_ids(&lowered.const_exprs, &needed_const_exprs);
    let lower_with_values = |values: ValueResolution| {
        let locals = time_module_provider(
            db,
            "executable_body_check.const_eval.global_initializer.local_resolution",
            global_id.module_id,
            || {
                nia_local_resolve::resolve_module_locals_from_filtered_active_item_tree_with_origins_and_symbols(
                    &filtered_active_item_tree,
                    &active_item_tree,
                    &defs,
                    &values,
                    Some(source_version),
                    &origins,
                    &symbols,
                )
            },
        )?;
        let semantic_uses = time_module_provider(
            db,
            "executable_body_check.const_eval.global_initializer.semantic_uses",
            global_id.module_id,
            || {
                semantic_use_table_from_resolution_inputs_with_const_expr_values(
                    SemanticUseInputs {
                        module_id: global_id.module_id,
                        node_store: db.context().node_store(),
                        type_store: &db.context().type_store,
                        active_item_tree: &filtered_active_item_tree,
                        values: &values,
                        const_expr_values: Some(&const_expr_value_resolution),
                        const_expr_value_ids: Some(&needed_const_exprs),
                        locals: &locals,
                        type_resolution: &type_resolution,
                        type_lowering: &lowered,
                    },
                )
            },
        );
        let lowered = time_module_provider(
            db,
            "executable_body_check.const_eval.global_initializer.lower_module",
            global_id.module_id,
            || {
                let symbols = db.context().symbols();
                nia_const_check::lower_module_const(nia_const_check::ConstModuleInput {
                    type_store: &db.context().type_store,
                    defs_for_module: Some(&program_defs),
                    signatures_for_module: Some(&program_signatures),
                    visible_extensions_for_module: Some(&program_visible_extensions),
                    active_item_tree: &filtered_active_item_tree,
                    defs: &defs,
                    signatures: &signatures,
                    values: &values,
                    locals: &locals,
                    semantic_uses: &semantic_uses,
                    symbols: &symbols,
                    const_exprs: &filtered_const_exprs,
                    source_path: &source_path,
                })
            },
        )?;
        Ok::<_, nia_ice::Ice>(
            lowered
                .module
                .global_initializers()
                .get(&global_id)
                .or_else(|| {
                    lowered
                        .module
                        .deferred_global_initializers()
                        .get(&global_id)
                })
                .cloned(),
        )
    };
    let values = time_module_provider(
        db,
        "executable_body_check.const_eval.global_initializer.value_resolution",
        global_id.module_id,
        || {
            let visible_extensions = || {
                time_module_provider(
                    db,
                    "executable_body_check.const_eval.global_initializer.visible_extensions",
                    global_id.module_id,
                    || db.get(VisibleExtensionsQuery(global_id.module_id)),
                )
            };
            let associated_values =
                LazyAssociatedValueResolver::new(&db.context().type_store, &visible_extensions);
            let symbols = db.context().symbols();
            let values = nia_value_resolve::resolve_module_values_from_active_item_tree_with_associated_values_and_symbols_in_store(
                &filtered_active_item_tree,
                &defs,
                nia_value_resolve::ProgramDefsContext {
                    defs: Some(&program_defs),
                    graph: Some(&graph),
                },
                &public_surfaces,
                &using_scope.scopes,
                nia_value_resolve::ValueResolveOptions::with_store(
                    Some(&associated_values),
                    Some(&symbols),
                    db.context().node_store(),
                ),
            );
            if let Some(error) = associated_values.take_failure() {
                let _ = capture_query_failure(&query_failure, Err::<(), _>(error));
            }
            values
        },
    );
    let initializer = lower_with_values(values)?;
    match query_failure
        .into_inner()
        .or_else(|| graph.take_failure())
        .or_else(|| public_surfaces.take_failure())
    {
        Some(error) => Err(error),
        None => Ok(initializer),
    }
}

fn executable_program_global_initializer(
    db: &QueryDb<CompilerContext>,
    global_id: GlobalDefId,
    fact_mode: ExecutableFactMode<'_>,
) -> QueryResult<Option<nia_const_ir::ResolvedConstExpr>> {
    if fact_mode.signature_facts_for(global_id.module_id) {
        let lowering = signature_const_module_lowering(db, global_id.module_id)?;
        let module = &lowering.module;
        return Ok(module
            .global_initializers()
            .get(&global_id)
            .or_else(|| module.deferred_global_initializers().get(&global_id))
            .cloned());
    }
    filtered_const_global_initializer_for_body_check(db, global_id)
}

struct ConstBodyModuleInput<'a> {
    module_id: ModuleId,
    defs: &'a DefCollection,
    source_path: &'a SourcePath,
    signatures: &'a ItemSignatures,
    normalization: &'a TypeNormalization,
    lowered: &'a TypeLowering,
    resolution: &'a BodyCheckResolutionInputs,
}

fn const_inputs_for_body_check(
    db: &QueryDb<CompilerContext>,
    module: ConstBodyModuleInput<'_>,
    fact_mode: ExecutableFactMode<'_>,
    global_initializer_cache: Option<
        &Mutex<
            HashMap<ExecutableGlobalInitializerCacheKey, Option<nia_const_ir::ResolvedConstExpr>>,
        >,
    >,
    const_module_cache: Option<&Mutex<HashMap<ModuleId, ConstModuleLowering>>>,
) -> QueryResult<BodyCheckConstInputs> {
    let ConstBodyModuleInput {
        module_id,
        defs,
        source_path,
        signatures,
        normalization,
        lowered,
        resolution: inputs,
    } = module;
    let needed_const_exprs = needed_const_exprs_for_active_item_tree(
        &db.context().type_store,
        &inputs.active_item_tree,
        lowered,
    );
    let filtered_const_exprs = const_expr_subset_for_ids(&lowered.const_exprs, &needed_const_exprs);
    let defs_for_module = |owner| full_module_defs_semantic(db, owner).ok();
    let signatures_for_module = |owner| {
        if fact_mode.signature_facts_for(owner) {
            return db.get(SignatureConstItemSignaturesQuery(owner)).ok();
        }
        item_signatures_semantic(db, owner).ok()
    };
    let visible_extensions_for_module = |owner| {
        db.get(VisibleExtensionsQuery(owner))
            .ok()
            .map(|facts| Arc::clone(&facts.methods))
    };
    let lower_module = || {
        time_module_provider(
            db,
            "executable_body_check.const_eval.lower_module",
            module_id,
            || {
                let symbols = db.context().symbols();
                nia_const_check::lower_module_const(nia_const_check::ConstModuleInput {
                    type_store: &db.context().type_store,
                    defs_for_module: Some(&defs_for_module),
                    signatures_for_module: Some(&signatures_for_module),
                    visible_extensions_for_module: Some(&visible_extensions_for_module),
                    active_item_tree: &inputs.active_item_tree,
                    defs,
                    signatures,
                    values: &inputs.values,
                    locals: &inputs.locals,
                    semantic_uses: &inputs.semantic_uses,
                    symbols: &symbols,
                    const_exprs: &filtered_const_exprs,
                    source_path,
                })
            },
        )
    };
    let module = if let Some(cache) = const_module_cache {
        let cached = cache.lock().get(&module_id).cloned();
        if let Some(module) = cached {
            module
        } else {
            let module = lower_module()?;
            cache.lock().insert(module_id, module.clone());
            module
        }
    } else {
        lower_module()?
    };
    let query_failure = RefCell::new(None);
    let program_module = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_const_module_lowering(db, module_id),
            )
            .map(|lowering| lowering.module.clone());
        }
        capture_query_failure(&query_failure, fact_mode.const_module(db, module_id))
            .map(|lowering| lowering.module.clone())
    };
    let program_source_path = |module_id| {
        capture_query_failure(&query_failure, db.get(ModulePathQuery(module_id)))
            .map(|path| path.as_ref().clone())
    };
    let program_module_path = |module_id| {
        capture_query_failure(&query_failure, db.get(ModuleGraphPathQuery(module_id)))
            .and_then(|path| path.as_ref().clone())
    };
    let program_source_text = |module_id| {
        capture_query_failure(
            &query_failure,
            db.context().loader_facts().module_source_text(module_id),
        )
        .flatten()
    };
    let program_defs =
        |module_id| capture_query_failure(&query_failure, full_module_defs_semantic(db, module_id));
    let program_type_normalization = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_type_normalization_semantic(
                    db,
                    module_id,
                    nia_item_tree::SignatureItemSet::Types,
                ),
            );
        }
        capture_query_failure(&query_failure, type_normalization_semantic(db, module_id))
    };
    let local_trait_impls = RefCell::new(None);
    let trait_impls_for_module = |requested_module_id| {
        if requested_module_id == module_id {
            if let Some(signatures) = fact_mode.non_function_signatures {
                return Some(signatures.trait_impls.clone());
            }
            if local_trait_impls.borrow().is_none() {
                let facts = capture_query_failure(
                    &query_failure,
                    fact_mode.visible_trait_impls(db, module_id),
                )?;
                *local_trait_impls.borrow_mut() = Some(facts);
            }
            return local_trait_impls
                .borrow()
                .as_ref()
                .map(|signatures| signatures.trait_impls.clone());
        }
        if let Some(signatures) = fact_mode.non_function_signatures {
            return Some(signatures.trait_impls.clone());
        }
        capture_query_failure(
            &query_failure,
            fact_mode.visible_trait_impls(db, requested_module_id),
        )
        .map(|impls| impls.trait_impls.clone())
    };
    let program_fieldless_enum = |def_id: GlobalDefId| match fact_mode
        .non_function_signatures
        .and_then(|signatures| signatures.enums.get(&def_id))
    {
        Some(enum_) => enum_.signature.is_fieldless(),
        None => capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )
        .is_some_and(|signatures| {
            signatures
                .semantic
                .enums
                .get(&def_id.def_id)
                .is_some_and(nia_item_signatures::EnumSignature::is_fieldless)
        }),
    };
    let item_signatures_for_module = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_item_signatures_semantic(
                    db,
                    module_id,
                    nia_item_tree::SignatureItemSet::Types,
                ),
            );
        }
        capture_query_failure(&query_failure, item_signatures_semantic(db, module_id))
    };
    let value_signatures_for_module = |module_id| {
        capture_query_failure(
            &query_failure,
            signature_item_signatures_semantic(
                db,
                module_id,
                nia_item_tree::SignatureItemSet::Values,
            ),
        )
    };
    let function_signature = |def_id| {
        capture_query_failure(&query_failure, function_signature_semantic(db, def_id)).flatten()
    };
    let local_visible_extensions = RefCell::new(None);
    let visible_extensions_for_module = |requested_module_id| {
        if requested_module_id == module_id {
            if local_visible_extensions.borrow().is_none() {
                let facts = capture_query_failure(
                    &query_failure,
                    db.get(VisibleExtensionsQuery(module_id)),
                )?;
                *local_visible_extensions.borrow_mut() = Some(facts);
            }
            return local_visible_extensions
                .borrow()
                .as_ref()
                .map(|extensions| extensions.methods.clone());
        }
        capture_query_failure(
            &query_failure,
            db.get(VisibleExtensionsQuery(requested_module_id)),
        )
        .map(|extensions| extensions.methods.clone())
    };
    let program_global_initializer = |global_id| {
        if let Some(cache) = global_initializer_cache {
            let key = ExecutableGlobalInitializerCacheKey {
                global_id,
                uses_signature_facts: fact_mode.signature_facts_for(global_id.module_id),
            };
            // Keep query evaluation outside the lock; it may recursively access
            // other executable facts that share this cache.
            let cached_initializer = { cache.lock().get(&key).cloned() };
            let initializer = if let Some(initializer) = cached_initializer {
                initializer
            } else {
                let initializer = capture_query_failure(
                    &query_failure,
                    executable_program_global_initializer(db, global_id, fact_mode),
                )
                .flatten();
                cache.lock().entry(key).or_insert(initializer).clone()
            };
            return initializer;
        }
        capture_query_failure(
            &query_failure,
            executable_program_global_initializer(db, global_id, fact_mode),
        )
        .flatten()
    };
    let target = db.get(CompilerTargetQuery)?;
    let symbols = db.context().symbols();
    let source_text = db
        .context()
        .loader_facts()
        .module_source_text(module_id)?
        .unwrap_or_else(|| Arc::from(""));
    let program_package_for_module = |requested_module_id: ModuleId| {
        let graph =
            capture_query_failure(&query_failure, db.context().loader_facts().module_graph())?;
        let runtime = db.context().loader_facts().runtime();
        if graph.current_package_root(requested_module_id) == graph.std_package_root() {
            let pkg = nia_package_metadata::PackageId::toolchain("std");
            return Some((pkg.namespace, pkg.name, pkg.version.as_str().to_owned()));
        }
        if graph.current_package_root(requested_module_id) == graph.runtime_package_root()
            && let nia_toolchain::RuntimeSpec::Source(r) = &runtime
        {
            let pkg = r.package().id();
            return Some((
                pkg.namespace.clone(),
                pkg.name.clone(),
                pkg.version.as_str().to_owned(),
            ));
        }
        let pkg = db.context().current_package()?;
        Some((
            pkg.namespace.clone(),
            pkg.name.clone(),
            pkg.version.as_str().to_owned(),
        ))
    };
    let const_input = nia_const_check::ConstInput {
        type_store: &db.context().type_store,
        module: &module.module,
        defs,
        values: &inputs.values,
        locals: &inputs.locals,
        semantic_uses: &inputs.semantic_uses,
        symbols: &symbols,
        lowered,
        signatures,
        normalization,
        target: &target,
        source_path,
        source_text: &source_text,
        program: nia_const_check::ConstProgramContext {
            module: Some(&program_module),
            source_path: Some(&program_source_path),
            module_path: Some(&program_module_path),
            source_text: Some(&program_source_text),
            defs: Some(&program_defs),
            type_normalizations: Some(&program_type_normalization),
            signatures: Some(&item_signatures_for_module),
            function_signature: Some(&function_signature),
            value_signatures: Some(&value_signatures_for_module),
            const_values: None,
            global_initializer: Some(&program_global_initializer),
            program_fieldless_enum: Some(&program_fieldless_enum),
            trait_impls_for_module: Some(&trait_impls_for_module),
            visible_extensions: Some(&visible_extensions_for_module),
            package_for_module: Some(&program_package_for_module),
        },
    };
    let mut array_lengths = time_module_provider(
        db,
        "executable_body_check.const_eval.array_lengths",
        module_id,
        || nia_const_check::compute_module_const_array_lengths(const_input),
    )?;
    array_lengths.diagnostics.append_from(&module.diagnostics);
    let enum_values = time_module_provider(
        db,
        "executable_body_check.const_eval.enum_values",
        module_id,
        || nia_const_check::compute_module_const_enum_values(const_input, array_lengths.clone()),
    )?;
    let values = time_module_provider(
        db,
        "executable_body_check.const_eval.values",
        module_id,
        || {
            nia_const_check::compute_module_const_values(
                const_input,
                array_lengths.clone(),
                enum_values.clone(),
            )
        },
    )?;
    let output = BodyCheckConstInputs {
        module,
        array_lengths,
        enum_values,
        values,
    };
    match query_failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(output),
    }
}

pub(super) fn body_check_with_filter_and_layouts(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    filter: nia_body_check::BodyCheckFilter<'_>,
    layouts: Option<Arc<nia_layout::Layouts>>,
    program_layouts_override: Option<&dyn Fn(ModuleId) -> Option<Arc<nia_layout::Layouts>>>,
    non_function_signatures_override: Option<&ProgramExecutableNonFunctionSignatures>,
    seed: Option<nia_body_check::BodyCheckSeed<'_>>,
) -> QueryResult<nia_body_check::BodyCheck> {
    Ok(body_check_with_filter_and_layouts_with_inputs(
        db,
        ExecutableBodyCheckInput {
            module_id,
            filter,
            layouts,
            program_layouts_override,
            fact_mode: match non_function_signatures_override {
                Some(program_signatures) => ExecutableFactMode {
                    finalizing: false,
                    non_function_signatures: Some(program_signatures),
                    reachable_body_modules: None,
                },
                None => ExecutableFactMode::full(),
            },
            resolution_inputs: None,
            seed,
            global_initializer_cache: None,
            const_module_cache: None,
            const_inputs: None,
            program_function_signature_cache: None,
            product: nia_body_check::BodyCheckProduct::Full,
            prechecked: None,
        },
    )?
    .body_check)
}

pub(super) fn provide_const_declaration_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ConstDeclarationCheck> {
    let check = body_check_with_filter_and_layouts_with_inputs(
        db,
        ExecutableBodyCheckInput {
            module_id,
            filter: nia_body_check::BodyCheckFilter::ConstDeclarations,
            layouts: None,
            program_layouts_override: None,
            fact_mode: ExecutableFactMode::full(),
            resolution_inputs: None,
            seed: None,
            global_initializer_cache: None,
            const_module_cache: None,
            const_inputs: None,
            program_function_signature_cache: None,
            product: nia_body_check::BodyCheckProduct::FactsOnly,
            prechecked: None,
        },
    )?
    .body_check;
    Ok(ConstDeclarationCheck {
        body_check_rejections: check.body_check_rejections,
        provider_demands: check.provider_demands,
        diagnostic_owners: check.diagnostic_owners,
        diagnostics: check.diagnostics,
    })
}

pub(in crate::query) fn provide_inferred_module_value_types(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<InferredModuleValueTypes> {
    time_module_provider(db, "inferred_module_value_types", module_id, || {
        let defs = full_module_defs_semantic(db, module_id)?;
        let value_count = defs
            .defs
            .iter()
            .filter(|(_, def)| matches!(def.kind, DefKind::Global | DefKind::Const))
            .count();
        let mut global_types = HashMap::new();
        let mut const_types = HashMap::new();
        let mut final_check = None;
        let mut reached_fixed_point = false;

        for _ in 0..=value_count {
            let seed = nia_body_check::BodyCheckSeed {
                global_types: &global_types,
                const_types: &const_types,
                global_type_issues: None,
            };
            let checked = body_check_with_filter_and_layouts_with_inputs(
                db,
                ExecutableBodyCheckInput {
                    module_id,
                    filter: nia_body_check::BodyCheckFilter::ModuleValueTypes,
                    layouts: None,
                    program_layouts_override: None,
                    fact_mode: ExecutableFactMode::full(),
                    resolution_inputs: None,
                    seed: Some(seed),
                    global_initializer_cache: None,
                    const_module_cache: None,
                    const_inputs: None,
                    program_function_signature_cache: None,
                    product: nia_body_check::BodyCheckProduct::FactsOnly,
                    prechecked: None,
                },
            )?;
            let global_types_changed = merge_inferred_value_types(
                &db.context().type_store,
                "global",
                &mut global_types,
                &checked.body_check.facts.global_types,
            )?;
            let const_types_changed = merge_inferred_value_types(
                &db.context().type_store,
                "const",
                &mut const_types,
                &checked.body_check.facts.const_types,
            )?;
            let changed = global_types_changed || const_types_changed;
            final_check = Some(checked.body_check);
            if !changed {
                reached_fixed_point = true;
                break;
            }
        }

        if !reached_fixed_point {
            return Err(QueryError::internal(format!(
                "module value type inference exceeded its declaration bound of {value_count}"
            )));
        }

        let checked = final_check.ok_or_else(|| {
            QueryError::internal("module value type inference did not execute a body-check pass")
        })?;
        let mut type_issues = checked.global_type_issues.clone();
        type_issues.retain(|global_id, _| !global_types.contains_key(global_id));
        Ok(InferredModuleValueTypes {
            global_types,
            const_types,
            global_type_issues: type_issues,
        })
    })
}

fn merge_inferred_value_types(
    type_store: &nia_ty::TypeStore,
    declaration_kind: &str,
    established: &mut HashMap<GlobalDefId, InternedTyId>,
    discovered: &HashMap<GlobalDefId, InternedTyId>,
) -> QueryResult<bool> {
    let mut changed = false;
    for (def_id, ty) in discovered {
        if type_contains_error_recovery(type_store, *ty) {
            continue;
        }
        match established.get(def_id) {
            Some(previous) if previous != ty => {
                if !type_contains_error_recovery(type_store, *previous) {
                    return Err(QueryError::internal(format!(
                        "{declaration_kind} type inference changed an established type for {def_id:?}"
                    )));
                }
                established.insert(*def_id, *ty);
                changed = true;
            }
            Some(_) => {}
            None => {
                established.insert(*def_id, *ty);
                changed = true;
            }
        }
    }
    Ok(changed)
}

pub(super) fn module_has_const_declarations(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<bool> {
    let active = db.get(FullActiveModuleItemTreeQuery(module_id))?;
    Ok(active.items.iter().any(|item| match &item.kind {
        nia_item_tree::ItemTreeNodeKind::Function(function) => function.is_const,
        nia_item_tree::ItemTreeNodeKind::Trait(item_trait) => item_trait
            .methods
            .iter()
            .any(|method| method.function.is_const),
        nia_item_tree::ItemTreeNodeKind::Extend(extend) => {
            extend.methods.iter().any(|method| method.function.is_const)
        }
        _ => false,
    }))
}

pub(super) struct ExecutableBodyCheckInput<'a> {
    pub module_id: ModuleId,
    pub filter: nia_body_check::BodyCheckFilter<'a>,
    pub layouts: Option<Arc<nia_layout::Layouts>>,
    pub program_layouts_override: Option<&'a dyn Fn(ModuleId) -> Option<Arc<nia_layout::Layouts>>>,
    pub fact_mode: ExecutableFactMode<'a>,
    pub resolution_inputs: Option<BodyCheckResolutionInputs>,
    pub seed: Option<nia_body_check::BodyCheckSeed<'a>>,
    pub global_initializer_cache: Option<
        &'a Mutex<
            HashMap<ExecutableGlobalInitializerCacheKey, Option<nia_const_ir::ResolvedConstExpr>>,
        >,
    >,
    pub const_module_cache: Option<&'a Mutex<HashMap<ModuleId, ConstModuleLowering>>>,
    pub const_inputs: Option<(&'a ConstCheck, &'a nia_const_ir::ResolvedConstModule)>,
    pub program_function_signature_cache:
        Option<&'a Mutex<HashMap<GlobalDefId, ProgramFunctionSignature>>>,
    pub product: nia_body_check::BodyCheckProduct,
    pub prechecked: Option<nia_body_check::PrecheckedBodyCheck>,
}

type ExecutableProgramLayoutCache<'a> = (
    &'a RefCell<HashMap<ModuleId, ModuleLayouts>>,
    &'a RefCell<Option<QueryError>>,
);

pub(super) fn body_check_with_filter_and_layouts_with_inputs(
    db: &QueryDb<CompilerContext>,
    input: ExecutableBodyCheckInput<'_>,
) -> QueryResult<BodyCheckWithResolutionInputs> {
    body_check_with_inputs(db, input, None)
}

pub(in crate::query) fn editor_receiver_methods(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    receiver: nia_span::Span,
    lookup: nia_body_check::EditorMemberLookup<'_>,
) -> QueryResult<(
    Option<nia_body_check::EditorReceiver>,
    Vec<crate::ProviderDemand>,
)> {
    let probe = nia_body_check::EditorMethodProbe::new(receiver, lookup);
    let checked = editor_body_at(db, module_id, receiver, Some(&probe))?;
    Ok((
        probe.into_receiver(),
        checked
            .body_check
            .provider_demands
            .iter()
            .cloned()
            .collect(),
    ))
}

pub(in crate::query) fn editor_body_at(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    site: Span,
    probe: Option<&nia_body_check::EditorMethodProbe<'_>>,
) -> QueryResult<BodyCheckWithResolutionInputs> {
    let defs = full_module_defs_semantic(db, module_id)?;
    let owner = defs
        .defs
        .iter()
        .filter(|(_, def)| {
            matches!(
                def.kind,
                nia_defs::DefKind::Function
                    | nia_defs::DefKind::Method
                    | nia_defs::DefKind::TraitMethod
            ) && def.span.start <= site.start
                && site.end <= def.span.end
        })
        .min_by_key(|(_, def)| def.span.len());
    let functions: HashSet<_> = owner
        .into_iter()
        .map(|(def_id, _)| GlobalDefId { module_id, def_id })
        .collect();
    let filter = if functions.is_empty() {
        nia_body_check::BodyCheckFilter::All
    } else {
        nia_body_check::BodyCheckFilter::ReachableFunctions(&functions)
    };
    body_check_with_inputs(
        db,
        ExecutableBodyCheckInput {
            module_id,
            filter,
            layouts: None,
            program_layouts_override: None,
            fact_mode: ExecutableFactMode::full(),
            resolution_inputs: None,
            seed: None,
            global_initializer_cache: None,
            const_module_cache: None,
            const_inputs: None,
            program_function_signature_cache: None,
            product: nia_body_check::BodyCheckProduct::FactsOnly,
            prechecked: None,
        },
        probe,
    )
}

fn body_check_with_inputs(
    db: &QueryDb<CompilerContext>,
    input: ExecutableBodyCheckInput<'_>,
    editor_methods: Option<&nia_body_check::EditorMethodProbe<'_>>,
) -> QueryResult<BodyCheckWithResolutionInputs> {
    let ExecutableBodyCheckInput {
        module_id,
        filter,
        layouts,
        program_layouts_override,
        fact_mode,
        resolution_inputs,
        seed,
        global_initializer_cache,
        const_module_cache,
        const_inputs,
        program_function_signature_cache,
        product,
        prechecked,
    } = input;
    let query_failure = RefCell::new(None);
    let source_version = *db.get(ModuleSourceVersionQuery(module_id))?;
    let origins = db.get(ModuleOriginsQuery(module_id))?;
    let active_item_tree = db.get(FullActiveModuleItemTreeQuery(module_id))?;
    let defs = full_module_defs_semantic(db, module_id)?;
    let program_defs =
        |module_id| capture_query_failure(&query_failure, full_module_defs_semantic(db, module_id));
    let type_resolution = type_resolution_semantic(db, module_id)?;
    let lowered = type_lowering_semantic(db, module_id)?;
    let executable_reachable_filter = matches!(
        filter,
        nia_body_check::BodyCheckFilter::ReachableItems { .. }
            | nia_body_check::BodyCheckFilter::ReachableFunctions(_)
    );
    let filtered_inputs = match resolution_inputs {
        Some(inputs) => inputs,
        None => {
            let input_filter = if executable_reachable_filter {
                nia_body_check::BodyCheckFilter::All
            } else {
                filter
            };
            body_check_resolution_inputs_for_filter(
                db,
                module_id,
                input_filter,
                BodyCheckResolutionContext {
                    source_version,
                    origins: &origins,
                    active_item_tree: active_item_tree.clone(),
                    defs: &defs,
                    type_resolution: &type_resolution,
                    lowered: &lowered,
                },
            )?
        }
    };
    let inputs = &filtered_inputs;
    let source_path = db.get(ModulePathQuery(module_id))?;
    let source_text = db
        .context()
        .loader_facts()
        .module_source_text(module_id)?
        .unwrap_or_else(|| Arc::from(""));
    let signatures = db.get(BodyLocalItemSignaturesQuery(module_id))?;
    let normalization = db.get(TypeNormalizationQuery(module_id))?;
    let extension_method_normalization = |module_id| {
        capture_query_failure(
            &query_failure,
            signature_type_normalization_semantic(
                db,
                module_id,
                nia_item_tree::SignatureItemSet::Traits,
            ),
        )
    };
    let mut filtered_const_inputs = None;
    let full_const_values;
    let full_const_array_lengths;
    let full_const_module;
    let (body_const, const_module) = if let Some((const_eval, const_module)) = const_inputs {
        (
            nia_body_check::BodyConst {
                values: &const_eval.values,
                symbolic_locals: &const_eval.symbolic_locals,
                failed: &const_eval.failed,
                typed_values: &const_eval.typed_values,
                array_lengths: &const_eval.array_lengths,
                failed_const_exprs: &const_eval.failed_const_exprs,
                symbolic_const_exprs: &const_eval.symbolic_const_exprs,
            },
            const_module,
        )
    } else {
        match filter {
            nia_body_check::BodyCheckFilter::All
            | nia_body_check::BodyCheckFilter::ConstDeclarations
            | nia_body_check::BodyCheckFilter::ModuleValueTypes => {
                full_const_values = db.get(ConstValuesQuery(module_id))?;
                full_const_array_lengths = db.get(ConstArrayLengthsQuery(module_id))?;
                full_const_module = db.get(ConstModuleQuery(module_id))?;
                (
                    nia_body_check::BodyConst::from_phases(
                        &full_const_values,
                        &full_const_array_lengths,
                    ),
                    full_const_module.module.as_ref(),
                )
            }
            _ => {
                let filtered = filtered_const_inputs.insert(time_module_provider(
                    db,
                    "executable_body_check.const_inputs",
                    module_id,
                    || {
                        const_inputs_for_body_check(
                            db,
                            ConstBodyModuleInput {
                                module_id,
                                defs: &defs,
                                source_path: &source_path,
                                signatures: &signatures,
                                normalization: &normalization.semantic,
                                lowered: &lowered,
                                resolution: inputs,
                            },
                            fact_mode,
                            global_initializer_cache,
                            const_module_cache,
                        )
                    },
                )?);
                (
                    nia_body_check::BodyConst::from_phases(
                        &filtered.values,
                        &filtered.array_lengths,
                    ),
                    filtered.module.module.as_ref(),
                )
            }
        }
    };
    let layouts = match (layouts, editor_methods) {
        (None, None) => Some(Arc::clone(&db.get(LayoutsQuery(module_id))?.semantic)),
        (layouts, _) => layouts,
    };
    // A receiver probe can finish using signatures and intrinsic sizedness.
    let deferred_layouts = std::cell::LazyCell::new(|| {
        capture_query_failure(&query_failure, db.get(LayoutsQuery(module_id)))
            .map(|layouts| Arc::clone(&layouts.semantic))
    });
    let layouts: &dyn nia_layout::LocalLayouts = match layouts.as_deref() {
        Some(layouts) => layouts,
        None => &deferred_layouts,
    };
    let program_layouts = |module_id| {
        if let Some(program_layouts) = program_layouts_override {
            match capture_query_failure(&query_failure, Ok(program_layouts(module_id))) {
                Some(Some(layouts)) => return Some(layouts),
                Some(None) => {}
                None => return None,
            }
        }
        capture_query_failure(&query_failure, db.get(SignatureLayoutsQuery(module_id)))
            .map(|layouts| Arc::clone(&layouts.semantic))
    };
    let type_layout = |ty| {
        capture_query_failure(
            &query_failure,
            db.get(ConcreteTypeLayoutQuery(module_id, ty)),
        )
        .is_some_and(|has_layout| *has_layout)
    };
    let empty_extensions = nia_defs::VisibleExtensionMethods::default();
    let lazy_extensions = || {
        capture_query_failure(&query_failure, db.get(VisibleExtensionsQuery(module_id)))
            .map(|extensions| extensions.methods.clone())
            .unwrap_or_default()
    };
    let empty_program_extension_methods = nia_defs::ExtensionMethods::default();
    let program_extension_methods = &empty_program_extension_methods;
    let program_extension_method_by_id = |def_id: GlobalDefId| {
        capture_query_failure(&query_failure, db.get(ExtensionMethodByIdQuery(def_id)))
            .and_then(|method| method.method.clone())
    };
    let program_extension_methods_named = |name: &SymbolId| {
        capture_query_failure(&query_failure, db.get(ExtensionMethodsNamedQuery(*name)))
            .map(|methods| methods.methods.clone())
            .unwrap_or_default()
    };
    let extension_providers = RefCell::new(HashMap::new());
    let module_extension_methods_named = |module_id, name: &SymbolId| {
        extension_providers
            .borrow_mut()
            .entry(module_id)
            .or_insert_with(|| {
                capture_query_failure(
                    &query_failure,
                    db.get(ExtensionProviderModuleFactsQuery(module_id)),
                )
            })
            .as_ref()
            .map(|facts| facts.methods.methods_named(name).cloned().collect())
            .unwrap_or_default()
    };
    let member_graph = QueryModuleGraphLookup::new(db)?;
    let member_visibility_allows = |visibility, defining_module| {
        nia_imports::visibility_allows(visibility, &member_graph, defining_module, module_id)
    };
    let program_type_normalization = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_type_normalization_semantic(
                    db,
                    module_id,
                    nia_item_tree::SignatureItemSet::Types,
                ),
            );
        }
        capture_query_failure(&query_failure, type_normalization_semantic(db, module_id))
    };
    let local_program_function_signature_cache =
        RefCell::new(HashMap::<GlobalDefId, ProgramFunctionSignature>::new());
    let program_function_signature = |def_id: GlobalDefId| {
        if let Some(cache) = program_function_signature_cache
            && let Some(signature) = cache.lock().get(&def_id).cloned()
        {
            return Some(signature);
        }
        if let Some(signature) = local_program_function_signature_cache.borrow().get(&def_id) {
            return Some(signature.clone());
        }
        if def_id.module_id == module_id {
            return signatures
                .functions
                .get(&def_id.def_id)
                .cloned()
                .map(|signature| {
                    let signature = ProgramFunctionSignature {
                        name: defs
                            .defs
                            .get(def_id.def_id)
                            .map(|def| def.name)
                            .unwrap_or_default(),
                        signature,
                    };
                    local_program_function_signature_cache
                        .borrow_mut()
                        .insert(def_id, signature.clone());
                    signature
                });
        }
        let signature =
            capture_query_failure(&query_failure, function_signature_semantic(db, def_id))??;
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
        if let Some(cache) = program_function_signature_cache {
            cache.lock().insert(def_id, signature.clone());
        } else {
            local_program_function_signature_cache
                .borrow_mut()
                .insert(def_id, signature.clone());
        }
        Some(signature)
    };
    let program_global_signature = |def_id: GlobalDefId| {
        let signature = capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Values,
            )),
        )?
        .semantic
        .globals
        .get(&def_id.def_id)
        .cloned()?;
        let (value_type, type_issue) = if let Some(explicit) = signature.explicit_type {
            (Some(explicit), None)
        } else {
            match db.get(InferredModuleValueTypesQuery(def_id.module_id)) {
                Ok(inferred) => (
                    inferred.global_types.get(&def_id).copied(),
                    inferred.global_type_issues.get(&def_id).copied(),
                ),
                Err(QueryError::Cycle { cycle })
                    if cycle
                        .iter()
                        .any(|frame| frame.name == InferredModuleValueTypesQuery::name()) =>
                {
                    (
                        None,
                        Some(nia_item_signatures::ProgramGlobalTypeIssue::CyclicInference),
                    )
                }
                Err(error) => {
                    query_failure.borrow_mut().get_or_insert(error);
                    (None, None)
                }
            }
        };
        Some(ProgramGlobalSignature {
            signature,
            value_type,
            type_issue,
        })
    };
    let program_const_signature = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Values,
            )),
        )?
        .semantic
        .consts
        .get(&def_id.def_id)
        .cloned()
        .map(|signature| {
            let value_type = if let Some(explicit) = signature.explicit_type {
                Some(explicit)
            } else {
                match db.get(InferredModuleValueTypesQuery(def_id.module_id)) {
                    Ok(inferred) => inferred.const_types.get(&def_id).copied(),
                    Err(QueryError::Cycle { cycle })
                        if cycle
                            .iter()
                            .any(|frame| frame.name == InferredModuleValueTypesQuery::name()) =>
                    {
                        None
                    }
                    Err(error) => {
                        query_failure.borrow_mut().get_or_insert(error);
                        None
                    }
                }
            };
            ProgramConstSignature {
                signature,
                value_type,
            }
        })
    };
    let program_struct_signature = |def_id: GlobalDefId| {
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
    let program_union_signature = |def_id: GlobalDefId| {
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
    let program_enum_signature = |def_id: GlobalDefId| {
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
    let program_trait_signature = |def_id: GlobalDefId| {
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
    let program_type_alias_signature = |def_id: GlobalDefId| {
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
    let trait_method_index = std::cell::OnceCell::new();
    let load_trait_method_index = || {
        trait_method_index
            .get_or_init(|| capture_query_failure(&query_failure, fact_mode.trait_method_index(db)))
            .as_ref()
    };
    let program_traits_by_method_name = |name: &SymbolId| {
        load_trait_method_index()
            .map(|index| index.trait_ids_with_method_named(name))
            .unwrap_or_default()
    };
    let program_trait_owning_method = |method_id: GlobalDefId| {
        load_trait_method_index()?
            .trait_owning_method_id(method_id)
            .and_then(|trait_id| {
                program_trait_signature(trait_id).map(|signature| (trait_id, signature))
            })
    };
    let resolver_program_signatures = ProgramSignatureResolvers {
        function: &program_function_signature,
        global: &program_global_signature,
        const_eval: &program_const_signature,
        struct_: &program_struct_signature,
        union: &program_union_signature,
        enum_: &program_enum_signature,
        trait_: &program_trait_signature,
        type_alias: &program_type_alias_signature,
        trait_ids_with_method_named: &program_traits_by_method_name,
        trait_owning_method: &program_trait_owning_method,
    };
    let map_program_signatures =
        fact_mode
            .non_function_signatures
            .map(|signatures| ProgramNonFunctionSignatureMaps {
                globals: &signatures.globals,
                consts: &signatures.consts,
                structs: &signatures.structs,
                unions: &signatures.unions,
                enums: &signatures.enums,
                traits: &signatures.traits,
                type_aliases: &signatures.type_aliases,
                trait_method_index: &signatures.trait_method_index,
            });
    let program_signature_lookup = BodyProgramSignatureLookup {
        functions: &program_function_signature,
        fallback: resolver_program_signatures,
        maps: map_program_signatures,
    };
    let visible_trait_impls;
    let program_signatures = if let Some(signatures) = fact_mode.non_function_signatures {
        ProgramSignatureContext::new_indexed(
            &program_signature_lookup,
            &signatures.trait_impls,
            &signatures.trait_impl_index,
        )
    } else {
        visible_trait_impls = fact_mode.visible_trait_impls(db, module_id)?;
        ProgramSignatureContext::new_indexed(
            &program_signature_lookup,
            &visible_trait_impls.trait_impls,
            &visible_trait_impls.trait_impl_index,
        )
    };
    let item_signatures_for_module = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_item_signatures_semantic(
                    db,
                    module_id,
                    nia_item_tree::SignatureItemSet::Types,
                ),
            );
        }
        capture_query_failure(&query_failure, item_signatures_semantic(db, module_id))
    };
    let executable_program_const_array_lengths =
        RefCell::new(HashMap::<ModuleId, Arc<nia_const_check::ConstArrayLengths>>::new());
    let executable_program_const_values =
        RefCell::new(HashMap::<ModuleId, Arc<nia_const_check::ConstValues>>::new());
    let program_const_array_lengths = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            if !executable_program_const_array_lengths
                .borrow()
                .contains_key(&module_id)
                && let Some(array_lengths) = capture_query_failure(
                    &query_failure,
                    signature_const_array_lengths(db, module_id, fact_mode.non_function_signatures),
                )
            {
                executable_program_const_array_lengths
                    .borrow_mut()
                    .insert(module_id, Arc::new(array_lengths));
            }
            return executable_program_const_array_lengths
                .borrow()
                .get(&module_id)
                .cloned();
        }
        if let Some(signatures) = fact_mode.non_function_signatures {
            if !executable_program_const_array_lengths
                .borrow()
                .contains_key(&module_id)
            {
                let array_lengths = with_const_input_and_program_facts(
                    db,
                    module_id,
                    Some(signatures),
                    |module_id| fact_mode.signature_facts_for(module_id),
                    |input, module| {
                        let mut array_lengths =
                            nia_const_check::compute_module_const_array_lengths(input)?;
                        array_lengths.diagnostics.append_from(&module.diagnostics);
                        Ok(array_lengths)
                    },
                );
                if let Some(array_lengths) = capture_query_failure(&query_failure, array_lengths) {
                    executable_program_const_array_lengths
                        .borrow_mut()
                        .insert(module_id, Arc::new(array_lengths));
                }
            }
            return executable_program_const_array_lengths
                .borrow()
                .get(&module_id)
                .cloned();
        }
        capture_query_failure(&query_failure, db.get(ConstArrayLengthsQuery(module_id)))
    };
    let program_const_values = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            if !executable_program_const_values
                .borrow()
                .contains_key(&module_id)
                && let Some(values) = capture_query_failure(
                    &query_failure,
                    signature_const_values(db, module_id, fact_mode.non_function_signatures),
                )
            {
                executable_program_const_values
                    .borrow_mut()
                    .insert(module_id, Arc::new(values));
            }
            return executable_program_const_values
                .borrow()
                .get(&module_id)
                .cloned();
        }
        if let Some(signatures) = fact_mode.non_function_signatures {
            if !executable_program_const_values
                .borrow()
                .contains_key(&module_id)
            {
                let array_lengths = program_const_array_lengths(module_id)?;
                let enum_values = with_const_input_and_program_facts(
                    db,
                    module_id,
                    Some(signatures),
                    |module_id| fact_mode.signature_facts_for(module_id),
                    |input, module| {
                        let mut enum_values = nia_const_check::compute_module_const_enum_values(
                            input,
                            Arc::unwrap_or_clone(Arc::clone(&array_lengths)),
                        )?;
                        enum_values.diagnostics.append_from(&module.diagnostics);
                        Ok(enum_values)
                    },
                );
                let enum_values = capture_query_failure(&query_failure, enum_values)?;
                let values = with_const_input_and_program_facts(
                    db,
                    module_id,
                    Some(signatures),
                    |module_id| fact_mode.signature_facts_for(module_id),
                    |input, module| {
                        let mut values = nia_const_check::compute_module_const_values(
                            input,
                            Arc::unwrap_or_clone(array_lengths),
                            enum_values,
                        )?;
                        values.diagnostics.append_from(&module.diagnostics);
                        Ok(values)
                    },
                );
                if let Some(values) = capture_query_failure(&query_failure, values) {
                    executable_program_const_values
                        .borrow_mut()
                        .insert(module_id, Arc::new(values));
                }
            }
            return executable_program_const_values
                .borrow()
                .get(&module_id)
                .cloned();
        }
        capture_query_failure(
            &query_failure,
            if fact_mode.finalizing {
                db.get(FinalConstValuesQuery(module_id))
                    .map(|values| values.as_ref().clone())
            } else {
                db.get(ConstValuesQuery(module_id))
            },
        )
    };
    let program_const_module = |module_id| {
        if fact_mode.signature_facts_for(module_id) {
            return capture_query_failure(
                &query_failure,
                signature_const_module_lowering(db, module_id),
            )
            .map(|lowering| lowering.module.clone());
        }
        capture_query_failure(&query_failure, fact_mode.const_module(db, module_id))
            .map(|lowering| lowering.module.clone())
    };
    let program_visible_extensions = |module_id| {
        capture_query_failure(&query_failure, db.get(VisibleExtensionsQuery(module_id)))
            .map(|extensions| extensions.methods.clone())
    };
    let program_module_source_path = |module_id| {
        capture_query_failure(
            &query_failure,
            db.context().loader_facts().module_path(module_id),
        )
        .flatten()
    };
    let program_module_path = |module_id| {
        capture_query_failure(&query_failure, db.get(ModuleGraphPathQuery(module_id)))
            .and_then(|path| path.as_ref().clone())
    };
    let program_module_source_text = |module_id| {
        capture_query_failure(
            &query_failure,
            db.context().loader_facts().module_source_text(module_id),
        )
        .flatten()
    };
    let target = db.get(CompilerTargetQuery)?;
    let cpu_features = *db.get(CompilerCpuFeaturesQuery)?;
    let program_package_for_module = |requested_module_id: ModuleId| {
        let graph =
            capture_query_failure(&query_failure, db.context().loader_facts().module_graph())?;
        let runtime = db.context().loader_facts().runtime();
        if graph.current_package_root(requested_module_id) == graph.std_package_root() {
            let pkg = nia_package_metadata::PackageId::toolchain("std");
            return Some((pkg.namespace, pkg.name, pkg.version.as_str().to_owned()));
        }
        if graph.current_package_root(requested_module_id) == graph.runtime_package_root()
            && let nia_toolchain::RuntimeSpec::Source(r) = &runtime
        {
            let pkg = r.package().id();
            return Some((
                pkg.namespace.clone(),
                pkg.name.clone(),
                pkg.version.as_str().to_owned(),
            ));
        }
        let pkg = db.context().current_package()?;
        Some((
            pkg.namespace.clone(),
            pkg.name.clone(),
            pkg.version.as_str().to_owned(),
        ))
    };
    // Body checking runs after const analysis, so it reads types with their
    // const expressions resolved: an alias whose target computes a length is
    // expanded with that computation bound to the alias's arguments.
    let body_normalization = checked_type_normalization(
        db,
        module_id,
        &lowered,
        &normalization.semantic,
        body_const.symbolic_const_exprs,
    )?;
    let run_body_check =
        |inputs: &BodyCheckResolutionInputs,
         body_const: nia_body_check::BodyConst<'_>,
         const_module: &nia_const_ir::ResolvedConstModule,
         filter: nia_body_check::BodyCheckFilter<'_>,
         prechecked: Option<nia_body_check::PrecheckedBodyCheck>| {
            let input = nia_body_check::BodyCheckInput {
                type_store: &db.context().type_store,
                source_version: Some(source_version),
                source_path: &source_path,
                source_text: &source_text,
                symbols: &db.context().symbols(),
                origins: &origins,
                active_item_tree: &inputs.active_item_tree,
                defs: &defs,
                values: &inputs.values,
                locals: &inputs.locals,
                semantic_uses: &inputs.semantic_uses,
                type_resolution: &type_resolution,
                lowered: &lowered,
                signatures: nia_body_check::BodyLocalSignatures::from_item_signatures(&signatures),
                const_signatures: &signatures,
                normalization: &body_normalization,
                seed,
                target: target.as_ref(),
                cpu_features,
                const_eval: body_const,
                const_module,
                layouts,
                extensions: &empty_extensions,
                lazy_extensions: Some(&lazy_extensions),
                program_extension_methods,
                program: nia_body_check::BodyProgramContext {
                    defs: Some(&program_defs),
                    module_source_path: Some(&program_module_source_path),
                    module_path: Some(&program_module_path),
                    module_source_text: Some(&program_module_source_text),
                    type_normalizations: Some(&program_type_normalization),
                    extension_type_normalizations: Some(&extension_method_normalization),
                    signatures: Some(&item_signatures_for_module),
                    layouts: Some(&program_layouts),
                    type_layout: Some(&type_layout),
                    visible_extensions: Some(&program_visible_extensions),
                    extension_method_by_id: Some(&program_extension_method_by_id),
                    extension_methods_named: Some(&program_extension_methods_named),
                    module_extension_methods_named: Some(&module_extension_methods_named),
                    member_visibility_allows: Some(&member_visibility_allows),
                    package_for_module: Some(&program_package_for_module),
                },
                program_signatures,
                function_scope: nia_body_check::FunctionCheckScope::ProgramSignatures,
                program_const: nia_body_check::ProgramConstMaps {
                    values: &program_const_values,
                    array_lengths: &program_const_array_lengths,
                    module: &program_const_module,
                },
                filter,
                product,
                prechecked,
            };
            let timings = db.context().timings();
            if let Some(probe) = editor_methods {
                nia_body_check::check_editor_methods(input, timings, probe)
            } else {
                nia_body_check::check_module_bodies_with_program_signatures_and_layouts_with_timings(
                    input, timings,
                )
            }
        };
    let body_check = run_body_check(inputs, body_const, const_module, filter, prechecked);
    if let Some(error) = body_check.internal_error.clone() {
        return Err(error.into());
    }
    let stored_inputs = match (product, filter) {
        (
            nia_body_check::BodyCheckProduct::FactsOnly
            | nia_body_check::BodyCheckProduct::BodyOnly
            | nia_body_check::BodyCheckProduct::StaticInitOnly,
            _,
        ) => filtered_inputs,
        (
            nia_body_check::BodyCheckProduct::Full | nia_body_check::BodyCheckProduct::Diagnostics,
            nia_body_check::BodyCheckFilter::ReachableItems {
                globals,
                already_checked_functions,
                already_checked_globals,
                ..
            },
        ) => {
            let checked_functions = body_check.checked_functions.clone();
            let stored_filter = nia_body_check::BodyCheckFilter::ReachableItems {
                functions: &checked_functions,
                globals,
                already_checked_functions,
                already_checked_globals,
            };
            body_check_resolution_inputs_for_filter(
                db,
                module_id,
                stored_filter,
                BodyCheckResolutionContext {
                    source_version,
                    origins: &origins,
                    active_item_tree: active_item_tree.clone(),
                    defs: &defs,
                    type_resolution: &type_resolution,
                    lowered: &lowered,
                },
            )?
        }
        (
            nia_body_check::BodyCheckProduct::Full | nia_body_check::BodyCheckProduct::Diagnostics,
            nia_body_check::BodyCheckFilter::ReachableFunctions(_)
            | nia_body_check::BodyCheckFilter::All
            | nia_body_check::BodyCheckFilter::ConstDeclarations
            | nia_body_check::BodyCheckFilter::ModuleValueTypes,
        ) => filtered_inputs,
    };
    let output = BodyCheckWithResolutionInputs {
        body_check,
        inputs: stored_inputs,
        const_module: filtered_const_inputs
            .as_ref()
            .map(|inputs| Arc::clone(&inputs.module.module)),
        const_eval: filtered_const_inputs.map(BodyCheckConstInputs::into_check),
    };
    match query_failure
        .into_inner()
        .or_else(|| member_graph.take_failure())
    {
        Some(error) => Err(error),
        None => Ok(output),
    }
}

pub(super) fn executable_layouts_for_reachable_items(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    reachable_functions: &HashSet<GlobalDefId>,
    reachable_globals: &HashSet<GlobalDefId>,
    caches: ExecutableLayoutCaches<'_>,
    non_function_signatures_override: Option<&ProgramExecutableNonFunctionSignatures>,
    reachable_body_modules_override: Option<ReachableBodyModules<'_>>,
) -> QueryResult<ModuleLayouts> {
    time_module_provider(db, "executable_layouts", module_id, || {
        let query_failure = RefCell::new(None);
        let (active_item_tree, type_lowering, item_signatures) = time_provider(
            db.context().timings(),
            "executable_layouts.inputs",
            || -> QueryResult<_> {
                Ok((
                    db.get(FullActiveModuleItemTreeQuery(module_id))?,
                    type_lowering_semantic(db, module_id)?,
                    item_signatures_semantic(db, module_id)?,
                ))
            },
        )?;
        let definitions = full_module_defs_semantic(db, module_id)?;
        let program_struct = |def_id: GlobalDefId| {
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
        let program_union = |def_id: GlobalDefId| {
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
        let program_enum = |def_id: GlobalDefId| {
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
        let program_type_alias = |def_id: GlobalDefId| {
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
        let roots = time_module_provider(db, "executable_layouts.roots", module_id, || {
            executable_layout_roots(
                ExecutableLayoutModule {
                    module_id,
                    signatures: &item_signatures,
                    program_struct: &program_struct,
                    program_union: &program_union,
                },
                &db.context().type_store,
                type_lowering
                    .versioned_type_uses_for_reachable_function_bodies(
                        &active_item_tree,
                        &definitions,
                        reachable_functions,
                    )
                    .into_iter()
                    .map(|(_, ty)| ty),
                reachable_functions,
                reachable_globals,
            )
        })?;
        if let Some(error) = query_failure.borrow_mut().take() {
            return Err(error);
        }
        let has_reachable_body_items = time_provider(
            db.context().timings(),
            "executable_layouts.local_array_lengths.reachability",
            || {
                reachable_body_modules_override
                    .map(|modules| modules.contains(module_id))
                    .map(Ok)
                    .unwrap_or_else(|| {
                        has_reachable_executable_body_items(
                            db,
                            module_id,
                            reachable_functions,
                            reachable_globals,
                        )
                    })
            },
        )?;
        let array_lengths_cache_key = ExecutableArrayLengthCacheKey {
            module_id,
            uses_body_facts: has_reachable_body_items,
        };
        let load_filtered_array_lengths = |target_module_id, has_reachable_body_items| {
            if has_reachable_body_items {
                time_provider(
                    db.context().timings(),
                    "executable_layouts.local_array_lengths.body_input",
                    || {
                        with_const_input_and_program_facts(
                            db,
                            target_module_id,
                            non_function_signatures_override,
                            |module_id| {
                                reachable_body_modules_override
                                    .map(|modules| !modules.contains(module_id))
                                    .unwrap_or_else(|| {
                                        capture_query_failure(
                                            &query_failure,
                                            has_reachable_executable_body_items(
                                                db,
                                                module_id,
                                                reachable_functions,
                                                reachable_globals,
                                            ),
                                        )
                                        .is_some_and(|has_reachable_items| !has_reachable_items)
                                    })
                            },
                            |input, module| {
                                let mut array_lengths =
                                    nia_const_check::compute_module_const_array_lengths(input)?;
                                array_lengths.diagnostics.append_from(&module.diagnostics);
                                Ok(array_lengths)
                            },
                        )
                    },
                )
            } else {
                time_provider(
                    db.context().timings(),
                    "executable_layouts.local_array_lengths.signature_input",
                    || {
                        with_type_signature_const_input(
                            db,
                            target_module_id,
                            non_function_signatures_override,
                            |input, module| {
                                let mut array_lengths =
                                    nia_const_check::compute_module_const_array_lengths(input)?;
                                array_lengths.diagnostics.append_from(&module.diagnostics);
                                Ok(array_lengths)
                            },
                        )
                    },
                )
            }
        };
        let local_array_lengths = time_provider(
            db.context().timings(),
            "executable_layouts.local_array_lengths",
            || -> QueryResult<_> {
                if let Some(array_length_cache) = caches.array_lengths {
                    let cached = time_provider(
                        db.context().timings(),
                        "executable_layouts.local_array_lengths.lookup",
                        || {
                            array_length_cache
                                .lock()
                                .get(&array_lengths_cache_key)
                                .cloned()
                        },
                    );
                    if let Some(array_lengths) = cached {
                        return Ok(array_lengths);
                    }
                    let array_lengths = time_provider(
                        db.context().timings(),
                        "executable_layouts.local_array_lengths.compute",
                        || load_filtered_array_lengths(module_id, has_reachable_body_items),
                    )?;
                    array_length_cache
                        .lock()
                        .insert(array_lengths_cache_key, array_lengths.clone());
                    Ok(array_lengths)
                } else {
                    time_provider(
                        db.context().timings(),
                        "executable_layouts.local_array_lengths.compute",
                        || load_filtered_array_lengths(module_id, has_reachable_body_items),
                    )
                }
            },
        )?;
        let layout_inputs = ExecutableFactLayoutInputs::new(&roots, &local_array_lengths);
        if let Some(cache) = caches.fact_layouts {
            let cached = cache
                .lock()
                .get(&module_id)
                .filter(|entry| entry.inputs == layout_inputs)
                .map(|entry| entry.layouts.clone());
            if let Some(layouts) = cached {
                if db.context().timings().enabled() {
                    nia_timing::emit_counter("compiler.executable_fact_layout_cache_hits", 1);
                }
                return Ok(layouts);
            }
            if db.context().timings().enabled() {
                nia_timing::emit_counter("compiler.executable_fact_layout_cache_misses", 1);
            }
        }
        let signature_array_lengths = RefCell::new(HashMap::new());
        let type_normalization = db
            .get(LayoutTypeNormalizationQuery(module_id))?
            .resolve_array_lengths(module_id, &db.context().type_store, &roots.types, &|id| {
                local_array_lengths
                    .symbolic
                    .get(id)
                    .map(|arg| arg.value.clone())
            })?;
        let target = time_provider(db.context().timings(), "executable_layouts.target", || {
            compiler_target_data_layout(db)
        })?;
        // Another module's const tables, from its type signatures: an
        // executable never checks a module in full to lay out its types.
        let signature_tables = |other: ModuleId| {
            if !signature_array_lengths.borrow().contains_key(&other)
                && let Some(array_lengths) = capture_query_failure(
                    &query_failure,
                    time_provider(
                        db.context().timings(),
                        "executable_layouts.signature_array_lengths",
                        || {
                            with_type_signature_const_input(
                                db,
                                other,
                                non_function_signatures_override,
                                |input, module| {
                                    let mut array_lengths =
                                        nia_const_check::compute_module_const_array_lengths(input)?;
                                    array_lengths.diagnostics.append_from(&module.diagnostics);
                                    Ok(array_lengths)
                                },
                            )
                        },
                    ),
                )
            {
                signature_array_lengths
                    .borrow_mut()
                    .insert(other, Arc::new(array_lengths));
            }
            signature_array_lengths.borrow().get(&other).cloned()
        };
        let const_tables = |other: ModuleId| {
            if other == module_id {
                Some(Arc::new(local_array_lengths.clone()))
            } else {
                signature_tables(other)
            }
        };
        let executable_array_lengths = |id: nia_ids::GlobalConstExprId| {
            if id.module_id == module_id {
                return local_array_lengths.length(&id);
            }
            signature_tables(id.module_id).and_then(|array_lengths| array_lengths.length(&id))
        };
        let layouts = time_module_provider(db, "executable_layouts.compute", module_id, || {
            let symbols = db.context().symbols();
            nia_layout::compute_layouts_for_roots_with_program_context(
                nia_layout::LayoutComputationInput {
                    type_store: &db.context().type_store,
                    defs: &definitions,
                    signatures: &item_signatures,
                    root_types: &[],
                    normalized: &type_normalization.normalized,
                    array_lengths: &executable_array_lengths,
                    target,
                    program: nia_layout::ProgramLayoutContext {
                        const_argument: Some(&|arg| {
                            const_eval::evaluate_const_argument_capturing_failure(
                                db,
                                &query_failure,
                                arg,
                            )
                        }),
                        symbols: Some(&symbols),
                        array_lengths: Some(&executable_array_lengths),
                        struct_: Some(&program_struct),
                        union: Some(&program_union),
                        enum_: Some(&program_enum),
                        type_alias: Some(&program_type_alias),
                        resolve_const_sites: Some(&|ty| {
                            const_eval::resolve_declaration_const_sites(
                                db,
                                &query_failure,
                                module_id,
                                ty,
                                &const_tables,
                            )
                        }),
                        ..Default::default()
                    },
                },
                nia_layout::LayoutRoots {
                    types: &roots.types,
                    structs: &roots.structs,
                    unions: &roots.unions,
                },
            )
        })?;
        if let Some(error) = query_failure.into_inner() {
            return Err(error);
        }
        let layouts = store_module_layouts(db.context(), layouts)?;
        if let Some(cache) = caches.fact_layouts {
            cache.lock().insert(
                module_id,
                ExecutableFactLayoutCacheEntry {
                    inputs: layout_inputs,
                    layouts: layouts.clone(),
                },
            );
        }
        Ok(layouts)
    })
}

pub(super) fn executable_program_layouts<'a>(
    db: &'a QueryDb<CompilerContext>,
    cache_and_failure: ExecutableProgramLayoutCache<'a>,
    reachable_functions: &'a HashSet<GlobalDefId>,
    reachable_globals: &'a HashSet<GlobalDefId>,
    array_length_cache: Option<
        &'a Mutex<HashMap<ExecutableArrayLengthCacheKey, nia_const_check::ConstArrayLengths>>,
    >,
    non_function_signatures_override: Option<&'a ProgramExecutableNonFunctionSignatures>,
    reachable_body_modules_override: Option<ReachableBodyModules<'a>>,
) -> impl Fn(ModuleId) -> Option<Arc<nia_layout::Layouts>> + 'a {
    let (cache, failure) = cache_and_failure;
    move |module_id| {
        if let Some(layouts) = cache.borrow().get(&module_id).cloned() {
            return Some(layouts.semantic);
        }
        let has_reachable_body_items = reachable_body_modules_override
            .map(|modules| modules.contains(module_id))
            .unwrap_or_else(|| {
                capture_query_failure(
                    failure,
                    has_reachable_executable_body_items(
                        db,
                        module_id,
                        reachable_functions,
                        reachable_globals,
                    ),
                )
                .unwrap_or(false)
            });
        let layouts = if has_reachable_body_items {
            capture_query_failure(
                failure,
                executable_layouts_for_reachable_items(
                    db,
                    module_id,
                    reachable_functions,
                    reachable_globals,
                    ExecutableLayoutCaches {
                        array_lengths: array_length_cache,
                        fact_layouts: None,
                    },
                    non_function_signatures_override,
                    reachable_body_modules_override,
                ),
            )?
        } else {
            let layouts = capture_query_failure(
                failure,
                signature_layouts_for_types(db, module_id, non_function_signatures_override),
            )?;
            capture_query_failure(failure, store_module_layouts(db.context(), layouts))?
        };
        cache.borrow_mut().insert(module_id, layouts.clone());
        Some(layouts.semantic)
    }
}

pub(super) fn provide_checked_module(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<CheckedModule> {
    time_module_provider(db, "checked_module", module_id, || {
        checked_module_with_body_and_flow_check(
            db,
            module_id,
            db.get(BodyCheckQuery(module_id))?,
            db.get(FlowCheckQuery(module_id))?,
            None,
        )
    })
}

fn checked_module_with_body_and_flow_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    body_check: Arc<ModuleBodyCheck>,
    flow_check: Arc<ModuleFlowCheck>,
    layouts: Option<Arc<nia_layout::Layouts>>,
) -> QueryResult<CheckedModule> {
    let path = db.get(ModulePathQuery(module_id))?.as_ref().clone();
    let type_resolution = db.get(TypeResolutionQuery(module_id))?;
    let type_lowering = db.get(TypeLoweringQuery(module_id))?;
    let value_resolution = db.get(ValueResolutionQuery(module_id))?;
    let local_resolution = db.get(LocalResolutionQuery(module_id))?;
    let item_signatures = db.get(ItemSignaturesQuery(module_id))?;
    let type_normalization = db.get(TypeNormalizationQuery(module_id))?;
    let query_layouts = layouts
        .is_none()
        .then(|| db.get(LayoutsQuery(module_id)))
        .transpose()?;
    let const_eval = db.get(ConstQuery(module_id))?;
    let normalized_types = checked_type_normalization(
        db,
        module_id,
        &type_lowering.semantic,
        &type_normalization.semantic,
        &const_eval.semantic.symbolic_const_exprs,
    )?;
    let static_check = db.get(StaticCheckQuery(module_id))?;
    let abi_check = db.get(AbiCheckQuery(module_id))?;
    let definitions = db.get(FullModuleDefsQuery(module_id))?;
    let provider_demands = merge_provider_demands(
        &body_check.semantic.provider_demands,
        &const_eval.semantic.provider_demands,
    );
    Ok(CheckedModule {
        id: module_id,
        path,
        defs: Arc::clone(&definitions.semantic),
        definition_diagnostics: definitions.diagnostics.clone(),
        type_resolution: Arc::clone(&type_resolution.semantic),
        type_lowering: Arc::clone(&type_lowering.semantic),
        value_resolution: Arc::clone(&value_resolution.semantic),
        local_resolution: Arc::clone(&local_resolution.semantic),
        type_normalization: normalized_types,
        const_eval: Arc::clone(&const_eval.semantic),
        static_check: Arc::clone(&static_check.semantic),
        layouts: match layouts {
            Some(layouts) => layouts,
            None => Arc::clone(
                &query_layouts
                    .as_ref()
                    .ok_or_else(|| QueryError::internal("layouts query did not run"))?
                    .semantic,
            ),
        },
        abi_check: Arc::clone(&abi_check.semantic),
        flow_check: Arc::clone(&flow_check.semantic),
        body_ir: Arc::clone(&body_check.semantic.ir),
        semantic_uses: db.get(SemanticUseTableQuery(module_id))?,
        semantic_facts: Arc::clone(&body_check.semantic.facts),
        checked_functions: Arc::new(body_check.semantic.checked_functions.clone()),
        global_type_issues: Arc::new(body_check.semantic.global_type_issues.clone()),
        body_check_rejections: Arc::new(body_check.semantic.body_check_rejections.clone()),
        provider_demands,
        executable_reachable_globals: None,
        executable_reachable_structs: None,
        executable_reachable_unions: None,
        executable_type_only: false,
        body_diagnostics: body_check.diagnostics.clone(),
        frontend_diagnostics: vec![
            type_resolution.diagnostics.clone(),
            type_normalization.diagnostics.clone(),
            type_lowering.diagnostics.clone(),
        ],
        resolution_diagnostics: vec![
            value_resolution.diagnostics.clone(),
            local_resolution.diagnostics.clone(),
            (*db.get(ConstructorCheckQuery(module_id))?).clone(),
        ],
        item_diagnostics: item_signatures.diagnostics.clone(),
        const_diagnostics: reported_const_diagnostics(
            db,
            module_id,
            &const_eval.diagnostics,
            &const_eval.with_declaration_rejections(&body_check.semantic.body_check_rejections),
        )?,
        static_diagnostics: static_check.diagnostics.clone(),
        layout_diagnostics: query_layouts
            .as_ref()
            .map(|layouts| layouts.diagnostics.clone())
            .map_or_else(|| db.context().diagnostic_store.bundle(Vec::new()), Ok)?,
        abi_diagnostics: abi_check.diagnostics.clone(),
        flow_diagnostics: flow_check.diagnostics.clone(),
    })
}

pub(super) fn executable_checked_module_with_body_and_flow_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    body_check: BodyCheckWithResolutionInputs,
    mut flow_check: nia_flow_check::FlowCheck,
    layouts: ModuleLayouts,
) -> QueryResult<CheckedModule> {
    let BodyCheckWithResolutionInputs {
        body_check,
        inputs: body_inputs,
        const_eval,
        ..
    } = body_check;
    let type_resolution = db.get(TypeResolutionQuery(module_id))?;
    let type_lowering = db.get(TypeLoweringQuery(module_id))?;
    let item_signatures = db.get(ItemSignaturesQuery(module_id))?;
    let type_normalization = db.get(TypeNormalizationQuery(module_id))?;
    let definitions = db.get(FullModuleDefsQuery(module_id))?;
    // C ABI rules belong to declarations, not to executable reachability: an
    // extern signature is rejected even when no reachable body calls it.
    let abi_check = db.get(AbiCheckQuery(module_id))?;
    let flow_diagnostics = db
        .context()
        .diagnostic_store
        .bundle(std::mem::take(&mut flow_check.diagnostics))?;
    let (const_eval, const_diagnostics) = match const_eval {
        Some(mut const_eval) => {
            // Executable checking evaluates only reachable const inputs, but a
            // `const fn` annotation is a declaration-wide promise. Preserve
            // that distinction: validate every declaration without adding it
            // to executable reachability or materializing its Body IR.
            let const_diagnostics = std::mem::take(&mut const_eval.diagnostics);
            let declaration_check = module_has_const_declarations(db, module_id)?
                .then(|| db.get(ConstDeclarationCheckQuery(module_id)))
                .transpose()?;
            // Bodies the declaration-wide check rejected are rejected too.
            let mut rejections = body_check.body_check_rejections.clone();
            if let Some(declaration_check) = &declaration_check {
                rejections.extend(&declaration_check.body_check_rejections);
            }
            let mut diagnostics =
                const_diagnostics_to_report(db, module_id, &const_diagnostics, &rejections)?;
            if let Some(declaration_check) = declaration_check {
                for diagnostic in declaration_check.diagnostics.iter() {
                    if !diagnostics.contains(diagnostic)
                        && !body_check.diagnostics.contains(diagnostic)
                    {
                        diagnostics.push(diagnostic.clone());
                    }
                }
                // Its trait proofs need implementations like any other check.
                if !declaration_check.provider_demands.is_empty() {
                    Arc::make_mut(&mut const_eval.provider_demands)
                        .extend(declaration_check.provider_demands.iter().cloned());
                }
            }
            let diagnostics = db.context().diagnostic_store.bundle(diagnostics)?;
            (Arc::new(const_eval), diagnostics)
        }
        None => {
            let const_eval = db.get(ConstQuery(module_id))?;
            let diagnostics = reported_const_diagnostics(
                db,
                module_id,
                &const_eval.diagnostics,
                &const_eval.with_declaration_rejections(&body_check.body_check_rejections),
            )?;
            (Arc::clone(&const_eval.semantic), diagnostics)
        }
    };
    let provider_demands =
        merge_provider_demands(&body_check.provider_demands, &const_eval.provider_demands);
    let normalized_types = checked_type_normalization(
        db,
        module_id,
        &type_lowering.semantic,
        &type_normalization.semantic,
        &const_eval.symbolic_const_exprs,
    )?;
    Ok(CheckedModule {
        id: module_id,
        path: db.get(ModulePathQuery(module_id))?.as_ref().clone(),
        defs: Arc::clone(&definitions.semantic),
        definition_diagnostics: definitions.diagnostics.clone(),
        type_resolution: Arc::clone(&type_resolution.semantic),
        type_lowering: Arc::clone(&type_lowering.semantic),
        value_resolution: body_inputs.values,
        local_resolution: body_inputs.locals,
        type_normalization: normalized_types,
        const_eval,
        static_check: Arc::new(nia_static_check::StaticCheck {
            diagnostics: Vec::new(),
        }),
        layouts: layouts.semantic,
        abi_check: Arc::clone(&abi_check.semantic),
        flow_check: Arc::new(flow_check),
        body_ir: body_check.ir,
        semantic_uses: body_inputs.semantic_uses,
        semantic_facts: body_check.facts,
        checked_functions: Arc::new(body_check.checked_functions),
        global_type_issues: Arc::new(body_check.global_type_issues.clone()),
        body_check_rejections: Arc::new(body_check.body_check_rejections.clone()),
        provider_demands,
        executable_reachable_globals: None,
        executable_reachable_structs: None,
        executable_reachable_unions: None,
        executable_type_only: false,
        body_diagnostics: db
            .context()
            .diagnostic_store
            .bundle_shared(body_check.diagnostics)?,
        frontend_diagnostics: vec![
            type_resolution.diagnostics.clone(),
            type_normalization.diagnostics.clone(),
            type_lowering.diagnostics.clone(),
        ],
        resolution_diagnostics: body_inputs.resolution_diagnostics,
        item_diagnostics: item_signatures.diagnostics.clone(),
        const_diagnostics,
        static_diagnostics: db.context().diagnostic_store.bundle(Vec::new())?,
        layout_diagnostics: layouts.diagnostics,
        abi_diagnostics: abi_check.diagnostics.clone(),
        flow_diagnostics,
    })
}

pub(super) fn executable_signature_checked_module(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    layouts: ModuleLayouts,
    program_signatures: &ProgramExecutableNonFunctionSignatures,
) -> QueryResult<CheckedModule> {
    let signature_type_resolution = db.get(SignatureTypeResolutionQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Types,
    ))?;
    let type_lowering = db.get(SignatureTypeLoweringQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Types,
    ))?;
    let item_signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Types,
    ))?;
    let type_normalization = db.get(SignatureTypeNormalizationQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Types,
    ))?;
    let definitions = db.get(ModuleDefsQuery(module_id))?;
    let abi_check = db.get(AbiCheckQuery(module_id))?;
    let (array_lengths, enum_values) = with_type_signature_const_input(
        db,
        module_id,
        Some(program_signatures),
        |input, module| {
            let mut array_lengths = nia_const_check::compute_module_const_array_lengths(input)?;
            array_lengths.diagnostics.append_from(&module.diagnostics);
            let mut enum_values =
                nia_const_check::compute_module_const_enum_values(input, array_lengths.clone())?;
            enum_values.diagnostics.append_from(&module.diagnostics);
            Ok((array_lengths, enum_values))
        },
    )?;
    let mut const_eval = ConstCheck {
        values: Arc::new(HashMap::new()),
        symbolic_locals: Arc::new(HashMap::new()),
        failed: Arc::new(HashSet::new()),
        typed_values: Arc::new(HashMap::new()),
        enum_values: enum_values.values,
        typed_enum_values: enum_values.typed_values,
        array_lengths: array_lengths.values,
        failed_const_exprs: array_lengths.failed,
        symbolic_const_exprs: array_lengths.symbolic,
        embedded_resources: enum_values.embedded_resources,
        provider_demands: enum_values.provider_demands,
        // The enum phase continues from the array-length phase's diagnostics.
        diagnostics: enum_values.diagnostics,
    };
    // No initializer of a type-only module is body checked, so none is
    // rejected.
    let const_diagnostics = reported_const_diagnostics(
        db,
        module_id,
        &std::mem::take(&mut const_eval.diagnostics),
        &nia_const_check::BodyCheckRejections::default(),
    )?;
    let provider_demands = Arc::clone(&const_eval.provider_demands);
    Ok(CheckedModule {
        id: module_id,
        path: db.get(ModulePathQuery(module_id))?.as_ref().clone(),
        defs: Arc::clone(&definitions.semantic),
        definition_diagnostics: definitions.diagnostics.clone(),
        type_resolution: Arc::clone(&signature_type_resolution.semantic),
        type_lowering: Arc::clone(&type_lowering.semantic),
        value_resolution: Arc::new(ValueResolution::with_store(db.context().node_store())),
        local_resolution: Arc::new(nia_local_resolve::LocalResolution::with_store(
            db.context().node_store(),
        )),
        type_normalization: Arc::clone(&type_normalization.semantic),
        const_eval: Arc::new(const_eval),
        static_check: Arc::new(nia_static_check::StaticCheck {
            diagnostics: Vec::new(),
        }),
        layouts: layouts.semantic,
        abi_check: Arc::clone(&abi_check.semantic),
        flow_check: Arc::new(nia_flow_check::FlowCheck {
            diagnostics: Vec::new(),
        }),
        body_ir: Arc::new(nia_body_ir::BodyIr {
            function_bodies: HashMap::new(),
            global_inits: HashMap::new(),
        }),
        semantic_uses: Arc::new(nia_sema_ir::SemanticUseTable::default()),
        semantic_facts: Arc::new(nia_sema_ir::SemanticFacts::default()),
        checked_functions: Arc::default(),
        global_type_issues: Arc::new(HashMap::new()),
        body_check_rejections: Arc::default(),
        provider_demands,
        executable_reachable_globals: Some(HashSet::new()),
        executable_reachable_structs: None,
        executable_reachable_unions: None,
        executable_type_only: true,
        body_diagnostics: db.context().diagnostic_store.bundle(Vec::new())?,
        frontend_diagnostics: vec![
            signature_type_resolution.diagnostics.clone(),
            type_lowering.diagnostics.clone(),
            item_signatures.diagnostics.clone(),
            type_normalization.diagnostics.clone(),
        ],
        resolution_diagnostics: Vec::new(),
        item_diagnostics: db.context().diagnostic_store.bundle(Vec::new())?,
        const_diagnostics,
        static_diagnostics: db.context().diagnostic_store.bundle(Vec::new())?,
        layout_diagnostics: layouts.diagnostics,
        abi_diagnostics: abi_check.diagnostics.clone(),
        flow_diagnostics: db.context().diagnostic_store.bundle(Vec::new())?,
    })
}

pub(super) fn extend_module_functions_from_filtered_value_refs(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    mut module_functions: HashSet<GlobalDefId>,
    module_globals: &HashSet<GlobalDefId>,
    checked_functions: Option<&HashSet<GlobalDefId>>,
) -> QueryResult<HashSet<GlobalDefId>> {
    time_module_provider(db, "extend_value_refs.scan_refs", module_id, || {
        walk_executable_value_ref_closure(
            db,
            module_id,
            &mut module_functions,
            module_globals,
            checked_functions,
            |_| false,
            |_| false,
        )
    })?;
    Ok(module_functions)
}

pub(super) fn executable_value_ref_edges_from_reachable_items(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    module_functions: &HashSet<GlobalDefId>,
    module_globals: &HashSet<GlobalDefId>,
    already_checked: Option<&HashSet<GlobalDefId>>,
) -> QueryResult<(ExecutableValueRefEdges, HashSet<GlobalDefId>)> {
    let mut scan_functions = module_functions.clone();
    let mut all_edges = ExecutableValueRefEdges::default();
    time_module_provider(db, "executable_value_refs.scan_refs", module_id, || {
        walk_executable_value_ref_closure(
            db,
            module_id,
            &mut scan_functions,
            module_globals,
            already_checked,
            |def_id| all_edges.functions.insert(def_id),
            |def_id| all_edges.globals.insert(def_id),
        )
    })?;
    Ok((all_edges, scan_functions))
}

pub(super) fn provide_checked_module_ids(
    db: &QueryDb<CompilerContext>,
) -> QueryResult<Vec<ModuleId>> {
    time_provider(db.context().timings(), "checked_module_ids", || {
        let module_ids = db.get(SemanticModuleIdsQuery)?;
        let _graph = db.get(ModuleGraphQuery)?;
        resolve_stable_module_sequence_from_current_inputs(db, &module_ids)
    })
}

pub(super) fn extend_module_functions_from_local_static_globals(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    mut module_functions: HashSet<GlobalDefId>,
    module_globals: &HashSet<GlobalDefId>,
    checked_functions: Option<&HashSet<GlobalDefId>>,
) -> QueryResult<(HashSet<GlobalDefId>, bool)> {
    let defs = full_module_defs_semantic(db, module_id)?;
    let mut owner_added = false;
    for global in module_globals {
        let Some(def) = defs.defs.get(global.def_id) else {
            continue;
        };
        if def.kind != DefKind::Global {
            continue;
        }
        let Some(owner) = def.parent else {
            continue;
        };
        let owner = GlobalDefId {
            module_id,
            def_id: owner,
        };
        if checked_functions.is_some_and(|checked| checked.contains(&owner)) {
            continue;
        }
        owner_added |= module_functions.insert(owner);
    }
    Ok((module_functions, owner_added))
}

pub(super) fn filter_checked_module_for_codegen(
    mut module: CheckedModule,
    db: &QueryDb<CompilerContext>,
    reachable_functions: &HashSet<GlobalDefId>,
    reachable_globals: &HashSet<GlobalDefId>,
    program_layouts_override: Option<&dyn Fn(ModuleId) -> Option<Arc<nia_layout::Layouts>>>,
    program_array_lengths_override: Option<
        &dyn Fn(nia_ids::GlobalConstExprId) -> Option<nia_layout::ArrayLengthValue>,
    >,
) -> QueryResult<CheckedModule> {
    Arc::make_mut(&mut module.body_ir)
        .function_bodies
        .retain(|def_id, _| reachable_functions.contains(def_id));
    Arc::make_mut(&mut module.body_ir)
        .global_inits
        .retain(|def_id, _| reachable_globals.contains(def_id));
    filter_semantic_facts_for_reachable_items(
        &mut module.semantic_facts,
        reachable_functions,
        reachable_globals,
    );
    let layouts = rooted_layouts_for_checked_module(
        db,
        &module,
        program_layouts_override,
        program_array_lengths_override,
    )?;
    module.layouts = layouts.semantic;
    module.layout_diagnostics = layouts.diagnostics;
    module.executable_reachable_globals = Some(reachable_globals.clone());
    Ok(module)
}

pub(super) fn executable_reachable_aggregate_roots(
    type_store: &nia_ty::TypeStore,
    function_signature: &dyn Fn(GlobalDefId) -> Option<Arc<ProgramFunctionSignature>>,
    struct_signature: &dyn Fn(GlobalDefId) -> Option<ProgramStructSignature>,
    union_signature: &dyn Fn(GlobalDefId) -> Option<ProgramUnionSignature>,
    modules: &[CheckedModule],
) -> nia_ice::IceResult<ExecutableReachableAggregateRoots> {
    let mut structs = HashSet::new();
    let mut unions = HashSet::new();
    for module in modules {
        let mut roots = LayoutRootCollector::with_program_including_local_aggregates(
            type_store,
            module.id,
            struct_signature,
            union_signature,
        );
        collect_semantic_layout_roots(&module.semantic_facts, &mut roots);
        for (def_id, def) in module.defs.defs.iter() {
            if !matches!(def.kind, DefKind::Function | DefKind::Method) {
                continue;
            }
            let def_id = GlobalDefId {
                module_id: module.id,
                def_id,
            };
            let Some(signature) = function_signature(def_id) else {
                continue;
            };
            if !signature.signature.is_extern {
                continue;
            }
            for param in &signature.signature.params {
                roots.add(param.ty);
            }
            roots.add(signature.signature.return_type);
        }
        let roots = roots.finish_global()?;
        structs.extend(roots.structs);
        unions.extend(roots.unions);
    }
    Ok(ExecutableReachableAggregateRoots { structs, unions })
}

pub(super) struct ExecutableReachableAggregateRoots {
    pub(super) structs: HashSet<GlobalDefId>,
    pub(super) unions: HashSet<GlobalDefId>,
}

pub(super) fn executable_flow_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    reachable_functions: &HashSet<GlobalDefId>,
) -> QueryResult<nia_flow_check::FlowCheck> {
    time_module_provider(db, "executable_flow_check", module_id, || {
        let active_item_tree = db.get(FullActiveModuleItemTreeQuery(module_id))?;
        let signatures = db.get(SignatureItemSignaturesQuery(
            module_id,
            nia_item_tree::SignatureItemSet::Functions,
        ))?;
        Ok(
            nia_flow_check::check_active_module_flow_with_signatures_and_filter(
                &active_item_tree,
                db.context().type_store(),
                nia_flow_check::FlowCheckSignatures {
                    functions: &signatures.semantic.functions,
                },
                nia_flow_check::FlowCheckFilter::ReachableFunctions {
                    module_id,
                    functions: reachable_functions,
                },
            ),
        )
    })
}

#[cfg(test)]
mod fact_layout_cache_tests {
    use super::*;

    #[test]
    fn layout_input_identity_tracks_roots_owners_and_array_lengths() {
        let modules = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = modules.allocate().expect("allocate module ID");
        let store = nia_ty::TypeStore::new().expect("create type store");
        let append = store.append_for_module(module_id);
        let int = append
            .intern(TyKind::Primitive(nia_ty::PrimitiveTy::I32))
            .expect("intern int type");
        let boolean = append
            .intern(TyKind::Primitive(nia_ty::PrimitiveTy::Bool))
            .expect("intern bool type");
        let collected = CollectedLayoutRoots {
            types: vec![int, boolean],
            structs: vec![DefId(1), DefId(2)],
            unions: vec![DefId(3)],
        };
        let array_lengths = nia_const_check::ConstArrayLengths::default();
        let inputs = ExecutableFactLayoutInputs::new(&collected, &array_lengths);

        assert_eq!(
            inputs,
            ExecutableFactLayoutInputs::new(
                &CollectedLayoutRoots {
                    types: vec![boolean, int],
                    structs: vec![DefId(2), DefId(1)],
                    unions: vec![DefId(3)],
                },
                &array_lengths,
            )
        );

        let different_array_lengths = nia_const_check::ConstArrayLengths {
            values: Arc::new(HashMap::from([(
                nia_ids::GlobalConstExprId {
                    module_id,
                    const_expr_id: nia_ids::ConstExprId::synthetic(0),
                },
                4,
            )])),
            ..Default::default()
        };
        assert_ne!(
            inputs,
            ExecutableFactLayoutInputs::new(&collected, &different_array_lengths)
        );

        let foreign_store = nia_ty::TypeStore::new().expect("create foreign type store");
        let foreign_int = foreign_store
            .append_for_module(module_id)
            .intern(TyKind::Primitive(nia_ty::PrimitiveTy::I32))
            .expect("intern foreign int type");
        assert_ne!(
            inputs,
            ExecutableFactLayoutInputs::new(
                &CollectedLayoutRoots {
                    types: vec![foreign_int, boolean],
                    structs: vec![DefId(1), DefId(2)],
                    unions: vec![DefId(3)],
                },
                &array_lengths,
            )
        );
    }
}
