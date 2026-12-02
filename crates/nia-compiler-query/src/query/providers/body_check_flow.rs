// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub(super) fn active_item_tree_for_body_check_filter(
    module_id: ModuleId,
    defs: &DefCollection,
    active_item_tree: &Arc<ActiveModuleItemTree>,
    filter: nia_body_check::BodyCheckFilter<'_>,
) -> Arc<ActiveModuleItemTree> {
    let Some(first_trimmed) = active_item_tree
        .items
        .iter()
        .position(|item| body_check_filter_trims_item(module_id, defs, item, filter))
    else {
        return Arc::clone(active_item_tree);
    };
    let items = active_item_tree
        .items
        .shared_items()
        .enumerate()
        .map(|(index, mut item)| {
            if index >= first_trimmed
                && body_check_filter_trims_item(module_id, defs, &item, filter)
            {
                trim_item_tree_node_for_body_check(module_id, defs, &mut item, filter);
            }
            item
        })
        .collect();
    Arc::new(ActiveModuleItemTree::from_shared_parts(
        nia_item_tree::ItemTreeItems::from_shared_items(items),
        Arc::clone(&active_item_tree.inactive_spans),
    ))
}

fn body_check_filter_trims_item(
    module_id: ModuleId,
    defs: &DefCollection,
    item: &nia_item_tree::ItemTreeNode,
    filter: nia_body_check::BodyCheckFilter<'_>,
) -> bool {
    let trim_function = |function: &nia_ast::FunctionItem| {
        function.body.is_some()
            && !body_check_filter_includes_function(module_id, defs, &function.node_key, filter)
    };
    match &item.kind {
        nia_item_tree::ItemTreeNodeKind::Function(function) => trim_function(function),
        nia_item_tree::ItemTreeNodeKind::Binding(binding) => {
            binding.value.is_some()
                && !binding.is_const()
                && !body_check_filter_includes_global(module_id, defs, &binding.node_key, filter)
        }
        nia_item_tree::ItemTreeNodeKind::Trait(item_trait) => item_trait
            .methods
            .iter()
            .any(|method| trim_function(&method.function)),
        nia_item_tree::ItemTreeNodeKind::Extend(extend) => extend
            .methods
            .iter()
            .any(|method| trim_function(&method.function)),
        _ => false,
    }
}

fn trim_item_tree_node_for_body_check(
    module_id: ModuleId,
    defs: &DefCollection,
    item: &mut Arc<nia_item_tree::ItemTreeNode>,
    filter: nia_body_check::BodyCheckFilter<'_>,
) {
    let trim_function = |function: &nia_ast::FunctionItem| {
        function.body.is_some()
            && !body_check_filter_includes_function(module_id, defs, &function.node_key, filter)
    };
    match &mut Arc::make_mut(item).kind {
        nia_item_tree::ItemTreeNodeKind::Function(function) => function.body = None,
        nia_item_tree::ItemTreeNodeKind::Binding(binding) => binding.value = None,
        nia_item_tree::ItemTreeNodeKind::Trait(item_trait) => {
            for method in &mut item_trait.methods {
                if trim_function(&method.function) {
                    method.function.body = None;
                }
            }
        }
        nia_item_tree::ItemTreeNodeKind::Extend(extend) => {
            for method in &mut extend.methods {
                if trim_function(&method.function) {
                    method.function.body = None;
                }
            }
        }
        nia_item_tree::ItemTreeNodeKind::Module(_)
        | nia_item_tree::ItemTreeNodeKind::Using(_)
        | nia_item_tree::ItemTreeNodeKind::Struct(_)
        | nia_item_tree::ItemTreeNodeKind::Union(_)
        | nia_item_tree::ItemTreeNodeKind::Enum(_)
        | nia_item_tree::ItemTreeNodeKind::TypeAlias(_) => {}
    }
}

fn body_check_filter_includes_function(
    module_id: ModuleId,
    defs: &DefCollection,
    node_key: &nia_node_id::VersionedNodeKey,
    filter: nia_body_check::BodyCheckFilter<'_>,
) -> bool {
    body_check_filter_includes_def(module_id, defs, node_key, filter, true)
}

fn body_check_filter_includes_global(
    module_id: ModuleId,
    defs: &DefCollection,
    node_key: &nia_node_id::VersionedNodeKey,
    filter: nia_body_check::BodyCheckFilter<'_>,
) -> bool {
    body_check_filter_includes_def(module_id, defs, node_key, filter, false)
}

