use super::*;
use crate::provider_facts::{ProviderDemandsQuery, ProviderFactStore};
use crate::queries::{
    ActiveModuleItemTreeFactQuery, LoadedModuleQuery, ModuleDeclarationsQuery,
    ModuleFacadeFactsQuery, ModuleItemTreeFactQuery, ModuleOriginsFactQuery,
    ModuleParseErrorsFactQuery, ParsedModuleQuery, ProviderSummaryQuery,
    PublicSurfaceModuleFactsQuery, SourceStatus, SourceStatusQuery, SourceTextQuery,
    SyntaxModuleQuery, module_declarations_query as fallible_module_declarations_query,
    module_facade_facts_query as fallible_module_facade_facts_query,
    parsed_module_query as fallible_parsed_module_query,
    provider_summary_query as fallible_provider_summary_query,
    public_surface_module_facts_query as fallible_public_surface_module_facts_query,
};
use nia_compiler_query::{
    CompileRequest, CompilerDatabase, FrontendCacheNamespace, FrontendFacadeFactsCacheKey,
    FrontendModuleDependenciesCacheKey, FrontendProviderSummaryCacheKey,
    FrontendPublicSurfaceFactsCacheKey, FrontendSourceCacheKey, ItemSignatureFingerprint,
    ProviderDemand, ProviderGraphUpdate, RuntimeSpec, SourceContentFingerprint,
    has_error_diagnostics, item_signature_fingerprint, source_content_fingerprint,
};
use nia_imports::{ModuleGraph, ModuleNode, StableModuleKey, Visibility};
use nia_item_tree::{ItemTreeNodeKind, ModuleItemTree};
use nia_loader_contract::{
    FrontendModuleRootNamesFingerprint, frontend_module_root_names_fingerprint,
};
use nia_source::SourceId;
use nia_symbol::{SymbolId, stable_hash};
use nia_symbol_table::SymbolTable;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

trait QueryDbTestExt<C> {
    fn expect_get<K>(&self, key: K) -> Arc<K::Value>
    where
        K: nia_query::QueryKey<C>;
}

impl<C> QueryDbTestExt<C> for QueryDb<C> {
    fn expect_get<K>(&self, key: K) -> Arc<K::Value>
    where
        K: nia_query::QueryKey<C>,
    {
        self.get(key).expect("test query must succeed")
    }
}

pub(super) fn test_toolchain_layout() -> Arc<nia_toolchain::ToolchainLayout> {
    static LAYOUT: OnceLock<Arc<nia_toolchain::ToolchainLayout>> = OnceLock::new();
    Arc::clone(LAYOUT.get_or_init(|| {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("nia-loader-query lives under crates/");
        Arc::new(
            nia_toolchain::ToolchainLayout::resolve(
                nia_toolchain::ToolchainLayoutRequest::explicit(
                    std::env::current_exe().expect("test executable path"),
                    workspace_root.join("lib"),
                ),
            )
            .expect("development toolchain layout"),
        )
    }))
}

fn load_program(entry_path: impl Into<String>) -> LoadedProgram {
    super::load_program(entry_path, test_toolchain_layout())
        .expect("test program load must succeed")
}

fn load_program_with_map(entry_path: impl Into<String>, module_map: ModuleMap) -> LoadedProgram {
    super::load_program_with_map(entry_path, module_map, test_toolchain_layout())
        .expect("test program load must succeed")
}

fn load_program_with_map_and_runtime(
    entry_path: impl Into<String>,
    module_map: ModuleMap,
    runtime: RuntimeSpec,
) -> LoadedProgram {
    super::load_program_with_map_and_runtime(
        entry_path,
        module_map,
        runtime,
        test_toolchain_layout(),
    )
    .expect("test program load must succeed")
}

fn test_freestanding_runtime() -> RuntimeSpec {
    let toolchain = test_toolchain_layout();
    RuntimeSpec::freestanding(&toolchain, toolchain.artifact_target())
        .expect("host freestanding runtime")
}

fn parsed_module_query(db: &QueryDb<LoaderContext>, path: &SourcePath) -> ParsedModuleQuery {
    fallible_parsed_module_query(db, path).expect("test source path must be registered")
}

fn module_declarations_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> ModuleDeclarationsQuery {
    fallible_module_declarations_query(db, path).expect("test source path must be registered")
}

