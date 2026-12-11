#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleGraphQuery;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleGraphRevisionQuery(pub(crate) nia_loader_contract::ProviderFactRevision);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleSourceIdQuery(pub(crate) nia_imports::ModuleId);

use crate::facade_facts::ModuleFacadeFacts;
use crate::provider_facts::{ProviderDemandsQuery, ProviderFactEvent};
use crate::provider_loading::{
    add_public_reexport_source_module, module_defines_extensions, module_has_import_effects,
    process_provider_request, process_reexport_provider_request,
};
use crate::queries::{
    ModuleDeclarationsQuery, module_declarations_query, module_facade_facts_query,
    provider_summary_query,
};
use crate::used_paths::{UsedModulePath, UsedModulePathProcessing};
use crate::{LoaderContext, RuntimeSpec, runtime_package_root_path};
use nia_diagnostic::Diagnostic;
use nia_ids::ModuleId;
use nia_imports::{
    ModuleGraph, ModuleGraphError, ModuleGraphSnapshot, ModuleNode, ModulePath,
    ResolvedModuleDeclaration, module_declaration_visibility_allows,
};
use nia_loader_contract::{ProgramDiagnostic, ProgramDiagnosticBundles};
use nia_provider_summary::ProviderSummary;
use nia_query::{QueryDb, QueryError, QueryFingerprintPolicy, QueryKey, QueryResult};
use nia_source::{SourceId, SourceIdentity, SourcePath};
use nia_symbol::SymbolId;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GraphModuleDeclarationsQuery(ModuleDeclarationsQuery);

#[derive(Debug, PartialEq)]
pub(crate) struct GraphModuleDeclarations {
    readable: bool,
    declarations: Vec<ResolvedModuleDeclaration>,
    package_roots: Vec<SymbolId>,
    used_module_paths: Vec<UsedModulePath>,
    explicit_imports: Vec<(SymbolId, UsedModulePath)>,
}