fn body_check_filter_includes_def(
    module_id: ModuleId,
    defs: &DefCollection,
    node_key: &nia_node_id::VersionedNodeKey,
    filter: nia_body_check::BodyCheckFilter<'_>,
    is_function: bool,
) -> bool {
    let Some(def_id) = defs.def_nodes.get(node_key) else {
        return true;
    };
    let global_def_id = GlobalDefId { module_id, def_id };
    match filter {
        nia_body_check::BodyCheckFilter::All
        | nia_body_check::BodyCheckFilter::ConstDeclarations => true,
        nia_body_check::BodyCheckFilter::ModuleValueTypes => !is_function,
        nia_body_check::BodyCheckFilter::ReachableFunctions(functions) => {
            !is_function || functions.contains(&global_def_id)
        }
        nia_body_check::BodyCheckFilter::ReachableItems {
            functions,
            globals,
            already_checked_functions,
            already_checked_globals,
        } => {
            if is_function {
                functions.contains(&global_def_id)
                    && already_checked_functions
                        .is_none_or(|checked| !checked.contains(&global_def_id))
            } else {
                globals.contains(&global_def_id)
                    && already_checked_globals
                        .is_none_or(|checked| !checked.contains(&global_def_id))
            }
        }
    }
}

pub(super) fn provide_body_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleBodyCheck> {
    time_module_provider(db, "body_check", module_id, || {
        let inferred = db.get(InferredModuleValueTypesQuery(module_id))?;
        let seed = nia_body_check::BodyCheckSeed {
            global_types: &inferred.global_types,
            const_types: &inferred.const_types,
            global_type_issues: Some(&inferred.global_type_issues),
        };
        let mut body_check = body_check_with_filter(
            db,
            module_id,
            nia_body_check::BodyCheckFilter::All,
            Some(seed),
        )?;
        if let Some(error) = body_check.internal_error.take() {
            return Err(error.into());
        }
        let diagnostics = std::mem::take(&mut body_check.diagnostics);
        Ok(ModuleBodyCheck {
            semantic: Arc::new(body_check),
            diagnostics: db.context().diagnostic_store.bundle_shared(diagnostics)?,
        })
    })
}

fn body_check_with_filter(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    filter: nia_body_check::BodyCheckFilter<'_>,
    seed: Option<nia_body_check::BodyCheckSeed<'_>>,
) -> QueryResult<nia_body_check::BodyCheck> {
    body_check_with_filter_and_layouts(db, module_id, filter, None, None, None, seed)
}