fn public_surface_module_facts_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> PublicSurfaceModuleFactsQuery {
    let source_id = db.context().sources.id_for_path(path).unwrap();
    fallible_public_surface_module_facts_query(db, source_id)
        .expect("test source revision must be available")
}

#[test]
fn graph_growth_preserves_unchanged_public_declarations() {
    let root = temp_dir("stable_public_declarations");
    let main = root.join("main.nia");
    let keep = root.join("keep.nia");
    write(&keep, "pub fun value() i32 { 1 }");
    write(&root.join("extra.nia"), "pub struct Extra {}");
    let original = "module keep; fun main() i32 { keep::value() }";
    write(&main, original);
    let loader = LoaderDatabase::new_for_test(test_request(main.to_string_lossy()));
    let compiler = CompilerDatabase::new(CompileRequest::new(loader.clone())).unwrap();
    let keep_id = loader
        .module_graph()
        .unwrap()
        .module_id_for_path(&keep.to_string_lossy())
        .unwrap();
    let analyze = || {
        compiler
            .update(CompileRequest::new(loader.clone()))
            .unwrap();
        compiler.analyze_entry_program().unwrap()
    };
    let executions = |trace: nia_query::QueryTrace, description: String| {
        trace
            .queries
            .iter()
            .find(|query| query.frame.description.as_ref() == description)
            .expect("queried public declarations")
            .stats
            .executions
    };
    assert!(!has_error_diagnostics(&analyze().diagnostics));
    let checked = || {
        executions(
            compiler.query_trace().unwrap(),
            format!("public_surface_module_facts({keep_id:?})"),
        )
    };
    let version = loader.module_source_version(keep_id).unwrap().unwrap();
    let loaded = || {
        executions(
            loader.query_trace().unwrap(),
            format!("loader_public_surface_module_facts({version:?})"),
        )
    };
    let before = (checked(), loaded());
    loader
        .set_source(main.to_string_lossy(), format!("module extra; {original}"))
        .unwrap();
    assert!(!has_error_diagnostics(&analyze().diagnostics));
    assert_eq!((checked(), loaded()), before);
    loader
        .set_source(keep.to_string_lossy(), "fun value() i32 { 1 }")
        .unwrap();
    assert!(has_error_diagnostics(&analyze().diagnostics));
    assert!(checked() > before.0);
}

fn provider_summary_query(db: &QueryDb<LoaderContext>, path: &SourcePath) -> ProviderSummaryQuery {
    fallible_provider_summary_query(db, path).expect("test source path must be registered")
}

fn module_facade_facts_query(
    db: &QueryDb<LoaderContext>,
    path: &SourcePath,
) -> ModuleFacadeFactsQuery {
    fallible_module_facade_facts_query(db, path).expect("test source path must be registered")
}

fn sym(text: &str) -> SymbolId {
    SymbolId::from_stable_hash(stable_hash(text))
}

fn symbols_for(texts: &[&str]) -> SymbolTable {
    let symbols = SymbolTable::new();
    for text in texts {
        symbols.intern(text).expect("test symbols must not collide");
    }
    symbols
}

