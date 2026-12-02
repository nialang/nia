use crate::LoaderContext;
use crate::facade_facts::ModuleFacadeFacts;
use crate::graph::ModuleGraphQuery;
use crate::provider_facts::ProviderDemandsQuery;
use crate::used_paths::{ModuleDeclarations, UsedModulePath, collect_used_modules};
use nia_diagnostic::{Diagnostic, codes};
use nia_imports::{
    StableModuleKey, resolve_module_declarations_from_active_item_tree_with_symbols,
};
use nia_item_tree::{ActiveModuleItemTree, ModuleItemTree};
use nia_loader_contract::{
    ActiveModuleItemTreeFactKind, FrontendCacheNamespace, FrontendFacadeFactsCacheKey,
    FrontendModuleDependenciesCacheKey, FrontendProviderSummaryCacheKey,
    FrontendPublicSurfaceFactsCacheKey, FrontendSourceCacheKey, ItemSignatureFingerprint,
    LoadedModule, LoadedProgram, ProgramDiagnostic, ProgramDiagnosticBundles, RuntimeSpec,
    SourceContentFingerprint, UsingImportFact, frontend_module_map_fingerprint,
    item_signature_fingerprint, source_content_fingerprint,
};
use nia_provider_summary::ProviderSummary;
use nia_query::{
    FingerprintDomain, QueryDb, QueryError, QueryFingerprint, QueryFingerprintBuilder,
    QueryFingerprintPolicy, QueryKey, QueryResult, QueryRetirement,
};
use nia_source::{SourceFile, SourceId, SourcePath, SourceRevision, SourceVersion};
use nia_target_config::prune_item_tree;
use std::sync::Arc;

const SOURCE_STATUS_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.loader.source-status");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LoadedProgramQuery;

impl QueryKey<LoaderContext> for LoadedProgramQuery {
    type Value = LoadedProgramValue;