pub(super) fn body_check_resolution_inputs_for_filter(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    filter: nia_body_check::BodyCheckFilter<'_>,
    context: BodyCheckResolutionContext<'_>,
) -> QueryResult<BodyCheckResolutionInputs> {
    match filter {
        nia_body_check::BodyCheckFilter::All
        | nia_body_check::BodyCheckFilter::ConstDeclarations
        | nia_body_check::BodyCheckFilter::ModuleValueTypes => {
            full_body_resolution_inputs(db, module_id, context.active_item_tree)
        }
        _ => {
            let filtered_active_item_tree = time_module_provider(
                db,
                "executable_body_check.filter_item_tree",
                module_id,
                || {
                    active_item_tree_for_body_check_filter(
                        module_id,
                        context.defs,
                        &context.active_item_tree,
                        filter,
                    )
                },
            );
            if Arc::ptr_eq(&filtered_active_item_tree, &context.active_item_tree) {
                return Ok(db
                    .get(FullBodyResolutionInputsQuery(module_id))?
                    .as_ref()
                    .clone());
            }
            let graph = QueryModuleGraphLookup::new(db)?;
            let public_surfaces = QueryPublicSurfaceLookup::new(db);
            let using_scope = time_module_provider(
                db,
                "executable_body_check.module_using_scope",
                module_id,
                || db.get(ModuleLexicalUsingScopesQuery(module_id)),
            )?;
            let query_failure = RefCell::new(None);
            let program_defs = |module_id| {
                capture_query_failure(&query_failure, full_module_defs_semantic(db, module_id))
            };
            let visible_extensions = || {
                time_module_provider(
                    db,
                    "executable_body_check.visible_extensions",
                    module_id,
                    || db.get(VisibleExtensionsQuery(module_id)),
                )
            };
            let associated_values =
                LazyAssociatedValueResolver::new(&db.context().type_store, &visible_extensions);
            let symbols = db.context().symbols();
            let mut filtered_values = time_module_provider(
                db,
                "executable_body_check.value_resolution",
                module_id,
                || {
                    nia_value_resolve::resolve_module_values_from_active_item_tree_with_associated_values_and_symbols_in_store(
                        &filtered_active_item_tree,
                        context.defs,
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
                    )
                },
            );
            let mut filtered_locals = time_module_provider(
                db,
                "executable_body_check.local_resolution",
                module_id,
                || {
                    nia_local_resolve::resolve_module_locals_from_filtered_active_item_tree_with_origins_and_symbols(
                        &filtered_active_item_tree,
                        &context.active_item_tree,
                        context.defs,
                        &filtered_values,
                        Some(context.source_version),
                        context.origins,
                        &symbols,
                    )
                },
            )?;
            let filtered_semantic_uses = time_module_provider(
                db,
                "executable_body_check.semantic_uses",
                module_id,
                || {
                    let needed_const_exprs = needed_const_exprs_for_active_item_tree(
                        &db.context().type_store,
                        &filtered_active_item_tree,
                        context.lowered,
                    );
                    let const_expr_value_resolution = time_module_provider(
                        db,
                        "executable_body_check.const_expr_value_resolution",
                        module_id,
                        || {
                            nia_value_resolve::resolve_module_values_from_exprs_with_associated_values_and_symbols_in_store(
                                context.lowered.const_exprs.iter().filter_map(|(id, expr)| {
                                    needed_const_exprs.contains(id).then_some(expr.clone())
                                }),
                                context.defs,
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
                            )
                        },
                    );
                    semantic_use_table_from_resolution_inputs_with_const_expr_values(
                        SemanticUseInputs {
                            module_id,
                            node_store: db.context().node_store(),
                            type_store: &db.context().type_store,
                            active_item_tree: &filtered_active_item_tree,
                            values: &filtered_values,
                            const_expr_values: Some(&const_expr_value_resolution),
                            const_expr_value_ids: Some(&needed_const_exprs),
                            locals: &filtered_locals,
                            type_resolution: context.type_resolution,
                            type_lowering: context.lowered,
                        },
                    )
                },
            );
            let resolution_diagnostics = vec![
                db.context()
                    .diagnostic_store
                    .bundle(std::mem::take(&mut filtered_values.diagnostics))?,
                db.context()
                    .diagnostic_store
                    .bundle(std::mem::take(&mut filtered_locals.diagnostics))?,
                constructor_check_bundle(
                    db,
                    &filtered_active_item_tree,
                    &filtered_semantic_uses,
                    context.defs,
                    context.lowered,
                )?,
            ];
            let output = BodyCheckResolutionInputs {
                active_item_tree: filtered_active_item_tree,
                values: Arc::new(filtered_values),
                locals: Arc::new(filtered_locals),
                semantic_uses: Arc::new(filtered_semantic_uses),
                resolution_diagnostics,
            };
            match query_failure
                .into_inner()
                .or_else(|| associated_values.take_failure())
                .or_else(|| graph.take_failure())
                .or_else(|| public_surfaces.take_failure())
            {
                Some(error) => Err(error),
                None => Ok(output),
            }
        }
    }
}