#[path = "tests/facade_orchestration.rs"]
mod facade_orchestration;
#[path = "tests/facade_persistence.rs"]
mod facade_persistence;
#[path = "tests/freestanding_runtime.rs"]
mod freestanding_runtime;
#[path = "tests/loader_query_boundaries.rs"]
mod loader_query_boundaries;
#[path = "tests/loader_query_contracts.rs"]
mod loader_query_contracts;
#[path = "tests/module_dependency_roundtrip.rs"]
mod module_dependency_roundtrip;
#[path = "tests/module_dependency_verification.rs"]
mod module_dependency_verification;
#[path = "tests/module_discovery.rs"]
mod module_discovery;
#[path = "tests/module_map_loading.rs"]
mod module_map_loading;
#[path = "tests/package_provider_loading.rs"]
mod package_provider_loading;
#[path = "tests/persistent_module_dependencies.rs"]
mod persistent_module_dependencies;
#[path = "tests/persistent_semantic_products.rs"]
mod persistent_semantic_products;
#[path = "tests/provider_demand_plan.rs"]
mod provider_demand_plan;
#[path = "tests/provider_graph_transitions.rs"]
mod provider_graph_transitions;
#[path = "tests/provider_summary_persistence.rs"]
mod provider_summary_persistence;
#[path = "tests/provider_summary_revisions.rs"]
mod provider_summary_revisions;
#[path = "tests/public_surface_persistence.rs"]
mod public_surface_persistence;
#[path = "tests/public_surface_roundtrip.rs"]
mod public_surface_roundtrip;
#[path = "tests/query_key_contracts.rs"]
mod query_key_contracts;
#[path = "tests/query_observability.rs"]
mod query_observability;
#[path = "tests/revision_invalidation.rs"]
mod revision_invalidation;
#[path = "tests/source_resolution.rs"]
mod source_resolution;
#[path = "tests/std_facade_reexports.rs"]
mod std_facade_reexports;
#[path = "tests/std_import_usage.rs"]
mod std_import_usage;
#[path = "tests/std_provider_loading.rs"]
mod std_provider_loading;
#[path = "tests/std_reexport_resolution.rs"]
mod std_reexport_resolution;
fn test_loader_context(
    entry_path: SourcePath,
    module_map: ModuleMap,
    sources: SourceDatabase,
) -> LoaderContext {
    let module_graph_session =
        ModuleGraphSession::new(sources.source_table()).expect("create module graph session");
    let namespace = FrontendCacheNamespace::for_inputs(
        &TargetConfig::host().expect("tests run on a maintained host"),
        nia_target::CpuFeatures::baseline(
            TargetConfig::host().expect("tests run on a maintained host"),
        ),
        RuntimeSpec::Bare,
        BuildProfile::Debug,
        CompilationMode::Normal,
        test_toolchain_layout().identity().cache_fingerprint(),
    );
    LoaderContext {
        entry_path: entry_path.clone(),
        module_map: effective_module_map(
            module_map,
            &entry_path,
            &RuntimeSpec::Bare,
            Some(test_toolchain_layout().as_ref()),
        ),
        provider_demand_owner: nia_loader_contract::ProviderDemandOwner::new()
            .expect("test provider demand owner"),
        sources,
        module_graph_session,
        source_grammar_revision: Mutex::new(0),
        module_declarations_reuse: Mutex::new(HashMap::new()),
        frontend_snapshot: SourceFrontendSnapshot::default(),
        node_store: nia_node_id::NodeStore::new(),
        diagnostic_store: Arc::new(
            nia_diagnostic::DiagnosticStore::new().expect("create diagnostic store"),
        ),
        symbols: SymbolTable::new(),
        target: TargetConfig::host().expect("tests run on a maintained host"),
        cpu_features: nia_target::CpuFeatures::baseline(
            TargetConfig::host().expect("tests run on a maintained host"),
        ),
        profile: nia_target_config::BuildProfile::Debug,
        compilation_mode: nia_target_config::CompilationMode::Normal,
        runtime: RuntimeSpec::Bare,
        toolchain_identity: test_toolchain_layout().identity().cache_fingerprint(),
        // The same inputs as the fields above, as a loader derives it.
        frontend_cache_namespace: namespace,
        source_facts_cache_namespace: namespace,
        package_roots_with_used_paths: HashSet::new(),
        package_root_used_paths: false,
        recover_declarations: false,
        provider_facts: ProviderFactStore::default(),
        frontend_cache: None,
        verify_frontend_cache: false,
        provider_demand_plan_key: None,
        provider_demand_plan_candidate: parking_lot::Mutex::new(None),
    }
}

fn registered_query_db(context: LoaderContext) -> QueryDb<LoaderContext> {
    QueryDb::new_registered(
        context,
        crate::loader_query_registry().expect("create loader query registry"),
    )
    .expect("create registered loader query database")
}