    fn name() -> &'static str {
        "loaded_program"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let mut modules = Vec::new();
        for node in graph.semantic.modules() {
            if matches!(
                *db.get(SourceStatusQuery(node.source_id))?,
                SourceStatus::Present(_)
            ) {
                modules.push(db.get(LoadedModuleQuery(node.source_id))?.as_ref().clone());
            }
        }
        let diagnostics = db.get(LoadDiagnosticsQuery)?;
        let provider_fact_revision = db.get(ProviderDemandsQuery)?.revision();
        Ok(LoadedProgramValue {
            graph: graph.semantic.clone(),
            provider_fact_revision,
            symbols: db.context().symbols.clone(),
            target: db.context().target,
            cpu_features: db.context().cpu_features,
            profile: db.context().profile,
            compilation_mode: db.context().compilation_mode,
            runtime: db.context().runtime.clone(),
            toolchain_identity: db.context().toolchain_identity,
            modules,
            diagnostics: diagnostics.as_ref().clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoadedProgramValue {
    pub(crate) graph: nia_imports::ModuleGraphSnapshot,
    pub(crate) provider_fact_revision: nia_loader_contract::ProviderFactRevision,
    pub(crate) symbols: nia_symbol_table::SymbolTable,
    pub(crate) target: nia_target::TargetConfig,
    pub(crate) cpu_features: nia_target::CpuFeatures,
    pub(crate) profile: nia_target_config::BuildProfile,
    pub(crate) compilation_mode: nia_target_config::CompilationMode,
    pub(crate) runtime: RuntimeSpec,
    pub(crate) toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    pub(crate) modules: Vec<LoadedModule>,
    pub(crate) diagnostics: ProgramDiagnosticBundles,
}

impl LoadedProgramValue {
    pub(crate) fn to_program(&self) -> LoadedProgram {
        LoadedProgram {
            graph: self.graph.clone(),
            provider_fact_revision: self.provider_fact_revision,
            symbols: self.symbols.clone(),
            target: self.target,
            cpu_features: self.cpu_features,
            profile: self.profile,
            compilation_mode: self.compilation_mode,
            runtime: self.runtime.clone(),
            toolchain_identity: self.toolchain_identity,
            modules: self.modules.clone(),
            diagnostics: self.diagnostics.to_diagnostics(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LoadDiagnosticsQuery;

impl QueryKey<LoaderContext> for LoadDiagnosticsQuery {
    type Value = ProgramDiagnosticBundles;

    fn name() -> &'static str {
        "load_diagnostics"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let mut diagnostics = graph.diagnostics.clone();
        for node in graph.semantic.modules() {
            let parsed = db.get(parsed_module_query(db, &node.path)?)?;
            let declarations = db.get(module_declarations_query(db, &node.path)?)?;
            let parse_diagnostics = ProgramDiagnosticBundles::from_diagnostics_in(
                db.context().diagnostic_store.clone(),
                parsed
                    .semantic
                    .parse_errors
                    .iter()
                    .map(|error| ProgramDiagnostic {
                        path: node.path.clone(),
                        diagnostic: error.to_diagnostic(),
                    })
                    .collect(),
            )?;
            diagnostics = diagnostics.append(&parse_diagnostics)?;
            if let Some(error) = &parsed.read_error {
                let unreadable = ProgramDiagnosticBundles::from_diagnostics_in(
                    db.context().diagnostic_store.clone(),
                    vec![unreadable_module_diagnostic(
                        &graph.semantic,
                        node,
                        error,
                        &db.context().symbols,
                    )],
                )?;
                diagnostics = diagnostics.append(&unreadable)?;
            }
            let prune_diagnostics = ProgramDiagnosticBundles::from_source_bundle(
                db.context().diagnostic_store.clone(),
                node.path.clone(),
                parsed.prune_diagnostics.clone(),
            )?;
            diagnostics = diagnostics.append(&prune_diagnostics)?;
            for bundle in declarations.diagnostics.iter() {
                let declaration_diagnostics = ProgramDiagnosticBundles::from_source_bundle(
                    db.context().diagnostic_store.clone(),
                    node.path.clone(),
                    bundle.clone(),
                )?;
                diagnostics = diagnostics.append(&declaration_diagnostics)?;
            }
        }
        Ok(diagnostics)
    }
}

/// Reports an unreadable module source at the declaration that required it.
///
/// The entry file has no declaring module, so its report names the path alone.
fn unreadable_module_diagnostic(
    graph: &nia_imports::ModuleGraph,
    node: &nia_imports::ModuleNode,
    error: &str,
    symbols: &nia_symbol_table::SymbolTable,
) -> ProgramDiagnostic {
    let path = node.path.as_str();
    let declaration = node
        .parent
        .and_then(|parent| graph.get(parent))
        .and_then(|parent| {
            parent
                .declarations
                .iter()
                .find(|declaration| declaration.target == node.id)
                .map(|declaration| (parent, declaration))
        });
    let Some((parent, declaration)) = declaration else {
        return ProgramDiagnostic {
            path: node.path.clone(),
            diagnostic: Diagnostic::user_error(
                codes::LOAD,
                format!("failed to read `{path}`: {error}"),
            )
            .debug("path", path)
            .finish(),
        };
    };
    let name = nia_symbol::symbol_text_or_unresolved(symbols, declaration.name);
    ProgramDiagnostic {
        path: parent.path.clone(),
        diagnostic: Diagnostic::user_error(
            codes::LOAD,
            format!("module `{name}` has no readable source file"),
        )
        .primary(declaration.span, format!("this declaration loads `{path}`"))
        .note(format!("failed to read `{path}`: {error}"))
        .help(format!(
            "create `{path}`, or remove the `module {name};` declaration"
        ))
        .finish(),
    }
}

/// Explicit imports an entry-package module never references.
///
/// Library packages are exempt: their imports may exist only for re-export or
/// provider discovery by consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleUsingImportsFactQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for ModuleUsingImportsFactQuery {
    type Value = Vec<UsingImportFact>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_module_using_imports_fact"
    }

    fn description(&self) -> String {
        format!("loader_module_using_imports_fact({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let path = db
            .context()
            .sources
            .path_for_id(self.0)
            .ok_or_else(|| db.invalid_input(self, format!("unknown source id {:?}", self.0)))?;
        let graph = db.get(ModuleGraphQuery)?;
        let Some(node) = graph
            .semantic
            .module_id_for_source_identity(&path.identity())
            .and_then(|module_id| graph.semantic.get(module_id))
        else {
            return Err(
                db.invalid_input(self, format!("missing module id for `{}`", path.as_str()))
            );
        };
        if !node.module_path.is_program_tree() {
            return Ok(Vec::new());
        }
        let declarations = db.get(module_declarations_query(db, &node.path)?)?;
        Ok(using_imports(
            &graph.semantic,
            node.id,
            &declarations.semantic,
        ))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

fn using_imports(
    graph: &nia_imports::ModuleGraph,
    module_id: nia_imports::ModuleId,
    declarations: &ModuleDeclarations,
) -> Vec<UsingImportFact> {
    declarations
        .explicit_imports
        .iter()
        .map(|import| UsingImportFact {
            name: import.alias,
            name_span: import.name_span,
            referenced: declarations.used_import_aliases.contains(&import.alias),
            module: import_target_module(graph, module_id, &import.path),
            demand_providers: graph
                .get(module_id)
                .map(|module| {
                    module
                        .import_provider_dependencies
                        .iter()
                        .filter(|(name, _)| *name == import.alias)
                        .map(|(_, provider)| *provider)
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// The module an import path names, if it names a module.
fn import_target_module(
    graph: &nia_imports::ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
) -> Option<nia_imports::ModuleId> {
    let mut current = match path {
        UsedModulePath::Package { package, .. } => {
            graph.root_module_for_name(current_module, *package)
        }
        UsedModulePath::Root { .. } => graph.current_package_root(current_module),
        UsedModulePath::ParentRelative { .. } => {
            graph.get(current_module).and_then(|node| node.parent)
        }
        UsedModulePath::Local { .. } => Some(current_module),
    }?;
    for segment in path.segments() {
        current = graph.get(current)?.children.get(segment).copied()?;
    }
    Some(current)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LoadedModuleQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for LoadedModuleQuery {
    type Value = LoadedModule;

    fn name() -> &'static str {
        "loaded_module"
    }

    fn description(&self) -> String {
        format!("loaded_module({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let path = db
            .context()
            .sources
            .path_for_id(self.0)
            .ok_or_else(|| db.invalid_input(self, format!("unknown source id {:?}", self.0)))?;
        let graph = db.get(ModuleGraphQuery)?;
        let id = graph
            .semantic
            .module_id_for_source_identity(&path.identity())
            .ok_or_else(|| {
                db.invalid_input(self, format!("missing module id for `{}`", path.as_str()))
            })?;
        let parsed = db.get(parsed_module_query_for_id(db, self.0)?)?;
        let source = db.get(SourceTextQuery(self.0))?;
        let provider_summary = db.get(ProviderSummaryQuery(self.0))?;
        let using_imports = db.get(ModuleUsingImportsFactQuery(self.0))?;
        Ok(LoadedModule {
            id,
            path: path.as_ref().clone(),
            source_identity: path.identity(),
            source_version: parsed.semantic.source_version,
            source_text: source
                .file
                .as_ref()
                .map(|file| file.text.clone())
                .unwrap_or_else(|| Arc::<str>::from("")),
            item_tree: parsed.semantic.item_tree.clone(),
            active_item_tree: parsed.semantic.active_item_tree.clone(),
            provider_summary: provider_summary.as_ref().clone(),
            origins: parsed.semantic.origins.clone(),
            parse_errors: parsed.semantic.parse_errors.clone(),
            using_imports: using_imports.as_ref().clone(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ParsedModuleQuery(pub(crate) SourceVersion);

pub(crate) fn extension_function_names(
    db: &QueryDb<LoaderContext>,
    source: SourceId,
) -> QueryResult<Vec<nia_symbol::SymbolId>> {
    let version = source_version(db, source)?;
    // Names can cross loader sessions. The lowered tree's node handles stay
    // with the source revision and node store that created them.
    let parsed = source_parsed_module(db, version)?;
    Ok(parsed.semantic.active_item_tree.extension_function_names())
}

impl QueryKey<LoaderContext> for ParsedModuleQuery {
    type Value = ParsedModuleValue;

    fn name() -> &'static str {
        "parsed_module"
    }

    fn description(&self) -> String {
        format!("parsed_module({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let source = db.get(SourceTextQuery(self.0.id))?;
        let parse = db.get(SyntaxModuleQuery(self.0))?;
        let nia_parser::LoweredModule {
            module: raw_module,
            errors: parse_errors,
            origins,
        } = nia_parser::lower_module(
            &parse,
            &db.context().node_store,
            db.context().symbols.clone(),
        );
        let item_tree = ModuleItemTree::from_owned_module(raw_module);
        let context = db.context();
        let prune_result =
            prune_item_tree(&item_tree, &context.conditions(), Some(&context.symbols));
        Ok(ParsedModuleValue {
            semantic: ParsedModule {
                source_version: self.0,
                item_tree,
                active_item_tree: prune_result.active_item_tree,
                origins,
                parse_errors,
            },
            prune_diagnostics: db
                .context()
                .diagnostic_store
                .bundle(prune_result.diagnostics)?,
            read_error: source.read_error.clone(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SyntaxModuleQuery(pub(crate) SourceVersion);

impl QueryKey<LoaderContext> for SyntaxModuleQuery {
    type Value = nia_syntax::Parse;

    const PROVIDER: nia_query::QueryProviderPolicy =
        nia_query::QueryProviderPolicy::KeyExecuteOrPublished;

    fn name() -> &'static str {
        "syntax_module"
    }

    fn description(&self) -> String {
        format!("syntax_module({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let source = db.get(SourceTextQuery(self.0.id))?;
        let file = source.file.as_ref().filter(|file| file.version() == self.0);
        if let Some(file) = file
            && let Some(parse) = db.context().frontend_snapshot.syntax(file)
        {
            return Ok(parse.for_source_version(self.0));
        }
        let text = file.map_or("", |file| file.text.as_ref());
        nia_syntax::parse(text, Some(self.0)).map_err(|error| {
            db.invalid_input(self, format!("failed to build grammar tree: {error:?}"))
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedModule {
    pub(crate) source_version: SourceVersion,
    pub(crate) item_tree: ModuleItemTree,
    pub(crate) active_item_tree: ActiveModuleItemTree,
    pub(crate) origins: nia_node_id::NodeOriginTable,
    pub(crate) parse_errors: Vec<nia_syntax::ParseError>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedModuleValue {
    pub(crate) semantic: ParsedModule,
    pub(crate) prune_diagnostics: nia_diagnostic::DiagnosticBundle,
    pub(crate) read_error: Option<Arc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleItemTreeFactQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for ModuleItemTreeFactQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_module_item_tree_fact"
    }

    fn description(&self) -> String {
        format!("loader_module_item_tree_fact({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(parsed_module_query_for_id(db, self.0)?)?
            .semantic
            .item_tree
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ActiveModuleItemTreeFactQuery(
    pub(crate) SourceId,
    pub(crate) ActiveModuleItemTreeFactKind,
);

impl QueryKey<LoaderContext> for ActiveModuleItemTreeFactQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_active_module_item_tree_fact"
    }

    fn description(&self) -> String {
        format!(
            "loader_active_module_item_tree_fact({:?}, {:?})",
            self.0, self.1
        )
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let tree = &db
            .get(parsed_module_query_for_id(db, self.0)?)?
            .semantic
            .active_item_tree;
        Ok(match self.1 {
            ActiveModuleItemTreeFactKind::Signature(set) => tree.signature_items(set),
            ActiveModuleItemTreeFactKind::ConstSignature => tree.const_signature_items(),
            ActiveModuleItemTreeFactKind::Full => tree.clone(),
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleOriginsFactQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for ModuleOriginsFactQuery {
    type Value = nia_node_id::NodeOriginTable;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_module_origins_fact"
    }

    fn description(&self) -> String {
        format!("loader_module_origins_fact({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(parsed_module_query_for_id(db, self.0)?)?
            .semantic
            .origins
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleParseErrorsFactQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for ModuleParseErrorsFactQuery {
    type Value = Vec<nia_syntax::ParseError>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_module_parse_errors_fact"
    }

    fn description(&self) -> String {
        format!("loader_module_parse_errors_fact({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(parsed_module_query_for_id(db, self.0)?)?
            .semantic
            .parse_errors
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SourceTextQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for SourceTextQuery {
    type Value = SourceText;

    fn name() -> &'static str {
        "source_text"
    }

    fn description(&self) -> String {
        format!("source_text({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let path = db
            .context()
            .sources
            .path_for_id(self.0)
            .ok_or_else(|| db.invalid_input(self, format!("unknown source id {:?}", self.0)))?;
        Ok(match db.context().sources.read_source(&path) {
            Ok(file) => SourceText {
                file: Some(file),
                read_error: None,
            },
            Err(err) => SourceText {
                file: None,
                read_error: Some(Arc::from(err.to_string())),
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SourceText {
    pub(crate) file: Option<SourceFile>,
    /// Why the source could not be read. The load report owns the diagnostic
    /// because only the module graph knows which declaration required it.
    pub(crate) read_error: Option<Arc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceStatus {
    Missing,
    Present(SourceVersion),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SourceStatusQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for SourceStatusQuery {
    type Value = SourceStatus;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "source_status"
    }

    fn description(&self) -> String {
        format!("source_status({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(SourceTextQuery(self.0))?
            .file
            .as_ref()
            .map_or(SourceStatus::Missing, |file| {
                SourceStatus::Present(file.version())
            }))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        let mut builder = QueryFingerprintBuilder::new(SOURCE_STATUS_DOMAIN);
        builder.write_u64(u64::from(self.0.store_index()));
        builder.write_u64(u64::from(self.0.local_index()));
        match value {
            SourceStatus::Missing => builder.write_u8(0),
            SourceStatus::Present(version) => {
                builder.write_u8(1);
                builder.write_u64(version.revision.0);
            }
        }
        Some(builder.finish())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleDeclarationsQuery(pub(crate) SourceId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PublicSurfaceModuleFactsQuery(SourceVersion);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SourceModuleIdQuery(nia_source::SourceIdentity);

impl QueryKey<LoaderContext> for SourceModuleIdQuery {
    type Value = Option<nia_imports::ModuleId>;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "source_module_id"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleGraphQuery)?
            .semantic
            .module_id_for_source_identity(&self.0))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<LoaderContext> for ModuleDeclarationsQuery {
    type Value = ModuleDeclarationsValue;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_declarations"
    }

    fn description(&self) -> String {
        format!("module_declarations({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let version = source_version(db, self.0)?;
        if let Some(cached) = db
            .context()
            .module_declarations_reuse
            .lock()
            .remove(&self.0)
            .filter(|cached| cached.version == version)
        {
            return Ok(ModuleDeclarationsValue {
                semantic: cached.semantic,
                diagnostics: Arc::from([]),
                readable: true,
            });
        }
        if db.context().frontend_snapshot.reuses_module_map_facts()
            && let Some(declarations) =
                borrowed_source_fact(db, version, |facts| &facts.declarations)?
        {
            return Ok((*declarations).clone());
        }
        let cache_input = frontend_cache_input(db, version)?;
        let module_map = cache_input
            .as_ref()
            .map(|_| frontend_module_map_fingerprint(&db.context().module_map));
        let cached = cache_input
            .as_ref()
            .zip(module_map)
            .and_then(|(input, module_map)| {
                let cache = db.context().frontend_cache.as_ref()?;
                let key = FrontendModuleDependenciesCacheKey::new(
                    input.namespace,
                    &input.module,
                    input.source,
                    module_map,
                );
                match cache
                    .load_module_dependencies(
                        key,
                        input.namespace,
                        &input.module,
                        crate::frontend_cache::ModuleDependenciesSource::new(
                            input.source,
                            input.source_len,
                        ),
                        module_map,
                        &db.context().symbols,
                    )
                    .ok()?
                {
                    crate::frontend_cache::ModuleDependenciesCacheLookup::Hit(declarations) => {
                        Some(declarations)
                    }
                    crate::frontend_cache::ModuleDependenciesCacheLookup::NotFound
                    | crate::frontend_cache::ModuleDependenciesCacheLookup::Corrupt => None,
                }
            });
        if let Some(cached) = &cached
            && !db.context().verify_frontend_cache
        {
            return Ok(ModuleDeclarationsValue {
                semantic: cached.clone(),
                diagnostics: Arc::from([]),
                readable: true,
            });
        }

        let parsed = match source_parsed_module_snapshot(db, version)? {
            Some(parsed)
                if parsed.read_error.is_none()
                    && parsed.semantic.parse_errors.is_empty()
                    && parsed.prune_diagnostics.is_empty()
                    && db.get(SourceTextQuery(version.id))?.read_error.is_none() =>
            {
                parsed
            }
            _ => db.get(ParsedModuleQuery(version))?,
        };
        let mut declaration_diagnostics = Vec::new();
        let (declarations, used_modules) = if parsed.read_error.is_none()
            && (parsed.semantic.parse_errors.is_empty() || db.context().recover_declarations)
            && parsed.prune_diagnostics.is_empty()
        {
            let declarations = resolve_module_declarations_from_active_item_tree_with_symbols(
                &mut declaration_diagnostics,
                &parsed.semantic.active_item_tree,
                &db.context().symbols,
            );
            let source =
                db.context().sources.path_for_id(self.0).ok_or_else(|| {
                    QueryError::internal("module dependency query lost its source")
                })?;
            let module_map = db.context().module_map.for_source(&source);
            let used_modules = collect_used_modules(&parsed.semantic.active_item_tree, &module_map);
            (declarations, used_modules)
        } else {
            (
                Vec::new(),
                crate::used_paths::UsedModuleCollection {
                    package_roots: Vec::new(),
                    used_module_paths: Vec::new(),
                    explicit_imports: Vec::new(),
                    used_aliases: Vec::new(),
                },
            )
        };
        let declaration_diagnostics = db
            .context()
            .diagnostic_store
            .bundle(declaration_diagnostics)?;
        let mut diagnostic_bundles = Vec::new();
        if !declaration_diagnostics.is_empty() {
            diagnostic_bundles.push(declaration_diagnostics);
        }
        let fresh = ModuleDeclarationsValue {
            semantic: ModuleDeclarations {
                declarations,
                package_roots: used_modules.package_roots,
                used_module_paths: used_modules.used_module_paths,
                explicit_imports: used_modules.explicit_imports,
                used_import_aliases: used_modules.used_aliases,
            },
            diagnostics: diagnostic_bundles.into(),
            readable: parsed.read_error.is_none(),
        };
        if let Some((input, module_map)) = cache_input.zip(module_map)
            && parsed.read_error.is_none()
            && parsed.semantic.parse_errors.is_empty()
            && parsed.prune_diagnostics.is_empty()
            && fresh.diagnostics.is_empty()
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendModuleDependenciesCacheKey::new(
                input.namespace,
                &input.module,
                input.source,
                module_map,
            );
            if cached
                .as_ref()
                .is_some_and(|cached| cached != &fresh.semantic)
            {
                cache.remove_module_dependencies(key);
            }
            let _ = cache.publish_module_dependencies(
                input.namespace,
                &input.module,
                crate::frontend_cache::ModuleDependenciesSource::new(
                    input.source,
                    input.source_len,
                ),
                module_map,
                &fresh.semantic,
                &db.context().symbols,
            );
        }
        Ok(fresh)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModuleDeclarationsValue {
    pub(crate) semantic: ModuleDeclarations,
    pub(crate) diagnostics: Arc<[nia_diagnostic::DiagnosticBundle]>,
    pub(crate) readable: bool,
}

impl QueryKey<LoaderContext> for PublicSurfaceModuleFactsQuery {
    type Value = nia_defs::PublicSurfaceModuleFacts;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "loader_public_surface_module_facts"
    }

    fn description(&self) -> String {
        format!("loader_public_surface_module_facts({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let cache_input = frontend_cache_input(db, self.0)?;
        let cached = cache_input.as_ref().and_then(|input| {
            let cache = db.context().frontend_cache.as_ref()?;
            let key = FrontendPublicSurfaceFactsCacheKey::new(
                input.namespace,
                &input.module,
                input.source,
            );
            match cache
                .load_public_surface_facts(
                    key,
                    input.namespace,
                    &input.module,
                    crate::frontend_cache::PublicSurfaceFactsSource::new(
                        input.source,
                        input.source_len,
                    ),
                    &db.context().symbols,
                )
                .ok()?
            {
                crate::frontend_cache::PublicSurfaceFactsCacheLookup::Hit(facts) => Some(facts),
                crate::frontend_cache::PublicSurfaceFactsCacheLookup::NotFound
                | crate::frontend_cache::PublicSurfaceFactsCacheLookup::Corrupt => None,
            }
        });
        if let Some(cached) = &cached
            && !db.context().verify_frontend_cache
        {
            return Ok(cached.clone());
        }

        let source = db.get(SourceTextQuery(self.0.id))?;
        let source_identity = source
            .file
            .as_ref()
            .filter(|file| file.version() == self.0)
            .map(|file| file.path.identity())
            .ok_or_else(|| db.invalid_input(self, format!("missing source for {:?}", self.0)))?;
        let module_id = db
            .get(SourceModuleIdQuery(source_identity))?
            .ok_or_else(|| {
                db.invalid_input(
                    self,
                    format!("source {:?} is outside the module graph", self.0),
                )
            })?;
        let defs = public_surface_definitions(db, self.0.id, module_id)?;
        let fresh = nia_defs::PublicSurfaceModuleFacts::from_defs(&defs);
        let parsed = db.get(ParsedModuleQuery(self.0))?;
        if let Some(input) = cache_input
            && parsed.read_error.is_none()
            && parsed.semantic.parse_errors.is_empty()
            && parsed.prune_diagnostics.is_empty()
            && defs.diagnostics.is_empty()
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendPublicSurfaceFactsCacheKey::new(
                input.namespace,
                &input.module,
                input.source,
            );
            if cached.as_ref().is_some_and(|cached| cached != &fresh) {
                cache.remove_public_surface_facts(key);
            }
            let _ = cache.publish_public_surface_facts(
                input.namespace,
                &input.module,
                crate::frontend_cache::PublicSurfaceFactsSource::new(
                    input.source,
                    input.source_len,
                ),
                &fresh,
                &db.context().symbols,
            );
        }
        Ok(fresh)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ProviderSummaryQuery(pub(crate) SourceId);

fn borrowed_source_fact<T>(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
    fact: impl FnOnce(&crate::frontend_snapshot::SourceFacts) -> &Option<std::sync::Weak<T>>,
) -> QueryResult<Option<Arc<T>>> {
    let snapshot = &db.context().frontend_snapshot;
    if !snapshot.has_facts() {
        return Ok(None);
    }
    let source = db.get(SourceTextQuery(version.id))?;
    Ok(source
        .file
        .as_ref()
        .filter(|file| file.version() == version)
        .and_then(|file| snapshot.matching_facts(file))
        .and_then(|facts| fact(facts).as_ref()?.upgrade()))
}

fn borrowed_retained_source_fact<T>(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
    fact: impl FnOnce(&crate::frontend_snapshot::SourceFacts) -> Option<&Arc<T>>,
) -> QueryResult<Option<Arc<T>>> {
    let snapshot = &db.context().frontend_snapshot;
    if !snapshot.has_facts() {
        return Ok(None);
    }
    let source = db.get(SourceTextQuery(version.id))?;
    Ok(source
        .file
        .as_ref()
        .filter(|file| file.version() == version)
        .and_then(|file| snapshot.matching_facts(file))
        .and_then(fact)
        .map(Arc::clone))
}

fn source_parsed_module_snapshot(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
) -> QueryResult<Option<Arc<ParsedModuleValue>>> {
    borrowed_source_fact(db, version, |facts| &facts.parsed)
}

fn source_parsed_module(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
) -> QueryResult<Arc<ParsedModuleValue>> {
    match source_parsed_module_snapshot(db, version)? {
        Some(parsed) => Ok(parsed),
        None => db.get(ParsedModuleQuery(version)),
    }
}

struct FrontendCacheInput {
    namespace: FrontendCacheNamespace,
    module: StableModuleKey,
    source: SourceContentFingerprint,
    source_len: usize,
    source_key: FrontendSourceCacheKey,
}

fn frontend_cache_input(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
) -> QueryResult<Option<FrontendCacheInput>> {
    if db.context().frontend_cache.is_none() {
        return Ok(None);
    }
    let source = db.get(SourceTextQuery(version.id))?;
    Ok(source
        .file
        .as_ref()
        .filter(|file| file.version() == version)
        .map(|file| {
            let namespace = db.context().frontend_cache_namespace();
            let module = StableModuleKey::from_source_identity(file.path.identity());
            let source = source_content_fingerprint(&file.text);
            let source_len = file.text.len();
            let source_key = FrontendSourceCacheKey::new(namespace, &module, source);
            FrontendCacheInput {
                namespace,
                module,
                source,
                source_len,
                source_key,
            }
        }))
}

fn cached_item_signature(
    db: &QueryDb<LoaderContext>,
    input: Option<&FrontendCacheInput>,
) -> Option<ItemSignatureFingerprint> {
    let input = input?;
    let cache = db.context().frontend_cache.as_ref()?;
    match cache
        .load_dependency_manifest(
            input.source_key,
            input.namespace,
            &input.module,
            input.source,
        )
        .ok()?
    {
        crate::frontend_cache::DependencyManifestCacheLookup::Hit(item_signature) => {
            Some(item_signature)
        }
        crate::frontend_cache::DependencyManifestCacheLookup::NotFound
        | crate::frontend_cache::DependencyManifestCacheLookup::Corrupt => None,
    }
}

fn fresh_item_signature(
    db: &QueryDb<LoaderContext>,
    version: SourceVersion,
    input: Option<&FrontendCacheInput>,
    cached: Option<ItemSignatureFingerprint>,
) -> QueryResult<(Arc<ParsedModuleValue>, Option<ItemSignatureFingerprint>)> {
    let parsed = source_parsed_module(db, version)?;
    let Some(input) = input else {
        return Ok((parsed, None));
    };
    let parse = db.get(SyntaxModuleQuery(version))?;
    let item_signature =
        item_signature_fingerprint(parse.tree.source(), &parsed.semantic.item_tree);
    if let Some(cache) = &db.context().frontend_cache
        && cached != Some(item_signature)
    {
        if cached.is_some() {
            cache.remove_dependency_manifest(input.source_key);
        }
        let _ = cache.publish_dependency_manifest(
            input.source_key,
            input.namespace,
            &input.module,
            input.source,
            item_signature,
        );
    }
    Ok((parsed, Some(item_signature)))
}

impl QueryKey<LoaderContext> for ProviderSummaryQuery {
    type Value = ProviderSummary;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "provider_summary"
    }

    fn description(&self) -> String {
        format!("provider_summary({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let version = source_version(db, self.0)?;
        if let Some(summary) =
            borrowed_retained_source_fact(db, version, |facts| facts.providers.as_ref())?
        {
            return Ok((*summary).clone());
        }
        let cache_input = frontend_cache_input(db, version)?;
        if cache_input.is_none() && db.get(SourceTextQuery(self.0))?.file.is_none() {
            return Ok(ProviderSummary::default());
        }
        let cached_item_signature = cached_item_signature(db, cache_input.as_ref());
        let cached =
            cache_input
                .as_ref()
                .zip(cached_item_signature)
                .and_then(|(input, item_signature)| {
                    let cache = db.context().frontend_cache.as_ref()?;
                    let key = FrontendProviderSummaryCacheKey::new(
                        input.namespace,
                        &input.module,
                        item_signature,
                    );
                    match cache
                        .load_provider_summary(
                            key,
                            input.namespace,
                            &input.module,
                            item_signature,
                            &db.context().symbols,
                        )
                        .ok()?
                    {
                        crate::frontend_cache::ProviderSummaryCacheLookup::Hit(summary) => {
                            Some(summary)
                        }
                        crate::frontend_cache::ProviderSummaryCacheLookup::NotFound
                        | crate::frontend_cache::ProviderSummaryCacheLookup::Corrupt => None,
                    }
                });
        if let Some(cached) = &cached
            && !db.context().verify_frontend_cache
        {
            return Ok(cached.clone());
        }

        if cache_input.is_none() {
            let syntax = db.get(SyntaxModuleQuery(version))?;
            // Provider summaries only describe top-level extensions. Leave
            // lowering to the consumers that need the module's other facts.
            if !syntax.tree.green_root().child_nodes().any(|item| {
                item.kind() == &nia_syntax::SyntaxKind::Item
                    && item.child(&nia_syntax::SyntaxKind::ExtendDecl).is_some()
            }) {
                return Ok(ProviderSummary::default());
            }
        }

        let (parsed, item_signature) =
            fresh_item_signature(db, version, cache_input.as_ref(), cached_item_signature)?;
        let mut cached_for_item_signature = None;
        if let Some((input, item_signature)) = cache_input.as_ref().zip(item_signature)
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendProviderSummaryCacheKey::new(
                input.namespace,
                &input.module,
                item_signature,
            );
            cached_for_item_signature = match cache.load_provider_summary(
                key,
                input.namespace,
                &input.module,
                item_signature,
                &db.context().symbols,
            ) {
                Ok(crate::frontend_cache::ProviderSummaryCacheLookup::Hit(summary)) => {
                    Some(summary)
                }
                Ok(crate::frontend_cache::ProviderSummaryCacheLookup::NotFound)
                | Ok(crate::frontend_cache::ProviderSummaryCacheLookup::Corrupt)
                | Err(_) => None,
            };
            if let Some(cached) = &cached_for_item_signature
                && !db.context().verify_frontend_cache
            {
                return Ok(cached.clone());
            }
        }

        let fresh = ProviderSummary::from_active_item_tree(&parsed.semantic.active_item_tree);
        if let Some((input, item_signature)) = cache_input.zip(item_signature)
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendProviderSummaryCacheKey::new(
                input.namespace,
                &input.module,
                item_signature,
            );
            if cached_for_item_signature
                .as_ref()
                .is_some_and(|cached| cached != &fresh)
            {
                cache.remove_provider_summary(key);
            }
            let _ = cache.publish_provider_summary(
                key,
                input.namespace,
                &input.module,
                item_signature,
                &fresh,
                &db.context().symbols,
            );
        }
        Ok(fresh)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleFacadeFactsQuery(pub(crate) SourceId);

impl QueryKey<LoaderContext> for ModuleFacadeFactsQuery {
    type Value = ModuleFacadeFacts;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_facade_facts"
    }

    fn description(&self) -> String {
        format!("module_facade_facts({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        let version = source_version(db, self.0)?;
        if db.context().frontend_snapshot.reuses_module_map_facts()
            && let Some(facade) = borrowed_source_fact(db, version, |facts| &facts.facade)?
        {
            return Ok((*facade).clone());
        }
        let cache_input = frontend_cache_input(db, version)?;
        if cache_input.is_none() && db.get(SourceTextQuery(self.0))?.file.is_none() {
            return Ok(ModuleFacadeFacts::default());
        }
        let cached_item_signature = cached_item_signature(db, cache_input.as_ref());
        let module_map = cache_input
            .as_ref()
            .map(|_| frontend_module_map_fingerprint(&db.context().module_map));
        let cached = cache_input
            .as_ref()
            .zip(cached_item_signature)
            .zip(module_map)
            .and_then(|((input, item_signature), module_map)| {
                let cache = db.context().frontend_cache.as_ref()?;
                let key = FrontendFacadeFactsCacheKey::new(
                    input.namespace,
                    &input.module,
                    item_signature,
                    module_map,
                );
                match cache
                    .load_facade_facts(
                        key,
                        input.namespace,
                        &input.module,
                        item_signature,
                        module_map,
                        &db.context().symbols,
                    )
                    .ok()?
                {
                    crate::frontend_cache::FacadeFactsCacheLookup::Hit(facts) => Some(facts),
                    crate::frontend_cache::FacadeFactsCacheLookup::NotFound
                    | crate::frontend_cache::FacadeFactsCacheLookup::Corrupt => None,
                }
            });
        if let Some(cached) = &cached
            && !db.context().verify_frontend_cache
        {
            return Ok(cached.clone());
        }

        let (parsed, item_signature) =
            fresh_item_signature(db, version, cache_input.as_ref(), cached_item_signature)?;
        let mut cached_for_item_signature = None;
        if let (Some(input), Some(item_signature), Some(module_map)) =
            (&cache_input, item_signature, module_map)
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendFacadeFactsCacheKey::new(
                input.namespace,
                &input.module,
                item_signature,
                module_map,
            );
            cached_for_item_signature = match cache.load_facade_facts(
                key,
                input.namespace,
                &input.module,
                item_signature,
                module_map,
                &db.context().symbols,
            ) {
                Ok(crate::frontend_cache::FacadeFactsCacheLookup::Hit(facts)) => Some(facts),
                Ok(crate::frontend_cache::FacadeFactsCacheLookup::NotFound)
                | Ok(crate::frontend_cache::FacadeFactsCacheLookup::Corrupt)
                | Err(_) => None,
            };
            if let Some(cached) = &cached_for_item_signature
                && !db.context().verify_frontend_cache
            {
                return Ok(cached.clone());
            }
        }

        let source = db
            .context()
            .sources
            .path_for_id(self.0)
            .ok_or_else(|| QueryError::internal("module facade query lost its source"))?;
        let visible_module_map = db.context().module_map.for_source(&source);
        let fresh = ModuleFacadeFacts::from_active_item_tree(
            &parsed.semantic.active_item_tree,
            &visible_module_map,
        );
        if let (Some(input), Some(item_signature), Some(module_map)) =
            (cache_input, item_signature, module_map)
            && let Some(cache) = &db.context().frontend_cache
        {
            let key = FrontendFacadeFactsCacheKey::new(
                input.namespace,
                &input.module,
                item_signature,
                module_map,
            );
            if cached_for_item_signature
                .as_ref()
                .is_some_and(|cached| cached != &fresh)
            {
                cache.remove_facade_facts(key);
            }
            let _ = cache.publish_facade_facts(
                input.namespace,
                &input.module,
                item_signature,
                module_map,
                &fresh,
                &db.context().symbols,
            );
        }
        Ok(fresh)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

pub(crate) fn parsed_module_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> QueryResult<ParsedModuleQuery> {
    let source_id = db
        .context()
        .sources
        .id_for_path(path)
        .map_err(|error| QueryError::internal(error.to_string()))?;
    parsed_module_query_for_id(db, source_id)
}

pub(crate) fn module_declarations_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> QueryResult<ModuleDeclarationsQuery> {
    let source_id = db
        .context()
        .sources
        .id_for_path(path)
        .map_err(|error| QueryError::internal(error.to_string()))?;
    Ok(ModuleDeclarationsQuery(source_id))
}

pub(crate) fn public_surface_module_facts_query(
    db: &QueryDb<LoaderContext>,
    source_id: SourceId,
) -> QueryResult<PublicSurfaceModuleFactsQuery> {
    Ok(PublicSurfaceModuleFactsQuery(source_version(
        db, source_id,
    )?))
}

pub(crate) fn public_surface_definitions(
    db: &QueryDb<LoaderContext>,
    source: SourceId,
    module: nia_ids::ModuleId,
) -> QueryResult<nia_defs::DefCollection> {
    let tree = db.get(ActiveModuleItemTreeFactQuery(
        source,
        ActiveModuleItemTreeFactKind::Full,
    ))?;
    Ok(
        nia_defs::collect_module_defs_from_active_item_tree_with_node_store_and_symbols(
            module,
            &tree,
            &db.context().node_store,
            &db.context().symbols,
        )?,
    )
}

pub(crate) fn provider_summary_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> QueryResult<ProviderSummaryQuery> {
    let source_id = db
        .context()
        .sources
        .id_for_path(path)
        .map_err(|error| QueryError::internal(error.to_string()))?;
    Ok(ProviderSummaryQuery(source_id))
}

pub(crate) fn module_facade_facts_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> QueryResult<ModuleFacadeFactsQuery> {
    let source_id = db
        .context()
        .sources
        .id_for_path(path)
        .map_err(|error| QueryError::internal(error.to_string()))?;
    Ok(ModuleFacadeFactsQuery(source_id))
}

pub(crate) fn retire_source_revision_queries(
    retirement: &QueryRetirement<'_, LoaderContext>,
    version: SourceVersion,
) -> QueryResult<()> {
    retirement.retire(&ParsedModuleQuery(version))?;
    retirement.retire(&SyntaxModuleQuery(version))?;
    retirement.retire(&PublicSurfaceModuleFactsQuery(version))?;
    Ok(())
}

fn parsed_module_query_for_id(
    db: &QueryDb<LoaderContext>,
    source_id: SourceId,
) -> QueryResult<ParsedModuleQuery> {
    Ok(ParsedModuleQuery(source_version(db, source_id)?))
}

fn source_version(db: &QueryDb<LoaderContext>, source_id: SourceId) -> QueryResult<SourceVersion> {
    Ok(match *db.get(SourceStatusQuery(source_id))? {
        SourceStatus::Present(version) => version,
        SourceStatus::Missing => SourceVersion {
            id: source_id,
            revision: SourceRevision::INITIAL,
        },
    })
}