pub(in crate::query) fn full_body_check_resolution_inputs(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<BodyCheckResolutionInputs> {
    let active_item_tree = db.get(FullActiveModuleItemTreeQuery(module_id))?;
    // Both sets of facts feed the semantic-use table. For large modules
    // resolve types independently of the value and local binding chain.
    if active_item_tree.items.len() >= 256 && db.session().executor_parallelism() > 1 {
        let resolve: [fn(QueryDb<CompilerContext>, ModuleId) -> _; 2] = [
            |db, id| db.get(TypeLoweringQuery(id)).map(drop),
            |db, id| db.get(LocalResolutionQuery(id)).map(drop),
        ];
        db.map_tasks(resolve.map(|resolve| move |db| resolve(db, module_id)))?;
    }
    full_body_resolution_inputs(db, module_id, active_item_tree)
}

fn full_body_resolution_inputs(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    active_item_tree: Arc<ActiveModuleItemTree>,
) -> QueryResult<BodyCheckResolutionInputs> {
    let values = db.get(ValueResolutionQuery(module_id))?;
    let locals = db.get(LocalResolutionQuery(module_id))?;
    Ok(BodyCheckResolutionInputs {
        active_item_tree,
        values: Arc::clone(&values.semantic),
        locals: Arc::clone(&locals.semantic),
        semantic_uses: db.get(SemanticUseTableQuery(module_id))?,
        resolution_diagnostics: vec![
            values.diagnostics.clone(),
            locals.diagnostics.clone(),
            (*db.get(ConstructorCheckQuery(module_id))?).clone(),
        ],
    })
}

#[derive(Clone, PartialEq)]
pub(in crate::query) struct BodyCheckResolutionInputs {
    pub(super) active_item_tree: Arc<ActiveModuleItemTree>,
    pub(super) values: Arc<ValueResolution>,
    pub(in crate::query) locals: Arc<LocalResolution>,
    pub(in crate::query) semantic_uses: Arc<nia_sema_ir::SemanticUseTable>,
    pub(super) resolution_diagnostics: Vec<nia_diagnostic::DiagnosticBundle>,
}

pub(in crate::query) struct BodyCheckWithResolutionInputs {
    pub(in crate::query) body_check: nia_body_check::BodyCheck,
    pub(in crate::query) inputs: BodyCheckResolutionInputs,
    pub(in crate::query) const_eval: Option<ConstCheck>,
    pub(in crate::query) const_module: Option<Arc<nia_const_ir::ResolvedConstModule>>,
}

pub(super) struct BodyCheckResolutionContext<'a> {
    pub(super) source_version: nia_source::SourceVersion,
    pub(super) origins: &'a nia_node_id::NodeOriginTable,
    pub(super) active_item_tree: Arc<ActiveModuleItemTree>,
    pub(super) defs: &'a DefCollection,
    pub(super) type_resolution: &'a TypeResolution,
    pub(super) lowered: &'a TypeLowering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::query) struct BodyLocalItemSignaturesQuery(pub(in crate::query) ModuleId);

impl QueryKey<CompilerContext> for BodyLocalItemSignaturesQuery {
    type Value = ItemSignatures;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "body_local_item_signatures"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let lowered = type_lowering_semantic(db, self.0)?;
        body_local_item_signatures(db, self.0, &lowered)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

fn body_local_item_signatures(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    lowered: &TypeLowering,
) -> QueryResult<ItemSignatures> {
    let defs = full_module_defs_semantic(db, module_id)?;
    let functions = collect_body_signature_subset(
        db,
        module_id,
        nia_item_tree::SignatureItemSet::Functions,
        &defs,
        lowered,
    )?;
    let extension_functions = collect_body_signature_subset(
        db,
        module_id,
        nia_item_tree::SignatureItemSet::ExtensionFunctions,
        &defs,
        lowered,
    )?;
    let values = collect_body_signature_subset(
        db,
        module_id,
        nia_item_tree::SignatureItemSet::Values,
        &defs,
        lowered,
    )?;
    let types = collect_body_signature_subset(
        db,
        module_id,
        nia_item_tree::SignatureItemSet::Types,
        &defs,
        lowered,
    )?;
    let traits = collect_body_signature_subset(
        db,
        module_id,
        nia_item_tree::SignatureItemSet::Traits,
        &defs,
        lowered,
    )?;
    let mut function_signatures = functions.functions;
    function_signatures.extend(extension_functions.functions);
    function_signatures.extend(traits.functions.clone());
    let mut global_signatures = values.globals;
    global_signatures.extend(functions.globals);
    global_signatures.extend(extension_functions.globals);
    global_signatures.extend(traits.globals);
    let mut const_signatures = values.consts;
    const_signatures.extend(functions.consts);
    const_signatures.extend(extension_functions.consts);
    const_signatures.extend(traits.consts);
    let mut diagnostics = functions.diagnostics;
    diagnostics.extend(extension_functions.diagnostics);
    diagnostics.extend(values.diagnostics);
    diagnostics.extend(types.diagnostics);
    diagnostics.extend(traits.diagnostics);
    Ok(ItemSignatures {
        functions: function_signatures,
        structs: types.structs,
        unions: types.unions,
        traits: traits.traits,
        trait_impls: traits.trait_impls,
        enums: types.enums,
        type_aliases: types.type_aliases,
        globals: global_signatures,
        consts: const_signatures,
        diagnostics,
    })
}

fn collect_body_signature_subset(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    set: nia_item_tree::SignatureItemSet,
    defs: &DefCollection,
    lowered: &TypeLowering,
) -> QueryResult<ItemSignatures> {
    let active_item_tree = db.get(SignatureItemTreeQuery(module_id, set))?;
    let symbols = db.context().symbols();
    Ok(nia_item_signatures::collect_item_signatures(
        nia_item_signatures::ItemSignatureInput {
            source: nia_item_signatures::ItemSignatureSource::ActiveItemTree(&active_item_tree),
            defs,
            lowered,
            type_store: db.context().type_store(),
            symbols: Some(&symbols),
        },
    )?)
}