fn query_executions(trace: &nia_query::QueryTrace, name: &str) -> usize {
    trace
        .queries
        .iter()
        .filter(|query| query.frame.name == name)
        .map(|query| query.stats.executions)
        .sum()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SemanticFieldParentKind {
    Declaration,
    FunctionSignature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SemanticFieldParent(SourceId, SemanticFieldParentKind);

impl nia_query::QueryKey<LoaderContext> for SemanticFieldParent {
    type Value = usize;

    const FINGERPRINT: nia_query::QueryFingerprintPolicy =
        nia_query::QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "semantic_field_parent"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> nia_query::QueryResult<Self::Value> {
        Ok(match self.1 {
            SemanticFieldParentKind::Declaration => {
                db.expect_get(ModuleItemTreeFactQuery(self.0)).items.len()
            }
            SemanticFieldParentKind::FunctionSignature => db
                .get(ActiveModuleItemTreeFactQuery(
                    self.0,
                    nia_compiler_query::ActiveModuleItemTreeFactKind::Signature(
                        nia_item_tree::SignatureItemSet::Functions,
                    ),
                ))?
                .items
                .len(),
        })
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<nia_query::QueryFingerprint> {
        let mut builder = nia_query::QueryFingerprintBuilder::new(
            nia_query::FingerprintDomain::new("nia.loader.test.semantic-field-parent"),
        );
        builder.write_u64(*value as u64);
        Some(builder.finish())
    }
}

fn assert_no_error_diagnostics(program: &nia_compiler_query::LoadedProgram) {
    assert!(
        !has_error_diagnostics(&program.diagnostics),
        "{:?}",
        program.diagnostics
    );
}

fn temp_dir(name: &str) -> nia_test_support::TestDir {
    nia_test_support::test_dir(&format!("loader-query-{name}"))
}

#[test]
fn loader_query_fixture_owner_reclaims_its_tree() {
    let root = temp_dir("owner-reclaims-tree");
    let path = root.join("generated/oversized-fixture.bin");
    fs::create_dir_all(path.parent().expect("fixture parent")).expect("create fixture parent");
    fs::write(&path, vec![0x5a; 1024 * 1024]).expect("write generated fixture");
    let root_path = root.to_path_buf();

    drop(root);

    assert!(
        !root_path.exists(),
        "loader-query test scratch should be removed with its TestDir owner"
    );
}

fn provider_summary_database(
    main: &SourcePath,
    sources: &SourceDatabase,
    cache: Arc<crate::frontend_cache::PersistentFrontendCache>,
    verify: bool,
) -> QueryDb<LoaderContext> {
    frontend_cache_database(main, sources, ModuleMap::default(), cache, verify)
}

fn frontend_cache_database(
    main: &SourcePath,
    sources: &SourceDatabase,
    module_map: ModuleMap,
    cache: Arc<crate::frontend_cache::PersistentFrontendCache>,
    verify: bool,
) -> QueryDb<LoaderContext> {
    let mut context = test_loader_context(main.clone(), module_map, sources.clone());
    context.frontend_cache = Some(cache);
    context.verify_frontend_cache = verify;
    registered_query_db(context)
}

struct ProviderCacheIdentity {
    namespace: FrontendCacheNamespace,
    module: StableModuleKey,
    source: SourceContentFingerprint,
    source_key: FrontendSourceCacheKey,
    item_signature: ItemSignatureFingerprint,
    provider_key: FrontendProviderSummaryCacheKey,
}

struct FacadeCacheIdentity {
    namespace: FrontendCacheNamespace,
    module: StableModuleKey,
    source: SourceContentFingerprint,
    source_key: FrontendSourceCacheKey,
    item_signature: ItemSignatureFingerprint,
    module_map: FrontendModuleRootNamesFingerprint,
    facade_key: FrontendFacadeFactsCacheKey,
}

struct ModuleDependenciesCacheIdentity {
    namespace: FrontendCacheNamespace,
    module: StableModuleKey,
    source: SourceContentFingerprint,
    source_len: usize,
    module_map: FrontendModuleRootNamesFingerprint,
    key: FrontendModuleDependenciesCacheKey,
}

struct PublicSurfaceFactsCacheIdentity {
    namespace: FrontendCacheNamespace,
    module: StableModuleKey,
    source: SourceContentFingerprint,
    source_len: usize,
    key: FrontendPublicSurfaceFactsCacheKey,
}

fn provider_cache_identity(file: &SourceFile) -> ProviderCacheIdentity {
    let namespace = FrontendCacheNamespace::at_baseline_cpu(
        &TargetConfig::host().expect("tests run on a maintained host"),
        RuntimeSpec::Bare,
    );
    let module = StableModuleKey::from_source_identity(file.path.identity());
    let source = source_content_fingerprint(&file.text);
    let source_key = FrontendSourceCacheKey::new(namespace, &module, source);
    let parse = nia_syntax::parse(&file.text, Some(file.version())).expect("grammar tree");
    let lowered =
        nia_parser::lower_module(&parse, &nia_node_id::NodeStore::new(), SymbolTable::new());
    let item_tree = ModuleItemTree::from_module(&lowered.module);
    let item_signature = item_signature_fingerprint(&file.text, &item_tree);
    let provider_key = FrontendProviderSummaryCacheKey::new(namespace, &module, item_signature);
    ProviderCacheIdentity {
        namespace,
        module,
        source,
        source_key,
        item_signature,
        provider_key,
    }
}

fn facade_cache_identity(
    file: &SourceFile,
    entry_path: &SourcePath,
    module_map: &ModuleMap,
) -> FacadeCacheIdentity {
    let provider = provider_cache_identity(file);
    let effective_module_map = effective_module_map(
        module_map.clone(),
        entry_path,
        &RuntimeSpec::Bare,
        Some(test_toolchain_layout().as_ref()),
    );
    let module_map =
        frontend_module_root_names_fingerprint(&effective_module_map.source_root_names(&file.path));
    let facade_key = FrontendFacadeFactsCacheKey::new(
        provider.namespace,
        &provider.module,
        provider.item_signature,
        module_map,
    );
    FacadeCacheIdentity {
        namespace: provider.namespace,
        module: provider.module,
        source: provider.source,
        source_key: provider.source_key,
        item_signature: provider.item_signature,
        module_map,
        facade_key,
    }
}

fn module_dependencies_cache_identity(
    file: &SourceFile,
    entry_path: &SourcePath,
    module_map: &ModuleMap,
) -> ModuleDependenciesCacheIdentity {
    let namespace = FrontendCacheNamespace::at_baseline_cpu(
        &TargetConfig::host().expect("tests run on a maintained host"),
        RuntimeSpec::Bare,
    );
    let module = StableModuleKey::from_source_identity(file.path.identity());
    let source = source_content_fingerprint(&file.text);
    let source_len = file.text.len();
    let effective_module_map = effective_module_map(
        module_map.clone(),
        entry_path,
        &RuntimeSpec::Bare,
        Some(test_toolchain_layout().as_ref()),
    );
    let module_map =
        frontend_module_root_names_fingerprint(&effective_module_map.source_root_names(&file.path));
    let key = FrontendModuleDependenciesCacheKey::new(namespace, &module, source, module_map);
    ModuleDependenciesCacheIdentity {
        namespace,
        module,
        source,
        source_len,
        module_map,
        key,
    }
}

fn public_surface_facts_cache_identity(file: &SourceFile) -> PublicSurfaceFactsCacheIdentity {
    let namespace = FrontendCacheNamespace::at_baseline_cpu(
        &TargetConfig::host().expect("tests run on a maintained host"),
        RuntimeSpec::Bare,
    );
    let module = StableModuleKey::from_source_identity(file.path.identity());
    let source = source_content_fingerprint(&file.text);
    let source_len = file.text.len();
    let key = FrontendPublicSurfaceFactsCacheKey::new(namespace, &module, source);
    PublicSurfaceFactsCacheIdentity {
        namespace,
        module,
        source,
        source_len,
        key,
    }
}

fn write(path: &Path, source: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create source directory");
    }
    fs::write(path, source).expect("write source");
}

fn load_program_with_provider_demand(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    method_name: &str,
) -> LoadedProgram {
    loader_with_provider_demand(entry_path, module_map, target_type_name, method_name)
        .load_program()
        .expect("provider program load")
}

fn loader_with_provider_demand(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    method_name: &str,
) -> LoaderDatabase {
    let source_path = SourcePath::new(entry_path.to_string_lossy());
    let database = LoaderDatabase::new_for_test(
        LoadRequest::new(entry_path.to_string_lossy().into_owned())
            .with_module_map(module_map)
            .with_toolchain_layout(test_toolchain_layout()),
    );
    database
        .update_provider_demands([ProviderDemand {
            source_path,
            request: nia_compiler_query::ProviderRequest::Method {
                target_type_name: target_type_name.map(sym),
                target_package: nia_symbol::known::STD,
                target_module_segments: Vec::new(),
                method_name: Some(sym(method_name)),
            },
        }])
        .expect("provider graph update");
    database
}

fn load_program_with_trait_provider_demand(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    trait_name: &str,
    trait_type_argument_names: &[Option<&str>],
) -> LoadedProgram {
    load_program_with_trait_provider_demand_at_module(
        entry_path,
        module_map,
        target_type_name,
        trait_name,
        trait_type_argument_names,
        Vec::new(),
    )
}

pub(super) fn load_program_with_trait_provider_demand_at_module(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    trait_name: &str,
    trait_type_argument_names: &[Option<&str>],
    target_module_segments: Vec<SymbolId>,
) -> LoadedProgram {
    let target_package = module_map
        .entries()
        .next()
        .map(|(package, _)| package)
        .or(Some(nia_symbol::known::STD));
    load_program_with_trait_provider_demand_for_package_and_module(
        entry_path,
        module_map,
        target_type_name,
        target_package,
        trait_name,
        trait_type_argument_names,
        target_module_segments,
    )
}

fn load_program_with_trait_provider_demand_for_package(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    target_package: Option<SymbolId>,
    trait_name: &str,
    trait_type_argument_names: &[Option<&str>],
) -> LoadedProgram {
    load_program_with_trait_provider_demand_for_package_and_module(
        entry_path,
        module_map,
        target_type_name,
        target_package,
        trait_name,
        trait_type_argument_names,
        Vec::new(),
    )
}

fn load_program_with_trait_provider_demand_for_package_and_module(
    entry_path: &Path,
    module_map: ModuleMap,
    target_type_name: Option<&str>,
    target_package: Option<SymbolId>,
    trait_name: &str,
    trait_type_argument_names: &[Option<&str>],
    target_module_segments: Vec<SymbolId>,
) -> LoadedProgram {
    let source_path = SourcePath::new(entry_path.to_string_lossy());
    let database = LoaderDatabase::new_for_test(
        LoadRequest::new(entry_path.to_string_lossy().into_owned())
            .with_module_map(module_map)
            .with_toolchain_layout(test_toolchain_layout()),
    );
    let update = database
        .update_provider_demands([ProviderDemand {
            source_path,
            request: nia_compiler_query::ProviderRequest::TraitImpl {
                target_type_name: target_type_name.map(sym),
                target_package,
                target_module_segments,
                trait_name: sym(trait_name),
                trait_package: Some(nia_symbol::known::STD),
                trait_type_arguments: trait_type_argument_names
                    .iter()
                    .map(|name| nia_loader_contract::ProviderTypeArgument {
                        name: name.map(sym),
                        package: None,
                    })
                    .collect(),
            },
        }])
        .expect("provider graph update");
    let _ = update;
    database.load_program().expect("provider program load")
}

fn assert_module_loaded(program: &LoadedProgram, suffix: &str) {
    let suffix = nia_source::normalize_path(suffix);
    assert!(
        program
            .modules
            .iter()
            .any(|module| nia_source::normalize_path(module.path.as_str()).ends_with(&suffix)),
        "missing module {suffix}: {:?}",
        program
            .modules
            .iter()
            .map(|module| module.path.as_str())
            .collect::<Vec<_>>()
    );
}

fn normalized_test_path(path: impl AsRef<str>) -> String {
    nia_source::normalize_path(path.as_ref())
}

fn module_by_suffix<'a>(program: &'a LoadedProgram, suffix: &str) -> &'a ModuleNode {
    let suffix = nia_source::normalize_path(suffix);
    program
        .graph
        .modules()
        .find(|module| nia_source::normalize_path(module.path.as_str()).ends_with(&suffix))
        .unwrap_or_else(|| {
            panic!(
                "missing module {suffix}: {:?}",
                program
                    .modules
                    .iter()
                    .map(|module| module.path.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

fn assert_module_not_loaded(program: &LoadedProgram, suffix: &str) {
    let suffix = nia_source::normalize_path(suffix);
    assert!(
        !program
            .modules
            .iter()
            .any(|module| nia_source::normalize_path(module.path.as_str()).ends_with(&suffix)),
        "unexpected module {suffix}: {:?}",
        program
            .modules
            .iter()
            .map(|module| module.path.as_str())
            .collect::<Vec<_>>()
    );
}

/// A request whose conditional code targets Linux x86_64 on every host.
///
/// Requests without a toolchain must name their artifact target; loader tests
/// that do not exercise the toolchain use this fixed target.
pub(super) fn test_request(entry_path: impl Into<String>) -> LoadRequest {
    LoadRequest::new(entry_path)
        .with_target(TargetConfig::parse("x86_64-unknown-linux").expect("maintained target"))
}
