// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

struct TestLoaderContext {
    symbols: nia_symbol_table::SymbolTable,
    program: RwLock<LoadedProgram>,
    provider_facts: RwLock<crate::ProviderFactSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TestLoadedProgramQuery;

impl QueryKey<TestLoaderContext> for TestLoadedProgramQuery {
    type Value = LoadedProgram;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "test_loaded_program"
    }

    fn execute_result(&self, db: &QueryDb<TestLoaderContext>) -> QueryResult<Self::Value> {
        Ok(db.context().program.read().clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TestProviderFactsQuery;

impl QueryKey<TestLoaderContext> for TestProviderFactsQuery {
    type Value = crate::ProviderFactSnapshot;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "test_provider_facts"
    }

    fn execute_result(&self, db: &QueryDb<TestLoaderContext>) -> QueryResult<Self::Value> {
        Ok(db.context().provider_facts.read().clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TestLoaderFactKey {
    Graph,
    LoadedModuleSourceIdentities,
    ModulePath(ModuleId),
    ModuleSourceText(ModuleId),
    ModuleSourceVersion(ModuleId),
    ModuleProviderSummary(ModuleId),
    ModuleOrigins(ModuleId),
    ModuleParseErrors(ModuleId),
    ModuleUnusedImports(ModuleId),
    ModuleItemTree(ModuleId),
    ActiveModuleItemTree(ModuleId, ActiveModuleItemTreeFactKind),
    LoadDiagnostics,
    Target,
    Runtime,
}

#[derive(Debug, Clone, PartialEq)]
enum TestLoaderFactValue {
    Graph(ModuleGraphSnapshot),
    LoadedModuleSourceIdentities(Vec<SourceIdentity>),
    ModulePath(Option<SourcePath>),
    ModuleSourceText(Option<Arc<str>>),
    ModuleSourceVersion(Option<SourceVersion>),
    ModuleProviderSummary(Option<nia_provider_summary::ProviderSummary>),
    ModuleOrigins(Option<NodeOriginTable>),
    ModuleParseErrors(Option<Vec<ParseError>>),
    ModuleUnusedImports(Option<Vec<nia_loader_contract::UsingImportFact>>),
    ModuleItemTree(Option<ModuleItemTree>),
    ActiveModuleItemTree(Option<ActiveModuleItemTree>),
    LoadDiagnostics(Vec<ProgramDiagnostic>),
    Target(TargetConfig),
    Runtime(Box<RuntimeSpec>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TestLoaderFactQuery(TestLoaderFactKey);

impl QueryKey<TestLoaderContext> for TestLoaderFactQuery {
    type Value = TestLoaderFactValue;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "test_loader_fact"
    }

    fn execute_result(&self, db: &QueryDb<TestLoaderContext>) -> QueryResult<Self::Value> {
        let program = db.get(TestLoadedProgramQuery)?;
        let module = |module_id| program.modules.iter().find(|module| module.id == module_id);
        Ok(match self.0 {
            TestLoaderFactKey::Graph => Self::Value::Graph(program.graph.clone()),
            TestLoaderFactKey::LoadedModuleSourceIdentities => {
                Self::Value::LoadedModuleSourceIdentities(
                    program
                        .modules
                        .iter()
                        .map(|module| module.source_identity.clone())
                        .collect(),
                )
            }
            TestLoaderFactKey::ModulePath(module_id) => {
                Self::Value::ModulePath(module(module_id).map(|module| module.path.clone()))
            }
            TestLoaderFactKey::ModuleSourceText(module_id) => Self::Value::ModuleSourceText(
                module(module_id).map(|module| Arc::clone(&module.source_text)),
            ),
            TestLoaderFactKey::ModuleSourceVersion(module_id) => Self::Value::ModuleSourceVersion(
                module(module_id).map(|module| module.source_version),
            ),
            TestLoaderFactKey::ModuleProviderSummary(module_id) => {
                Self::Value::ModuleProviderSummary(
                    module(module_id).map(|module| module.provider_summary.clone()),
                )
            }
            TestLoaderFactKey::ModuleOrigins(module_id) => {
                Self::Value::ModuleOrigins(module(module_id).map(|module| module.origins.clone()))
            }
            TestLoaderFactKey::ModuleParseErrors(module_id) => Self::Value::ModuleParseErrors(
                module(module_id).map(|module| module.parse_errors.clone()),
            ),
            TestLoaderFactKey::ModuleUnusedImports(module_id) => Self::Value::ModuleUnusedImports(
                module(module_id).map(|module| module.using_imports.clone()),
            ),
            TestLoaderFactKey::ModuleItemTree(module_id) => Self::Value::ModuleItemTree(
                module(module_id).map(|module| module.item_tree.clone()),
            ),
            TestLoaderFactKey::ActiveModuleItemTree(module_id, kind) => {
                let tree = module(module_id).map(|module| match kind {
                    ActiveModuleItemTreeFactKind::Signature(set) => {
                        module.active_item_tree.signature_items(set)
                    }
                    ActiveModuleItemTreeFactKind::ConstSignature => {
                        module.active_item_tree.const_signature_items()
                    }
                    ActiveModuleItemTreeFactKind::Full => module.active_item_tree.clone(),
                });
                Self::Value::ActiveModuleItemTree(tree)
            }
            TestLoaderFactKey::LoadDiagnostics => {
                Self::Value::LoadDiagnostics(program.diagnostics.clone())
            }
            TestLoaderFactKey::Target => Self::Value::Target(program.target),
            TestLoaderFactKey::Runtime => Self::Value::Runtime(Box::new(program.runtime.clone())),
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Clone)]
pub(super) struct TestLoaderFacts {
    db: QueryDb<TestLoaderContext>,
    tracks_source_grammar: bool,
}

impl TestLoaderFacts {
    pub(super) fn new(
        program: LoadedProgram,
        provider_facts: crate::ProviderFactSnapshot,
        tracks_source_grammar: bool,
    ) -> Self {
        let mut registry = nia_query::QueryRegistry::new();
        registry
            .register::<TestLoaderContext, TestLoadedProgramQuery>()
            .expect("register loaded program query");
        registry
            .register::<TestLoaderContext, TestProviderFactsQuery>()
            .expect("register provider facts query");
        registry
            .register::<TestLoaderContext, TestLoaderFactQuery>()
            .expect("register loader fact query");
        Self {
            db: QueryDb::new_registered(
                TestLoaderContext {
                    symbols: program.symbols.clone(),
                    program: RwLock::new(program),
                    provider_facts: RwLock::new(provider_facts),
                },
                registry,
            )
            .expect("create test loader database"),
            tracks_source_grammar,
        }
    }

    fn program(&self) -> Arc<LoadedProgram> {
        self.db.expect_get(TestLoadedProgramQuery)
    }

    fn fact(&self, key: TestLoaderFactKey) -> Arc<TestLoaderFactValue> {
        self.db.expect_get(TestLoaderFactQuery(key))
    }

    pub(super) fn replace_program(&self, program: LoadedProgram) -> nia_query::QueryInvalidation {
        let mut current = self.db.context().program.write();
        if *current == program {
            return nia_query::QueryInvalidation::default();
        }
        *current = program;
        drop(current);
        self.db
            .invalidate(TestLoadedProgramQuery)
            .expect("invalidate loaded program")
    }

    pub(super) fn replace_provider_facts(
        &self,
        provider_facts: crate::ProviderFactSnapshot,
    ) -> nia_query::QueryInvalidation {
        let mut current = self.db.context().provider_facts.write();
        if *current == provider_facts {
            return nia_query::QueryInvalidation::default();
        }
        *current = provider_facts;
        drop(current);
        self.db
            .invalidate(TestProviderFactsQuery)
            .expect("invalidate provider facts")
    }
}

impl crate::LoaderFactProvider for TestLoaderFacts {
    fn source_grammar_revision(&self) -> QueryResult<Option<u64>> {
        // Specialized fixtures opt in to tests with a stable provider grammar.
        Ok(self.tracks_source_grammar.then_some(0))
    }

    fn query_session(&self) -> Option<nia_query::QuerySession> {
        Some(self.db.session())
    }

    fn provider_facts(&self) -> QueryResult<crate::ProviderFactSnapshot> {
        Ok(self.db.get(TestProviderFactsQuery)?.as_ref().clone())
    }

    fn replace_provider_demand_set(
        &self,
        _set: crate::ProviderDemandSetId,
        _demands: Vec<crate::ProviderDemand>,
    ) -> QueryResult<crate::ProviderGraphUpdate> {
        Ok(crate::ProviderGraphUpdate::Stable)
    }

    fn extend_provider_demand_set(
        &self,
        _set: crate::ProviderDemandSetId,
        _demands: Vec<crate::ProviderDemand>,
    ) -> QueryResult<crate::ProviderGraphUpdate> {
        Ok(crate::ProviderGraphUpdate::Stable)
    }

    fn node_store(&self) -> nia_node_id::NodeStore {
        self.program()
            .modules
            .first()
            .map(|module| module.origins.node_store().clone())
            .unwrap_or_default()
    }

    fn module_graph(&self) -> QueryResult<ModuleGraphSnapshot> {
        let fact = self.fact(TestLoaderFactKey::Graph);
        let TestLoaderFactValue::Graph(graph) = fact.as_ref() else {
            unreachable!()
        };
        Ok(graph.clone())
    }

    fn loaded_module_source_identities(&self) -> QueryResult<Vec<SourceIdentity>> {
        let fact = self.fact(TestLoaderFactKey::LoadedModuleSourceIdentities);
        let TestLoaderFactValue::LoadedModuleSourceIdentities(identities) = fact.as_ref() else {
            unreachable!()
        };
        Ok(identities.clone())
    }

    fn module_path(&self, module_id: ModuleId) -> QueryResult<Option<SourcePath>> {
        let fact = self.fact(TestLoaderFactKey::ModulePath(module_id));
        let TestLoaderFactValue::ModulePath(path) = fact.as_ref() else {
            unreachable!()
        };
        Ok(path.clone())
    }

    fn module_source_version(&self, module_id: ModuleId) -> QueryResult<Option<SourceVersion>> {
        let fact = self.fact(TestLoaderFactKey::ModuleSourceVersion(module_id));
        let TestLoaderFactValue::ModuleSourceVersion(version) = fact.as_ref() else {
            unreachable!()
        };
        Ok(*version)
    }

    fn module_source_text(&self, module_id: ModuleId) -> QueryResult<Option<Arc<str>>> {
        let fact = self.fact(TestLoaderFactKey::ModuleSourceText(module_id));
        let TestLoaderFactValue::ModuleSourceText(text) = fact.as_ref() else {
            unreachable!()
        };
        Ok(text.clone())
    }

    fn module_source_fingerprint(
        &self,
        module_id: ModuleId,
    ) -> QueryResult<Option<(crate::SourceContentFingerprint, usize)>> {
        Ok(self
            .module_source_text(module_id)?
            .map(|text| (crate::source_content_fingerprint(&text), text.len())))
    }

    fn module_provider_summary(
        &self,
        module_id: ModuleId,
    ) -> QueryResult<Option<nia_provider_summary::ProviderSummary>> {
        let fact = self.fact(TestLoaderFactKey::ModuleProviderSummary(module_id));
        let TestLoaderFactValue::ModuleProviderSummary(summary) = fact.as_ref() else {
            unreachable!()
        };
        Ok(summary.clone())
    }

    fn module_origins(&self, module_id: ModuleId) -> QueryResult<Option<NodeOriginTable>> {
        let fact = self.fact(TestLoaderFactKey::ModuleOrigins(module_id));
        let TestLoaderFactValue::ModuleOrigins(origins) = fact.as_ref() else {
            unreachable!()
        };
        Ok(origins.clone())
    }

    fn module_parse_errors(&self, module_id: ModuleId) -> QueryResult<Option<Vec<ParseError>>> {
        let fact = self.fact(TestLoaderFactKey::ModuleParseErrors(module_id));
        let TestLoaderFactValue::ModuleParseErrors(errors) = fact.as_ref() else {
            unreachable!()
        };
        Ok(errors.clone())
    }

    fn module_using_imports(
        &self,
        module_id: ModuleId,
    ) -> QueryResult<Option<Vec<nia_loader_contract::UsingImportFact>>> {
        let fact = self.fact(TestLoaderFactKey::ModuleUnusedImports(module_id));
        let TestLoaderFactValue::ModuleUnusedImports(imports) = fact.as_ref() else {
            unreachable!()
        };
        Ok(imports.clone())
    }

    fn module_item_tree(&self, module_id: ModuleId) -> QueryResult<Option<ModuleItemTree>> {
        let fact = self.fact(TestLoaderFactKey::ModuleItemTree(module_id));
        let TestLoaderFactValue::ModuleItemTree(tree) = fact.as_ref() else {
            unreachable!()
        };
        Ok(tree.clone())
    }

    fn active_module_item_tree(
        &self,
        module_id: ModuleId,
        kind: ActiveModuleItemTreeFactKind,
    ) -> QueryResult<Option<ActiveModuleItemTree>> {
        let fact = self.fact(TestLoaderFactKey::ActiveModuleItemTree(module_id, kind));
        let TestLoaderFactValue::ActiveModuleItemTree(tree) = fact.as_ref() else {
            unreachable!()
        };
        Ok(tree.clone())
    }

    fn load_diagnostics(&self) -> QueryResult<ProgramDiagnosticBundles> {
        let fact = self.fact(TestLoaderFactKey::LoadDiagnostics);
        let TestLoaderFactValue::LoadDiagnostics(diagnostics) = fact.as_ref() else {
            unreachable!()
        };
        Ok(ProgramDiagnosticBundles::from_diagnostics(
            diagnostics.clone(),
        )?)
    }

    fn symbols(&self) -> nia_symbol_table::SymbolTable {
        self.db.context().symbols.clone()
    }

    fn target(&self) -> TargetConfig {
        let fact = self.fact(TestLoaderFactKey::Target);
        let TestLoaderFactValue::Target(target) = fact.as_ref() else {
            unreachable!()
        };
        *target
    }

    fn cpu_features(&self) -> nia_target::CpuFeatures {
        nia_target::CpuFeatures::baseline(self.target())
    }

    fn runtime(&self) -> RuntimeSpec {
        let fact = self.fact(TestLoaderFactKey::Runtime);
        let TestLoaderFactValue::Runtime(runtime) = fact.as_ref() else {
            unreachable!()
        };
        runtime.as_ref().clone()
    }
}