impl QueryKey<LoaderContext> for GraphModuleDeclarationsQuery {
    type Value = GraphModuleDeclarations;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "graph_module_declarations"
    }

    fn description(&self) -> String {
        format!("{}({:?})", Self::name(), self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let module = db.get(self.0)?;
        let declarations = &module.semantic;
        Ok(GraphModuleDeclarations {
            readable: module.readable,
            // The graph carries module declaration spans for navigation and
            // traversal diagnostics. Import name spans are only used by diagnostics.
            declarations: declarations.declarations.clone(),
            package_roots: declarations.package_roots.clone(),
            used_module_paths: declarations.used_module_paths.clone(),
            explicit_imports: declarations
                .explicit_imports
                .iter()
                .map(|import| (import.alias, import.path.clone()))
                .collect(),
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

/// Query-local memoization for facts repeatedly consulted while one module
/// graph revision is being assembled. The first lookup still goes through the
/// query database and records the dependency; later lookups in the same graph
/// transaction reuse that exact immutable result without repeating slot and
/// source-version lookup work.
pub(crate) struct ModuleGraphFactMemo<'a> {
    db: &'a QueryDb<LoaderContext>,
    provider_lookup_changed_graph: bool,
    sources: BTreeSet<String>,
    module_declarations: std::collections::HashMap<
        nia_source::SourceIdentity,
        std::sync::Arc<GraphModuleDeclarations>,
    >,
    provider_summaries: std::collections::HashMap<
        nia_source::SourceIdentity,
        std::sync::Arc<nia_provider_summary::ProviderSummary>,
    >,
    module_facade_facts:
        std::collections::HashMap<nia_source::SourceIdentity, std::sync::Arc<ModuleFacadeFacts>>,
    trait_provider_modules: HashMap<Vec<ModuleId>, Vec<Arc<TraitProviderModules>>>,
}

impl<'a> ModuleGraphFactMemo<'a> {
    fn new(db: &'a QueryDb<LoaderContext>) -> Self {
        Self {
            db,
            provider_lookup_changed_graph: false,
            sources: BTreeSet::new(),
            module_declarations: std::collections::HashMap::new(),
            provider_summaries: std::collections::HashMap::new(),
            module_facade_facts: std::collections::HashMap::new(),
            trait_provider_modules: HashMap::new(),
        }
    }

    pub(crate) fn db(&self) -> &'a QueryDb<LoaderContext> {
        self.db
    }

    fn module_declarations(
        &mut self,
        path: &SourcePath,
    ) -> QueryResult<std::sync::Arc<GraphModuleDeclarations>> {
        let identity = path.identity();
        if let Some(value) = self.module_declarations.get(&identity) {
            return Ok(std::sync::Arc::clone(value));
        }
        let declarations = module_declarations_query(self.db, path)?;
        let value = self.db.get(GraphModuleDeclarationsQuery(declarations))?;
        self.sources.insert(path.as_str().to_owned());
        self.module_declarations
            .insert(identity, std::sync::Arc::clone(&value));
        Ok(value)
    }

    pub(crate) fn provider_summary(
        &mut self,
        path: &SourcePath,
    ) -> QueryResult<std::sync::Arc<nia_provider_summary::ProviderSummary>> {
        let identity = path.identity();
        if let Some(value) = self.provider_summaries.get(&identity) {
            return Ok(std::sync::Arc::clone(value));
        }
        let value = self.db.get(provider_summary_query(self.db, path)?)?;
        self.sources.insert(path.as_str().to_owned());
        self.provider_summaries
            .insert(identity, std::sync::Arc::clone(&value));
        Ok(value)
    }

    pub(crate) fn module_facade_facts(
        &mut self,
        path: &SourcePath,
    ) -> QueryResult<std::sync::Arc<ModuleFacadeFacts>> {
        let identity = path.identity();
        if let Some(value) = self.module_facade_facts.get(&identity) {
            return Ok(std::sync::Arc::clone(value));
        }
        let value = self.db.get(module_facade_facts_query(self.db, path)?)?;
        self.sources.insert(path.as_str().to_owned());
        self.module_facade_facts
            .insert(identity, std::sync::Arc::clone(&value));
        Ok(value)
    }

    fn trait_provider_modules(
        &mut self,
        graph: &ModuleGraph,
        roots: Vec<ModuleId>,
    ) -> QueryResult<impl Iterator<Item = &TraitProviderModule>> {
        if !self.trait_provider_modules.contains_key(&roots) {
            let packages = roots
                .iter()
                .filter_map(|&id| graph.get(id))
                .map(|root| (root.path.clone(), root.module_path.clone()))
                .collect();
            let modules = trait_provider_catalogs(self.db, packages)?;
            self.sources.extend(
                modules
                    .iter()
                    .flat_map(|catalog| catalog.sources.iter().cloned()),
            );
            self.trait_provider_modules.insert(roots.clone(), modules);
        }
        Ok(self.trait_provider_modules[&roots]
            .iter()
            .flat_map(|catalog| &catalog.providers))
    }
}

pub(crate) fn namespace_completion_graph(
    db: &QueryDb<LoaderContext>,
    current: ModuleId,
    root: nia_imports::ModuleRootSegment,
    imported_root: Option<ModuleId>,
    segments: &[SymbolId],
    prefix: &str,
) -> QueryResult<Option<(ModuleGraph, Vec<Arc<nia_defs::DefCollection>>)>> {
    let base = db.get(ModuleGraphQuery)?;
    let mut graph = (*base.semantic).clone();
    let mut memo = ModuleGraphFactMemo::new(db);
    let matches_prefix = |name| {
        prefix.is_empty()
            || db
                .context()
                .symbols
                .resolve(name)
                .is_some_and(|name| name.starts_with(prefix))
    };
    let result = (|| -> TraversalResult<_> {
        let Some(node) = graph.get(current).cloned() else {
            return Ok(None);
        };
        if let nia_imports::ModuleRootSegment::Named(name) = root
            && imported_root.is_none()
            && !node.children.contains_key(&name)
        {
            mount_module_packages(db, &mut graph, &node, &[name])?;
        }
        let Some(mut module) =
            imported_root.or_else(|| graph.root_module_for_segment(current, root))
        else {
            return Ok(None);
        };
        for segment in segments {
            let Some(next) = add_visible_declared_module_path(
                &mut graph,
                current,
                module,
                std::slice::from_ref(segment),
                UsedModulePathProcessing::Never,
                &mut memo,
            )?
            else {
                return Ok(None);
            };
            if next == module {
                return Ok(None);
            }
            module = next;
        }
        let mut pending = vec![module];
        let mut visited = HashSet::new();
        while let Some(owner) = pending.pop() {
            if !visited.insert(owner) {
                continue;
            }
            let Some(node) = graph.get(owner).cloned() else {
                continue;
            };
            let declarations = memo.module_declarations(&node.path)?;
            mount_module_packages(db, &mut graph, &node, &declarations.package_roots)?;
            for declaration in &declarations.declarations {
                if matches_prefix(declaration.name)
                    && module_declaration_visibility_allows(
                        declaration.visibility,
                        &graph,
                        owner,
                        current,
                    )
                {
                    add_declared_module_child_with_processing(
                        db,
                        &mut graph,
                        owner,
                        declaration.clone(),
                        false,
                        false,
                        &mut memo,
                    )?;
                }
            }
            let facts = memo.module_facade_facts(&node.path)?;
            for reexport in facts.public_reexports() {
                if reexport
                    .exposed_name
                    .is_some_and(|name| !matches_prefix(name))
                {
                    continue;
                }
                let Some(start) = used_path_start(&graph, owner, &reexport.source) else {
                    continue;
                };
                let source = add_visible_declared_module_path(
                    &mut graph,
                    owner,
                    start,
                    reexport.source.segments(),
                    UsedModulePathProcessing::Never,
                    &mut memo,
                )?;
                if reexport.exposed_name.is_none()
                    && let Some(source) = source
                {
                    pending.push(source);
                }
            }
        }
        let defs = graph
            .modules()
            .map(|module| {
                if base.semantic.get(module.id).is_none()
                    || !memo.module_declarations(&module.path)?.readable
                {
                    return Ok(Arc::new(crate::queries::public_surface_definitions(
                        db,
                        module.source_id,
                        module.id,
                    )?));
                }
                let key = crate::queries::public_surface_module_facts_query(db, module.source_id)?;
                Ok(Arc::new(
                    db.get(key)?.materialize_for_public_surface(module.id),
                ))
            })
            .collect::<QueryResult<_>>()?;
        Ok(Some((graph, defs)))
    })();
    match result {
        Ok(graph) => Ok(graph),
        Err(TraversalError::Diagnostic(_)) => Ok(None),
        Err(TraversalError::Query(error)) => Err(error),
    }
}

#[derive(Debug)]
pub(crate) enum TraversalError {
    Query(QueryError),
    Diagnostic(Diagnostic),
}

impl From<QueryError> for TraversalError {
    fn from(error: QueryError) -> Self {
        Self::Query(error)
    }
}

impl From<Diagnostic> for TraversalError {
    fn from(diagnostic: Diagnostic) -> Self {
        Self::Diagnostic(diagnostic)
    }
}

impl From<nia_ice::Ice> for TraversalError {
    fn from(ice: nia_ice::Ice) -> Self {
        Self::Query(ice.into())
    }
}

impl From<ModuleGraphError> for TraversalError {
    fn from(error: ModuleGraphError) -> Self {
        match error {
            ModuleGraphError::Diagnostic(diagnostic) => Self::Diagnostic(diagnostic),
            ModuleGraphError::Internal(ice) => Self::Query(ice.into()),
        }
    }
}

pub(crate) type TraversalResult<T> = Result<T, TraversalError>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModuleGraphValue {
    pub(crate) semantic: ModuleGraphSnapshot,
    pub(crate) diagnostics: ProgramDiagnosticBundles,
    pub(crate) consulted_sources: Arc<BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModuleGraphRevision {
    graph: ModuleGraphValue,
    pub(crate) provider_lookup_changed_graph: bool,
}

impl QueryKey<LoaderContext> for ModuleGraphQuery {
    type Value = ModuleGraphValue;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_graph"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let provider_facts = db.get(ProviderDemandsQuery)?;
        Ok(db
            .get(ModuleGraphRevisionQuery(provider_facts.revision()))?
            .graph
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<LoaderContext> for ModuleGraphRevisionQuery {
    type Value = ModuleGraphRevision;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_graph_revision"
    }

    fn description(&self) -> String {
        format!("module_graph_revision({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let event = db.context().provider_facts.event(self.0).ok_or_else(|| {
            db.invalid_input(self, format!("unknown provider fact revision {:?}", self.0))
        })?;
        let graph = match event {
            ProviderFactEvent::Current { demands } if demands.is_empty() => db
                .get(InitialModuleGraphQuery)
                .map(|graph| (*graph).clone()),
            ProviderFactEvent::Current { demands } => build_module_graph(db, None, &demands),
            ProviderFactEvent::Added { previous, demands } => {
                let seed = db.get(ModuleGraphRevisionQuery(previous))?;
                build_module_graph(db, Some(&seed.graph), &demands)
            }
            ProviderFactEvent::Replaced { demands } => build_module_graph(db, None, &demands),
        }?;
        db.context().provider_facts.compact_transition(self.0);
        Ok(graph)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct InitialModuleGraphQuery;

impl QueryKey<LoaderContext> for InitialModuleGraphQuery {
    type Value = ModuleGraphRevision;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "initial_module_graph"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        build_module_graph(db, None, &HashSet::new())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<LoaderContext> for ModuleSourceIdQuery {
    type Value = Option<SourceId>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_source_id"
    }

    fn description(&self) -> String {
        format!("module_source_id({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        Ok(graph.semantic.get(self.0).map(|module| module.source_id))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

fn build_module_graph(
    db: &QueryDb<LoaderContext>,
    seed: Option<&ModuleGraphValue>,
    new_provider_demands: &std::collections::HashSet<nia_loader_contract::ProviderDemand>,
) -> QueryResult<ModuleGraphRevision> {
    db.context()
        .runtime
        .validate_for_target(&db.context().target)
        .map_err(|error| db.invalid_input(&ModuleGraphQuery, error.to_string()))?;
    let mut fresh_diagnostics = Vec::new();
    let mut pending_trait_provider_imports = Vec::new();
    let mut fact_memo = ModuleGraphFactMemo::new(db);
    // A changed graph built solely from lookups already identifies the cause.
    // Only a mixed batch needs to distinguish lookups from module activation.
    fact_memo.provider_lookup_changed_graph = !new_provider_demands.is_empty()
        && new_provider_demands
            .iter()
            .all(|demand| demand.request.invalidates_resolved_body_facts());
    // Index demands by the module whose graph node must process them. Module
    // activation/body requests name their target explicitly; provider method
    // requests are owned by their requesting source module. Keeping this
    // distinction here prevents a demand from being consumed before its node
    // exists, which used to corrupt persisted replay plans.
    let mut provider_demands_by_target = HashMap::<SourceIdentity, Vec<&_>>::new();
    for demand in new_provider_demands {
        provider_demands_by_target
            .entry(provider_demand_target_identity(demand))
            .or_default()
            .push(demand);
    }
    for demands in provider_demands_by_target.values_mut() {
        demands.sort_unstable_by_key(|demand| provider_demand_order(demand));
    }
    let (mut graph, prior_diagnostics, mut index) = match seed {
        Some(value) => {
            fact_memo.sources = (*value.consulted_sources).clone();
            let graph = (*value.semantic).clone();
            let existing_modules = graph.modules().count();
            (graph, value.diagnostics.clone(), existing_modules)
        }
        None => {
            let mut graph = ModuleGraph::in_session(
                db.context().entry_path.clone(),
                std::sync::Arc::new(db.context().symbols.clone()),
                db.context().module_graph_session.clone(),
            )?;
            bind_entry_as_std(db, &mut graph);
            inject_entry_runtime(db, &mut graph)?;
            (
                graph,
                ProgramDiagnosticBundles::from_diagnostics_in(
                    db.context().diagnostic_store.clone(),
                    Vec::new(),
                )?,
                0,
            )
        }
    };
    // Provider plans may be replayed into a fresh graph. Materialize their
    // module targets through declared-module edges before the graph traversal
    // reaches those targets, then apply semantic/body selection in either the
    // fresh or incremental path.
    let mut pending_provider_targets = Vec::new();
    let mut target_demands = new_provider_demands
        .iter()
        .filter_map(|demand| {
            let (module_path, kind_order) = match &demand.request {
                nia_loader_contract::ProviderRequest::ModuleSemantic { module_path } => {
                    (module_path, 0_u8)
                }
                nia_loader_contract::ProviderRequest::ModuleBody { module_path } => {
                    (module_path, 1_u8)
                }
                nia_loader_contract::ProviderRequest::Method { .. }
                | nia_loader_contract::ProviderRequest::TraitImpl { .. } => return None,
            };
            Some((
                module_path.identity().clone(),
                kind_order,
                demand.source_path.identity().clone(),
                demand,
            ))
        })
        .collect::<Vec<_>>();
    target_demands.sort_unstable_by(|left, right| {
        (&left.0, left.1, &left.2).cmp(&(&right.0, right.1, &right.2))
    });
    for (_, _, _, demand) in target_demands {
        let (module_path, is_body) = match &demand.request {
            nia_loader_contract::ProviderRequest::ModuleSemantic { module_path } => {
                (module_path, false)
            }
            nia_loader_contract::ProviderRequest::ModuleBody { module_path } => (module_path, true),
            nia_loader_contract::ProviderRequest::Method { .. }
            | nia_loader_contract::ProviderRequest::TraitImpl { .. } => unreachable!(),
        };
        if let Some(module_id) = ensure_provider_target_module(
            &mut graph,
            &demand.source_path,
            module_path,
            &mut fact_memo,
            &mut fresh_diagnostics,
        )? {
            let activation = if is_body {
                mark_process_used_paths_and_process(db, &mut graph, module_id, &mut fact_memo)
            } else {
                mark_semantic_used_paths_and_process(db, &mut graph, module_id, &mut fact_memo)
            };
            record_traversal_diagnostic(activation, &mut fresh_diagnostics, module_path)?;
        } else {
            pending_provider_targets.push((&demand.source_path, module_path));
        }
    }
    let existing_nodes = graph.modules().take(index).cloned().collect::<Vec<_>>();
    for node in existing_nodes {
        let Some(demands) = provider_demands_by_target
            .get(&node.path.identity())
            .map(Vec::as_slice)
        else {
            continue;
        };
        let lookup_demands = demands
            .iter()
            .copied()
            .filter(|demand| {
                matches!(
                    &demand.request,
                    nia_loader_contract::ProviderRequest::Method { .. }
                        | nia_loader_contract::ProviderRequest::TraitImpl { .. }
                )
            })
            .collect::<Vec<_>>();
        if lookup_demands.is_empty() {
            continue;
        }
        let declarations = demands
            .iter()
            .any(|demand| {
                matches!(
                    &demand.request,
                    nia_loader_contract::ProviderRequest::Method { .. }
                )
            })
            .then(|| fact_memo.module_declarations(&node.path))
            .transpose()?;
        let imports = declarations
            .as_ref()
            .map(|declarations| declarations.explicit_imports.as_slice())
            .unwrap_or_default();
        apply_provider_demands(
            &mut graph,
            &node,
            imports,
            &lookup_demands,
            &mut fresh_diagnostics,
            &mut pending_trait_provider_imports,
            &mut fact_memo,
        )?;
    }
    process_pending_trait_provider_imports(
        db,
        &mut graph,
        &mut pending_trait_provider_imports,
        &mut fresh_diagnostics,
        &mut fact_memo,
    )?;
    loop {
        let node = graph.modules().nth(index).cloned();
        let Some(node) = node else {
            break;
        };
        let declarations = fact_memo.module_declarations(&node.path)?;
        mount_module_packages(db, &mut graph, &node, &declarations.package_roots)?;
        let builtin_traits = fact_memo
            .provider_summary(&node.path)?
            .implemented_builtin_trait_names();
        if !builtin_traits.is_empty() {
            if graph.std_package_root().is_none() {
                mount_module_packages(db, &mut graph, &node, &[nia_symbol::known::STD])?;
            }
            record_traversal_diagnostic(
                add_builtin_declarations(&mut graph, &builtin_traits, &mut fact_memo),
                &mut fresh_diagnostics,
                &node.path,
            )?;
        }
        ensure_missing_provider_targets(
            &mut graph,
            &mut pending_provider_targets,
            &mut fact_memo,
            &mut fresh_diagnostics,
        )?;
        if should_eager_add_declarations(db.context(), &node) {
            record_traversal_diagnostic(
                add_declared_module_children(db, &mut graph, node.id, &mut fact_memo),
                &mut fresh_diagnostics,
                &node.path,
            )?;
        }
        if should_process_used_module_paths(db.context(), &node) {
            for path in ordered_used_module_paths(&declarations.used_module_paths) {
                record_traversal_diagnostic(
                    add_used_module_path(db, &mut graph, node.id, &path, &mut fact_memo),
                    &mut fresh_diagnostics,
                    &node.path,
                )?;
            }
        }
        apply_provider_demands(
            &mut graph,
            &node,
            &declarations.explicit_imports,
            provider_demands_by_target
                .get(&node.path.identity())
                .map(Vec::as_slice)
                .unwrap_or_default(),
            &mut fresh_diagnostics,
            &mut pending_trait_provider_imports,
            &mut fact_memo,
        )?;
        process_pending_trait_provider_imports(
            db,
            &mut graph,
            &mut pending_trait_provider_imports,
            &mut fresh_diagnostics,
            &mut fact_memo,
        )?;
        index += 1;
    }
    // Every demand must have reached the node that owns its application. A
    // missing target is a loader invariant failure, never a satisfied request;
    // persisting the resulting graph would otherwise make the next build
    // permanently incomplete.
    let mut missing_targets = new_provider_demands
        .iter()
        .filter(|demand| {
            graph
                .module_id_for_source_identity(&provider_demand_target_identity(demand))
                .is_none()
        })
        .map(|demand| format!("{demand:?}"))
        .collect::<Vec<_>>();
    missing_targets.sort_unstable();
    if !missing_targets.is_empty() {
        return Err(QueryError::internal(format!(
            "provider demands refer to modules absent from the graph: {}",
            missing_targets.join("; ")
        )));
    }
    let diagnostics = ProgramDiagnosticBundles::from_diagnostics_in(
        db.context().diagnostic_store.clone(),
        fresh_diagnostics
            .into_iter()
            .map(|(path, diagnostic)| ProgramDiagnostic { path, diagnostic })
            .collect(),
    )?;
    Ok(ModuleGraphRevision {
        provider_lookup_changed_graph: fact_memo.provider_lookup_changed_graph,
        graph: ModuleGraphValue {
            semantic: ModuleGraphSnapshot::new(graph),
            diagnostics: prior_diagnostics.append(&diagnostics)?,
            consulted_sources: Arc::new(fact_memo.sources),
        },
    })
}

fn provider_demand_target_identity(demand: &nia_loader_contract::ProviderDemand) -> SourceIdentity {
    match &demand.request {
        nia_loader_contract::ProviderRequest::ModuleSemantic { module_path }
        | nia_loader_contract::ProviderRequest::ModuleBody { module_path } => {
            module_path.identity()
        }
        nia_loader_contract::ProviderRequest::Method { .. }
        | nia_loader_contract::ProviderRequest::TraitImpl { .. } => demand.source_path.identity(),
    }
}

fn ensure_missing_provider_targets(
    graph: &mut ModuleGraph,
    pending: &mut Vec<(&SourcePath, &SourcePath)>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
) -> QueryResult<()> {
    pending.retain(|(_, module)| {
        graph
            .module_id_for_source_identity(&module.identity())
            .is_none()
    });
    for &(requester, module) in pending.iter() {
        ensure_provider_target_module(graph, requester, module, fact_memo, diagnostics)?;
    }
    Ok(())
}

fn ensure_provider_target_module(
    graph: &mut ModuleGraph,
    requesting_path: &SourcePath,
    target_path: &SourcePath,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
) -> QueryResult<Option<nia_imports::ModuleId>> {
    let target_identity = target_path.identity();
    if let Some(module_id) = graph.module_id_for_source_identity(&target_identity) {
        return Ok(Some(module_id));
    }
    let Some(requesting_module) = graph.module_id_for_source_identity(&requesting_path.identity())
    else {
        return Ok(None);
    };
    let roots = graph
        .modules()
        .filter(|module| module.module_path.is_package_root())
        .cloned()
        .collect::<Vec<_>>();
    for root in roots {
        let Some(segments) = find_declared_module_segments(
            graph,
            &root.path,
            &root.module_path,
            &target_identity,
            fact_memo,
        )?
        else {
            continue;
        };
        let mut target_module = None;
        record_traversal_diagnostic(
            add_visible_declared_module_path(
                graph,
                requesting_module,
                root.id,
                &segments,
                UsedModulePathProcessing::Never,
                fact_memo,
            )
            .map(|module_id| target_module = module_id),
            diagnostics,
            target_path,
        )?;
        if let Some(module_id) = target_module
            && graph
                .get(module_id)
                .is_some_and(|module| module.path.identity() == target_identity)
        {
            return Ok(Some(module_id));
        }
    }
    Ok(None)
}

fn find_declared_module_segments(
    graph: &ModuleGraph,
    root_path: &SourcePath,
    root_module_path: &nia_imports::ModulePath,
    target: &SourceIdentity,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> QueryResult<Option<Vec<SymbolId>>> {
    struct PendingModule {
        path: SourcePath,
        module_path: nia_imports::ModulePath,
        segments: Vec<SymbolId>,
    }

    let mut pending = vec![PendingModule {
        path: root_path.clone(),
        module_path: root_module_path.clone(),
        segments: Vec::new(),
    }];
    let mut visited = HashSet::new();
    while let Some(parent) = pending.pop() {
        if !visited.insert(parent.path.identity()) {
            continue;
        }
        let declarations = fact_memo.module_declarations(&parent.path)?;
        for declaration in declarations.declarations.iter().rev() {
            let child_path = graph.declared_child_source_path_for(
                &parent.path,
                &parent.module_path,
                declaration.name,
            );
            if !source_module_can_contain_target(&child_path.identity(), target) {
                continue;
            }
            let mut segments = parent.segments.clone();
            segments.push(declaration.name);
            if child_path.identity() == *target {
                return Ok(Some(segments));
            }
            pending.push(PendingModule {
                path: child_path,
                module_path: parent.module_path.child(declaration.name),
                segments,
            });
        }
    }
    Ok(None)
}

fn source_module_can_contain_target(module: &SourceIdentity, target: &SourceIdentity) -> bool {
    if module == target {
        return true;
    }
    let Some(module_base) = module.normalized_path().strip_suffix(".nia") else {
        return false;
    };
    target
        .normalized_path()
        .strip_prefix(module_base)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

fn mount_module_packages(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    node: &ModuleNode,
    packages: &[SymbolId],
) -> QueryResult<()> {
    let map = &db.context().module_map;
    let scoped = map.has_scope(&node.path);
    if scoped {
        graph.isolate_package_roots(node.id);
    }
    for name in packages {
        let Some((instance, path)) = map.binding_for_source(&node.path, *name) else {
            continue;
        };
        let root = graph.intern_package_root(&instance, path.clone())?;
        if scoped {
            graph.bind_package_alias(node.id, *name, root);
        }
    }
    Ok(())
}

fn process_pending_trait_provider_imports(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    pending: &mut Vec<nia_imports::ModuleId>,
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> QueryResult<()> {
    for provider in pending.drain(..) {
        if let Some(provider_node) = graph.get(provider).cloned() {
            // Processing a provider's imports starts by selecting that module.
            fact_memo.provider_lookup_changed_graph |= !provider_node.semantic_selected;
            record_traversal_diagnostic(
                process_trait_provider_imports(db, graph, provider, fact_memo),
                diagnostics,
                &provider_node.path,
            )?;
        }
    }
    Ok(())
}

/// Selects the provider's direct semantic imports without promoting its whole
/// import closure. Trait witnesses contribute facts to the requesting module;
/// their ordinary extension scope remains lazy and local to the provider.
fn process_trait_provider_imports(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    if !graph.mark_semantic_selected(module_id) {
        return Ok(());
    }
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(());
    };
    let declarations = fact_memo.module_declarations(&node.path)?;
    mount_module_packages(db, graph, &node, &declarations.package_roots)?;
    for path in ordered_used_module_paths(&declarations.used_module_paths) {
        if matches!(
            path.processing(),
            UsedModulePathProcessing::IfSelectedItem
                | UsedModulePathProcessing::IfImportHasEffects
                | UsedModulePathProcessing::IfProvidesTraitMethod { .. }
        ) {
            continue;
        }
        let Some(start) = used_path_start(graph, module_id, &path) else {
            continue;
        };
        if let Some(package) = path.activates_package_facade() {
            activate_package_facade(db, graph, module_id, package, fact_memo)?;
        }
        let shallow_path = path.with_appended_segments_with_processing_mode(
            &[],
            path.include_declared_children(),
            UsedModulePathProcessing::Never,
        );
        let Some(imported) = add_visible_declared_module_path(
            graph,
            module_id,
            start,
            shallow_path.segments(),
            shallow_path.processing(),
            fact_memo,
        )?
        else {
            continue;
        };
        if shallow_path.include_declared_children() {
            add_declared_module_children(db, graph, imported, fact_memo)?;
        }
    }
    Ok(())
}

fn record_traversal_diagnostic(
    result: TraversalResult<()>,
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
    path: &SourcePath,
) -> QueryResult<()> {
    match result {
        Ok(()) => Ok(()),
        Err(TraversalError::Query(error)) => Err(error),
        Err(TraversalError::Diagnostic(diagnostic)) => {
            diagnostics.push((path.clone(), diagnostic));
            Ok(())
        }
    }
}

fn activate_semantic_provider_module(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_path: &SourcePath,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(module_id) = graph.module_id_for_source_identity(&module_path.identity()) else {
        return Ok(());
    };
    mark_semantic_used_paths_and_process(db, graph, module_id, fact_memo)
}

fn mark_semantic_used_paths_and_process(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    if !graph.mark_semantic_selected(module_id) {
        return Ok(());
    }
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(());
    };
    process_semantic_module_dependencies(db, graph, &node, fact_memo)
}

/// Processes a selected module's semantic dependencies without promoting it
/// to the eager source-processing state. Provider paths may need declarations
/// from a module whose own `using` graph must remain lazy.
fn process_semantic_module_dependencies(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    node: &ModuleNode,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let declarations = fact_memo.module_declarations(&node.path)?;
    mount_module_packages(db, graph, node, &declarations.package_roots)?;
    for path in ordered_used_module_paths(&declarations.used_module_paths) {
        add_semantic_used_module_path(db, graph, node.id, &path, fact_memo)?;
    }
    Ok(())
}

fn add_semantic_used_module_path(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    if matches!(
        path.processing(),
        UsedModulePathProcessing::IfImportHasEffects
            | UsedModulePathProcessing::IfProvidesTraitMethod { .. }
    ) {
        return add_used_module_path(db, graph, current_module, path, fact_memo);
    }
    if path.processing() == UsedModulePathProcessing::Never {
        return Ok(());
    }
    let Some(start) = used_path_start(graph, current_module, path) else {
        return Ok(());
    };
    if let Some(package) = path.activates_package_facade() {
        activate_package_facade(db, graph, current_module, package, fact_memo)?;
    }
    let shallow_path = path.with_appended_segments_with_processing_mode(
        &[],
        path.include_declared_children(),
        UsedModulePathProcessing::Never,
    );
    let Some(module_id) = add_visible_declared_module_path(
        graph,
        current_module,
        start,
        shallow_path.segments(),
        shallow_path.processing(),
        fact_memo,
    )?
    else {
        return Ok(());
    };
    if shallow_path.include_declared_children() {
        add_declared_module_children(db, graph, module_id, fact_memo)?;
    }
    mark_semantic_used_paths_and_process(db, graph, module_id, fact_memo)
}

fn apply_provider_demands(
    graph: &mut ModuleGraph,
    node: &ModuleNode,
    imports: &[(SymbolId, UsedModulePath)],
    demands: &[&nia_loader_contract::ProviderDemand],
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
    pending_trait_provider_imports: &mut Vec<nia_imports::ModuleId>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> QueryResult<()> {
    let db = fact_memo.db();
    let mut before_lookup = None;
    for demand in demands {
        if let nia_loader_contract::ProviderRequest::ModuleSemantic { module_path } =
            &demand.request
        {
            record_traversal_diagnostic(
                activate_semantic_provider_module(db, graph, module_path, fact_memo),
                diagnostics,
                module_path,
            )?;
            continue;
        }
        if let nia_loader_contract::ProviderRequest::ModuleBody { module_path } = &demand.request {
            record_traversal_diagnostic(
                mark_process_used_paths_and_process(db, graph, node.id, fact_memo),
                diagnostics,
                module_path,
            )?;
            continue;
        }
        // Trait implementations are package-owned facts: the owner packages
        // are searched, and `using` paths never add a third package to the
        // candidate set. A method demand also searches the importing module's
        // scope below, which is where inherent extension methods come from.
        // The batch is ordered with all module activations first. Compare
        // only the lookup suffix, until one such batch changes the graph.
        if !fact_memo.provider_lookup_changed_graph && before_lookup.is_none() {
            before_lookup = Some(graph.clone());
        }
        apply_trait_demand(
            db,
            graph,
            node,
            &demand.request,
            diagnostics,
            pending_trait_provider_imports,
            fact_memo,
        )?;
        if matches!(
            &demand.request,
            nia_loader_contract::ProviderRequest::TraitImpl { .. }
        ) {
            continue;
        }
        for (alias, import) in imports {
            let processing = match &demand.request {
                nia_loader_contract::ProviderRequest::Method {
                    target_type_name,
                    method_name,
                    ..
                } => UsedModulePathProcessing::IfProvidesTraitMethod {
                    target_type_name: *target_type_name,
                    associated_name: *method_name,
                },
                nia_loader_contract::ProviderRequest::ModuleSemantic { .. } => continue,
                nia_loader_contract::ProviderRequest::ModuleBody { .. } => continue,
                nia_loader_contract::ProviderRequest::TraitImpl { .. } => continue,
            };
            let path = import.with_appended_segments_with_processing_mode(&[], false, processing);
            let before = graph
                .get(node.id)
                .map(|module| module.provider_dependencies.clone())
                .unwrap_or_default();
            record_traversal_diagnostic(
                add_used_module_path(db, graph, node.id, &path, fact_memo),
                diagnostics,
                &node.path,
            )?;
            // Which import a provider came through decides whether the
            // import is unused; an earlier import keeps a provider it shares
            // with a later one.
            let selected = graph
                .get(node.id)
                .map(|module| module.provider_dependencies.clone())
                .unwrap_or_default();
            for provider in selected {
                if before.binary_search(&provider).is_err() {
                    graph.add_import_provider_dependency(node.id, *alias, provider);
                }
            }
        }
    }
    if let Some(before) = before_lookup {
        fact_memo.provider_lookup_changed_graph |= before != *graph;
    }
    Ok(())
}

fn provider_demand_order(demand: &nia_loader_contract::ProviderDemand) -> u8 {
    match &demand.request {
        nia_loader_contract::ProviderRequest::ModuleSemantic { .. }
        | nia_loader_contract::ProviderRequest::ModuleBody { .. } => 0,
        nia_loader_contract::ProviderRequest::Method {
            target_type_name: Some(_),
            ..
        }
        | nia_loader_contract::ProviderRequest::TraitImpl {
            target_type_name: Some(_),
            ..
        } => 1,
        nia_loader_contract::ProviderRequest::Method {
            target_type_name: None,
            ..
        }
        | nia_loader_contract::ProviderRequest::TraitImpl {
            target_type_name: None,
            ..
        } => 2,
    }
}

/// Searches the packages that own a demanded implementation and adds an
/// impl-provider edge for each matching module. Trait implementations are
/// package-owned facts, so the requester's imports never take part.
fn apply_trait_demand(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    requesting_node: &ModuleNode,
    request: &nia_loader_contract::ProviderRequest,
    diagnostics: &mut Vec<(SourcePath, Diagnostic)>,
    pending_trait_provider_imports: &mut Vec<nia_imports::ModuleId>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> QueryResult<()> {
    let argument_names;
    let (target_type_name, target_module_segments, packages, wanted) = match request {
        // An implementation can live in the trait's package or in a package
        // that owns a type of the goal, as the orphan rule allows; all of
        // them are searched.
        nia_loader_contract::ProviderRequest::TraitImpl {
            target_type_name,
            target_package,
            target_module_segments,
            trait_name,
            trait_package,
            trait_type_arguments,
        } => {
            argument_names = trait_type_arguments
                .iter()
                .map(|argument| argument.name)
                .collect::<Vec<_>>();
            (
                *target_type_name,
                target_module_segments,
                target_package
                    .iter()
                    .chain(trait_package)
                    .copied()
                    .chain(
                        trait_type_arguments
                            .iter()
                            .filter_map(|argument| argument.package),
                    )
                    .collect::<Vec<_>>(),
                TraitProviderMatch::Trait {
                    trait_name: *trait_name,
                    trait_type_argument_names: &argument_names,
                },
            )
        }
        // The trait is unknown until the type checker picks the method, so
        // the receiver's package and std, which owns every builtin trait, are
        // searched for implementations that can supply the method.
        nia_loader_contract::ProviderRequest::Method {
            target_type_name,
            target_package,
            target_module_segments,
            method_name: Some(method_name),
        } => (
            *target_type_name,
            target_module_segments,
            vec![*target_package, nia_symbol::known::STD],
            TraitProviderMatch::Method {
                method_name: *method_name,
            },
        ),
        nia_loader_contract::ProviderRequest::Method {
            method_name: None, ..
        }
        | nia_loader_contract::ProviderRequest::ModuleSemantic { .. }
        | nia_loader_contract::ProviderRequest::ModuleBody { .. } => return Ok(()),
    };
    let mut packages = packages;
    packages.sort();
    packages.dedup();
    let mut roots = Vec::new();
    for package in packages {
        if graph.package_root(&package).is_none() {
            mount_module_packages(db, graph, requesting_node, &[package])?;
        }
        let Some(root_id) = graph
            .package_root(&package)
            .or_else(|| graph.root_module_for_name(requesting_node.id, package))
        else {
            continue;
        };
        roots.push(root_id);
    }
    // Different method names can select the same witness. Only new edges
    // need to walk its declared path and schedule its imports.
    let selected = graph
        .get(requesting_node.id)
        .map(|node| node.trait_impl_dependencies.as_slice())
        .unwrap_or_default();
    let providers = fact_memo
        .trait_provider_modules(graph, roots)?
        .filter(|module| wanted.matches(module, target_type_name, target_module_segments))
        .filter(|module| {
            graph
                .module_id_for_module_path(&module.path)
                .is_none_or(|id| selected.binary_search(&id).is_err())
        })
        .map(|module| (module.path.package, module.path.segments.clone()))
        .collect::<Vec<_>>();
    for (package, segments) in providers {
        record_traversal_diagnostic(
            add_package_trait_provider(
                db,
                graph,
                requesting_node.id,
                package,
                &segments,
                pending_trait_provider_imports,
                fact_memo,
            ),
            diagnostics,
            &requesting_node.path,
        )?;
    }
    Ok(())
}

fn add_package_trait_provider(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    package: SymbolId,
    segments: &[SymbolId],
    pending_trait_provider_imports: &mut Vec<nia_imports::ModuleId>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(mut current) = graph.package_root(&package) else {
        return Ok(());
    };
    for segment in segments {
        // Implementation discovery follows ownership, not the caller's name
        // visibility. Each declaration is accessed from its own parent.
        let Some(next) = add_visible_declared_module_child_if_present(
            db, graph, current, current, segment, false, fact_memo,
        )?
        else {
            return Ok(());
        };
        current = next;
    }
    if graph.add_trait_impl_dependency(requesting_module, current)
        && !pending_trait_provider_imports.contains(&current)
    {
        pending_trait_provider_imports.push(current);
    }
    Ok(())
}

/// What an owner-package search looks for in each module's provider summary.
#[derive(Clone, Copy)]
enum TraitProviderMatch<'a> {
    /// An implementation of one trait.
    Trait {
        trait_name: SymbolId,
        trait_type_argument_names: &'a [Option<SymbolId>],
    },
    /// An implementation of a trait that can supply one method.
    Method { method_name: SymbolId },
}

#[derive(PartialEq)]
struct TraitProviderModule {
    path: ModulePath,
    summary: Arc<ProviderSummary>,
}

impl TraitProviderMatch<'_> {
    fn matches(
        &self,
        module: &TraitProviderModule,
        target_type_name: Option<SymbolId>,
        target_module_segments: &[SymbolId],
    ) -> bool {
        match self {
            Self::Trait {
                trait_name,
                trait_type_argument_names,
            } => module.summary.defines_trait_impl_at_module(
                target_type_name.as_ref(),
                target_module_segments,
                &module.path.segments,
                trait_name,
                trait_type_argument_names,
                None,
            ),
            Self::Method { method_name } => module.summary.defines_trait_method_impl_at_module(
                target_type_name.as_ref(),
                target_module_segments,
                &module.path.segments,
                method_name,
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TraitProviderModulesQuery(Vec<(SourcePath, ModulePath)>);

#[derive(PartialEq)]
pub(crate) struct TraitProviderModules {
    providers: Vec<TraitProviderModule>,
    sources: BTreeSet<String>,
    identities: BTreeSet<SourceIdentity>,
}

fn trait_provider_catalogs(
    db: &QueryDb<LoaderContext>,
    packages: Vec<(SourcePath, ModulePath)>,
) -> QueryResult<Vec<Arc<TraitProviderModules>>> {
    // A trait can be requested with many combinations of owner packages.
    // Keep the individual catalogs reusable, including the one for std.
    let catalogs = db.get_many(
        packages
            .iter()
            .map(|root| TraitProviderModulesQuery(vec![root.clone()])),
    )?;
    for (i, catalog) in catalogs.iter().enumerate() {
        if catalogs[..i]
            .iter()
            .any(|prior| !prior.identities.is_disjoint(&catalog.identities))
        {
            // A shared source needs one traversal to decide which declared
            // route wins. Preserve the combined traversal's package order.
            return Ok(vec![db.get(TraitProviderModulesQuery(packages))?]);
        }
    }
    Ok(catalogs)
}

impl QueryKey<LoaderContext> for TraitProviderModulesQuery {
    type Value = TraitProviderModules;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "trait_provider_modules"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        self.collect_modules(db)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl TraitProviderModulesQuery {
    fn collect_modules(&self, db: &QueryDb<LoaderContext>) -> QueryResult<TraitProviderModules> {
        let mut modules = Vec::new();
        let mut sources = BTreeSet::new();
        let mut visited = HashSet::new();
        let mut identities = BTreeSet::new();
        for (root_index, root) in self.0.iter().enumerate() {
            let mut level = vec![(vec![root_index], root.clone())];
            while !level.is_empty() {
                // Siblings and their descendants have independent source facts.
                // Read one level together, then restore depth-first provider order.
                let tasks = level
                    .iter()
                    .map(|(_, (path, _))| {
                        let summary = provider_summary_query(db, path)?;
                        let declarations =
                            GraphModuleDeclarationsQuery(module_declarations_query(db, path)?);
                        Ok(move |db: QueryDb<LoaderContext>| {
                            Ok((db.get(summary)?, db.get(declarations)?))
                        })
                    })
                    .collect::<QueryResult<Vec<_>>>()?;
                let facts = db.map_tasks(tasks)?;
                let mut next = Vec::new();
                for ((order, (path, module_path)), (summary, declarations)) in
                    level.into_iter().zip(facts)
                {
                    sources.insert(path.as_str().to_owned());
                    identities.insert(path.identity());
                    if summary.has_providers() {
                        modules.push((
                            order.clone(),
                            TraitProviderModule {
                                path: module_path.clone(),
                                summary,
                            },
                        ));
                    }
                    let start = next.len();
                    for (child_index, declaration) in
                        declarations.declarations.iter().enumerate().rev()
                    {
                        let child_path = nia_imports::declared_child_source_path_for_with_symbols(
                            &db.context().symbols,
                            &path,
                            &module_path,
                            declaration.name,
                        );
                        if visited.insert(child_path.identity()) {
                            let mut child_order = order.clone();
                            child_order.push(child_index);
                            next.push((
                                child_order,
                                (child_path, module_path.child(declaration.name)),
                            ));
                        }
                    }
                    next[start..].reverse();
                }
                level = next;
            }
        }
        modules.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        Ok(TraitProviderModules {
            providers: modules.into_iter().map(|(_, module)| module).collect(),
            sources,
            identities,
        })
    }
}

fn should_eager_add_declarations(context: &LoaderContext, node: &ModuleNode) -> bool {
    node.process_declared_children
        || (node.module_path.is_package_root()
            && context
                .package_roots_with_used_paths
                .contains(&node.module_path.package))
}

fn should_process_used_module_paths(context: &LoaderContext, node: &ModuleNode) -> bool {
    node.process_used_paths
        || (node.module_path.is_package_root()
            && context
                .package_roots_with_used_paths
                .contains(&node.module_path.package))
}

fn add_used_module_path(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(start) = used_path_start(graph, current_module, path) else {
        return Ok(());
    };
    if let Some(package) = path.activates_package_facade() {
        activate_package_facade(db, graph, current_module, package, fact_memo)?;
    }
    let Some(module_id) = add_visible_declared_module_path(
        graph,
        current_module,
        start,
        path.segments(),
        path.processing(),
        fact_memo,
    )?
    else {
        return Ok(());
    };
    if path.include_declared_children() {
        add_declared_module_children(db, graph, module_id, fact_memo)?;
    }
    Ok(())
}

fn activate_package_facade(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    current_module: nia_imports::ModuleId,
    package: SymbolId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(package) = graph
        .root_module_for_name(current_module, package)
        .and_then(|root| graph.get(root))
        .map(|node| node.module_path.package)
    else {
        return Ok(());
    };
    if graph.package_facade_active(&package) {
        return Ok(());
    }
    let Some(root) = graph.mark_package_facade_active(&package) else {
        return Ok(());
    };
    let Some(node) = graph.get(root).cloned() else {
        return Ok(());
    };
    let declarations = fact_memo.module_declarations(&node.path)?;
    mount_module_packages(db, graph, &node, &declarations.package_roots)?;
    for path in ordered_used_module_paths(&declarations.used_module_paths) {
        add_used_module_path(db, graph, root, &path, fact_memo)?;
    }
    Ok(())
}

pub(crate) fn used_path_start(
    graph: &ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
) -> Option<nia_imports::ModuleId> {
    match path {
        UsedModulePath::Package { package, .. } => {
            graph.root_module_for_name(current_module, *package)
        }
        UsedModulePath::Root { .. } => graph.current_package_root(current_module),
        UsedModulePath::ParentRelative { .. } => {
            graph.get(current_module).and_then(|node| node.parent)
        }
        UsedModulePath::Local { .. } => Some(current_module),
    }
}

pub(crate) fn mark_process_used_paths_and_process(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    if !graph.mark_process_used_paths(module_id) {
        return Ok(());
    }
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(());
    };
    let declarations = fact_memo.module_declarations(&node.path)?;
    mount_module_packages(db, graph, &node, &declarations.package_roots)?;
    for path in ordered_used_module_paths(&declarations.used_module_paths) {
        add_used_module_path(db, graph, module_id, &path, fact_memo)?;
    }
    Ok(())
}

fn ordered_used_module_paths(paths: &[UsedModulePath]) -> Vec<UsedModulePath> {
    let mut ordered = paths.to_vec();
    ordered.sort_unstable_by_key(|path| match path.processing() {
        UsedModulePathProcessing::Never | UsedModulePathProcessing::Always => 0_u8,
        UsedModulePathProcessing::IfSelectedItem => 1,
        UsedModulePathProcessing::IfImportHasEffects => 2,
        UsedModulePathProcessing::IfProvidesTraitMethod { .. } => 3,
    });
    ordered
}

pub(crate) fn add_visible_declared_module_path(
    graph: &mut ModuleGraph,
    accessing_module: nia_imports::ModuleId,
    start: nia_imports::ModuleId,
    segments: &[SymbolId],
    processing: UsedModulePathProcessing,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<Option<nia_imports::ModuleId>> {
    add_visible_declared_module_path_following(
        graph,
        accessing_module,
        start,
        segments,
        processing,
        &mut Vec::new(),
        fact_memo,
    )
}

/// Re-export facades whose source path is being followed, innermost last.
///
/// A `pub using` source can name the re-exported item itself (`pub using x;`
/// or a wildcard), and facades can re-export each other. Following a facade
/// name that is already in progress cannot discover a new module, so the
/// traversal stops there and leaves the unresolved name to public-surface
/// diagnostics.
pub(crate) type ReexportStack = Vec<(nia_imports::ModuleId, SymbolId)>;

/// The processing a re-export source is followed with. A lookup that loads
/// only what it needs, or nothing, keeps that criterion through the
/// re-export, so passing through a facade never loads a module the lookup
/// would not load directly. A lookup that selects the item follows the
/// source's own processing.
fn reexport_source_processing(
    processing: &UsedModulePathProcessing,
) -> Option<UsedModulePathProcessing> {
    match processing {
        UsedModulePathProcessing::Never
        | UsedModulePathProcessing::IfImportHasEffects
        | UsedModulePathProcessing::IfProvidesTraitMethod { .. } => Some(processing.clone()),
        UsedModulePathProcessing::Always | UsedModulePathProcessing::IfSelectedItem => None,
    }
}

pub(crate) fn add_visible_declared_module_path_following(
    graph: &mut ModuleGraph,
    accessing_module: nia_imports::ModuleId,
    start: nia_imports::ModuleId,
    segments: &[SymbolId],
    processing: UsedModulePathProcessing,
    reexports: &mut ReexportStack,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<Option<nia_imports::ModuleId>> {
    let db = fact_memo.db();
    let mut current = start;
    if processing == UsedModulePathProcessing::Always && segments.is_empty() {
        mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
    }
    if segments.is_empty() {
        match processing {
            UsedModulePathProcessing::IfSelectedItem => {
                mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
            }
            UsedModulePathProcessing::IfImportHasEffects
                if module_has_import_effects(graph, current, fact_memo)? =>
            {
                mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
            }
            _ => {}
        }
    }
    if segments.is_empty() {
        process_provider_request(graph, accessing_module, current, &processing, fact_memo)?;
    }
    for (index, segment) in segments.iter().enumerate() {
        let is_terminal = index + 1 == segments.len();
        let process_segment_used_paths =
            processing == UsedModulePathProcessing::Always && is_terminal;
        let Some(next) = add_visible_declared_module_child_if_present(
            db,
            graph,
            accessing_module,
            current,
            segment,
            process_segment_used_paths,
            fact_memo,
        )?
        else {
            let reexport_facade = current;
            let source_processing = reexport_source_processing(&processing);
            let Some(reexport_source) = add_public_reexport_source_module(
                graph,
                current,
                segment,
                source_processing,
                reexports,
                fact_memo,
            )?
            else {
                match processing {
                    UsedModulePathProcessing::Always => {
                        mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
                    }
                    UsedModulePathProcessing::IfSelectedItem => {
                        mark_semantic_used_paths_and_process(db, graph, current, fact_memo)?;
                    }
                    _ => {}
                }
                return Ok(Some(current));
            };
            if processing == UsedModulePathProcessing::Always && !is_terminal {
                mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
            }
            process_reexport_provider_request(
                graph,
                accessing_module,
                reexport_facade,
                segment,
                &processing,
                fact_memo,
            )?;
            current = reexport_source;
            if matches!(
                processing,
                UsedModulePathProcessing::Always | UsedModulePathProcessing::IfSelectedItem
            ) && is_terminal
            {
                mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
            }
            if is_terminal {
                process_provider_request(graph, accessing_module, current, &processing, fact_memo)?;
            }
            continue;
        };
        // Modules, values, and types are separate namespaces, so a child
        // module does not hide a value or type of the same name that this
        // module re-exports. A path's last segment may name either; load the
        // re-export's source too, or the public surface silently lacks it.
        if is_terminal {
            let source_processing = reexport_source_processing(&processing);
            if let Some(reexport_source) = add_public_reexport_source_module(
                graph,
                current,
                segment,
                source_processing,
                reexports,
                fact_memo,
            )? && matches!(
                processing,
                UsedModulePathProcessing::Always | UsedModulePathProcessing::IfSelectedItem
            ) {
                mark_process_used_paths_and_process(db, graph, reexport_source, fact_memo)?;
            }
        }
        current = next;
        if processing.is_provider_demand() {
            process_provider_request(graph, accessing_module, current, &processing, fact_memo)?;
        }
        if processing == UsedModulePathProcessing::IfSelectedItem
            && is_terminal
            && module_defines_extensions(graph, current, fact_memo)?
        {
            mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
        }
        if processing == UsedModulePathProcessing::IfImportHasEffects
            && is_terminal
            && module_has_import_effects(graph, current, fact_memo)?
        {
            mark_process_used_paths_and_process(db, graph, current, fact_memo)?;
        }
        if is_terminal && !processing.is_provider_demand() {
            process_provider_request(graph, accessing_module, current, &processing, fact_memo)?;
        }
    }
    Ok(Some(current))
}

fn add_declared_module_children(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(());
    };
    let declarations = fact_memo.module_declarations(&node.path)?;
    for declaration in declarations.declarations.iter().cloned() {
        add_declared_module_child(db, graph, module_id, declaration, fact_memo)?;
    }
    Ok(())
}

pub(crate) fn add_visible_declared_module_child_if_present(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    accessing_module: nia_imports::ModuleId,
    module_id: nia_imports::ModuleId,
    name: &SymbolId,
    process_used_paths: bool,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<Option<nia_imports::ModuleId>> {
    if let Some(existing) = graph
        .get(module_id)
        .and_then(|node| node.children.get(name).copied())
    {
        if process_used_paths {
            mark_process_used_paths_and_process(db, graph, existing, fact_memo)?;
        }
        return Ok(Some(existing));
    }
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(None);
    };
    let declarations = fact_memo.module_declarations(&node.path)?;
    let Some(declaration) = declarations
        .declarations
        .iter()
        .find(|declaration| {
            declaration.name == *name
                && module_declaration_visibility_allows(
                    declaration.visibility,
                    graph,
                    module_id,
                    accessing_module,
                )
        })
        .cloned()
    else {
        return Ok(None);
    };
    add_declared_module_child_with_processing(
        db,
        graph,
        module_id,
        declaration,
        process_used_paths,
        false,
        fact_memo,
    )
    .map(Some)
}

fn add_declared_module_child(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    declaration: ResolvedModuleDeclaration,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<nia_imports::ModuleId> {
    add_declared_module_child_with_processing(
        db,
        graph,
        module_id,
        declaration,
        true,
        true,
        fact_memo,
    )
}

fn add_declared_module_child_with_processing(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    declaration: ResolvedModuleDeclaration,
    process_used_paths: bool,
    process_declared_children: bool,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<nia_imports::ModuleId> {
    if let Some(existing) = graph
        .get(module_id)
        .and_then(|node| node.children.get(&declaration.name).copied())
    {
        if process_used_paths {
            mark_process_used_paths_and_process(db, graph, existing, fact_memo)?;
        }
        if process_declared_children {
            graph.mark_process_declared_children(existing);
        }
        return Ok(existing);
    }
    Ok(graph.intern_declared_child_with_processing(
        module_id,
        &declaration.name,
        declaration.visibility,
        declaration.span,
        process_used_paths,
        process_declared_children,
    )?)
}

/// Loads the std modules that declare `traits`, builtin traits that a
/// module implements, as `using std::builtin::Trait` would. An
/// implementation of a builtin trait is checked against its declaration,
/// and a builtin trait is visible by name in every module, so naming one
/// loads nothing by itself.
fn add_builtin_declarations(
    graph: &mut ModuleGraph,
    traits: &[SymbolId],
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(std_root) = graph.std_package_root() else {
        return Ok(());
    };
    for name in traits {
        add_visible_declared_module_path(
            graph,
            std_root,
            std_root,
            &[nia_symbol::known::BUILTIN, *name],
            UsedModulePathProcessing::IfSelectedItem,
            fact_memo,
        )?;
    }
    Ok(())
}

/// Makes the program's root std's package root too when the program is std,
/// as when std itself is checked. Without it nothing is std: the builtin
/// traits std declares go unloaded and undeclared, and a `std::` path from a
/// module of the program would mount a second copy of the tree.
///
/// std is mounted under its toolchain identity and the entry under the path
/// it was named by, so the two are compared as files.
fn bind_entry_as_std(db: &QueryDb<LoaderContext>, graph: &mut ModuleGraph) {
    let Some(std_path) = db.context().module_map.std_path() else {
        return;
    };
    let entry = graph.entry();
    if graph
        .get(entry)
        .is_some_and(|node| node.path.as_str() == std_path.as_str())
    {
        graph.bind_package_root(nia_symbol::known::STD, entry);
    }
}

fn inject_entry_runtime(
    db: &QueryDb<LoaderContext>,
    graph: &mut ModuleGraph,
) -> nia_ice::IceResult<()> {
    match &db.context().runtime {
        RuntimeSpec::Bare => {}
        RuntimeSpec::Source(runtime) => {
            let runtime_root_path = runtime_package_root_path(runtime);
            let runtime_root = graph.intern_runtime_package_root(runtime_root_path)?;
            graph.mark_process_declared_children(runtime_root);
            graph.mark_executable_root_subtree(runtime_root);
        }
    }
    Ok(())
}

#[cfg(test)]
mod provider_catalog_tests {
    use super::*;

    #[test]
    fn owner_combinations_reuse_catalogs_and_refresh_edited_packages() {
        let first = (
            SourcePath::new("catalog/first.nia"),
            ModulePath::root("first"),
        );
        let second = (
            SourcePath::new("catalog/second.nia"),
            ModulePath::root("second"),
        );
        let loader =
            crate::LoaderDatabase::new_for_test(crate::tests::test_request(first.0.as_str()));
        let provider = "extend i32 { pub fun sample(&self) i32 { 1 } }";
        for (path, _) in [&first, &second] {
            loader
                .set_source_path(path.clone(), provider)
                .expect("supply provider");
        }
        let catalog =
            |roots| trait_provider_catalogs(&loader.db, roots).expect("provider catalogs");
        let first_only = catalog(vec![first.clone()]);
        let combined = catalog(vec![first.clone(), second.clone()]);
        assert_eq!(combined.len(), 2);
        assert!(Arc::ptr_eq(&first_only[0], &combined[0]));
        assert_eq!(combined[1].providers.len(), 1);

        loader
            .set_source_path(second.0.clone(), "")
            .expect("remove the second provider");
        let refreshed = catalog(vec![first, second]);
        assert!(Arc::ptr_eq(&first_only[0], &refreshed[0]));
        assert!(refreshed[1].providers.is_empty());
    }

    #[test]
    fn overlapping_owner_packages_keep_the_first_declared_provider_route() {
        let root = SourcePath::new("catalog/root.nia");
        let first = ModulePath::root("first");
        let second = ModulePath::root("second");
        let loader = crate::LoaderDatabase::new_for_test(crate::tests::test_request(root.as_str()));
        let child = nia_imports::declared_child_source_path_for_with_symbols(
            &loader.db.context().symbols,
            &root,
            &first,
            loader
                .db
                .context()
                .symbols
                .intern("provider")
                .expect("intern provider name"),
        );
        loader
            .set_source_path(root.clone(), "pub module provider;")
            .expect("supply package root");
        loader
            .set_source_path(child, "extend i32 { pub fun sample(&self) i32 { 1 } }")
            .expect("supply provider source");
        let result = trait_provider_catalogs(
            &loader.db,
            vec![(root.clone(), first.clone()), (root, second)],
        )
        .expect("provider catalogs");

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].providers.len(), 1);
        assert_eq!(result[0].providers[0].path.package, first.package);
    }
}
