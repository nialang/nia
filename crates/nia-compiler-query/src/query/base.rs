// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_loader_contract::UsingImportFact;
use nia_node_id::NodeOriginTable;
use nia_syntax::ParseError;
use std::collections::{HashMap, HashSet};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CheckedProgramQuery;

impl QueryKey<CompilerContext> for CheckedProgramQuery {
    type Value = CheckedProgramAnalysis;

    fn name() -> &'static str {
        "checked_program"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.checked_program)(db)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct EntryCheckedProgramQuery(pub(super) bool);

impl QueryKey<CompilerContext> for EntryCheckedProgramQuery {
    type Value = CheckedProgramAnalysis;

    fn name() -> &'static str {
        "entry_checked_program"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.entry_checked_program)(db, self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ExecutableProviderDemandsQuery;

pub(super) struct ExecutableProviderDemands {
    pub(super) demands: Vec<crate::ProviderDemand>,
    pub(super) type_only_modules: Vec<ModuleId>,
}

impl QueryKey<CompilerContext> for ExecutableProviderDemandsQuery {
    type Value = ExecutableProviderDemands;

    fn name() -> &'static str {
        "executable_provider_demands"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        provide_executable_provider_demands(db)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CodegenPreparationQuery;

impl QueryKey<CompilerContext> for CodegenPreparationQuery {
    type Value = CodegenPreparation;

    fn name() -> &'static str {
        "codegen_preparation"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        provide_codegen_preparation(db)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CodegenProgramQuery;

impl QueryKey<CompilerContext> for CodegenProgramQuery {
    type Value = CodegenProgram;

    fn name() -> &'static str {
        "codegen_program"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.codegen_program)(db)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphQuery;

impl QueryKey<CompilerContext> for ModuleGraphQuery {
    type Value = nia_imports::ModuleGraphSnapshot;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old.ptr_eq(new) || old == new
    }

    fn name() -> &'static str {
        "module_graph"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().loader_facts().module_graph()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct CurrentModuleIdQuery(pub(super) StableModuleKey);

impl QueryKey<CompilerContext> for CurrentModuleIdQuery {
    type Value = Option<ModuleId>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "current_module_id"
    }

    fn description(&self) -> String {
        format!("current_module_id({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.get(ModuleGraphQuery)?.module_id_for_stable_key(&self.0))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphEntryQuery;

impl QueryKey<CompilerContext> for ModuleGraphEntryQuery {
    type Value = StableModuleKey;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_graph_entry"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        graph
            .stable_key(graph.entry())
            .cloned()
            .ok_or_else(|| QueryError::internal("compiler entry has no stable module key"))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_key_fingerprint(
            MODULE_GRAPH_ENTRY_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphPathQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleGraphPathQuery {
    type Value = Option<nia_imports::ModulePath>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_graph_path"
    }

    fn description(&self) -> String {
        format!("module_graph_path({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleGraphQuery)?
            .get(self.0)
            .map(|module| module.module_path.clone()))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(module_graph_path_fingerprint(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphParentQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleGraphParentQuery {
    type Value = Option<StableModuleKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_graph_parent"
    }

    fn description(&self) -> String {
        format!("module_graph_parent({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let Some(parent) = graph.get(self.0).and_then(|module| module.parent) else {
            return Ok(None);
        };
        Ok(graph.stable_key(parent).cloned())
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(optional_stable_module_key_fingerprint(
            MODULE_GRAPH_PARENT_DOMAIN,
            value.as_ref(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphChildQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for ModuleGraphChildQuery {
    type Value = Option<(StableModuleKey, nia_ids::Visibility)>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_graph_child"
    }

    fn description(&self) -> String {
        format!("module_graph_child({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let Some(module) = graph.get(self.0) else {
            return Ok(None);
        };
        let Some(target) = module.children.get(&self.1).copied() else {
            return Ok(None);
        };
        let Some(declaration) = module
            .declarations
            .iter()
            .find(|declaration| declaration.name == self.1 && declaration.target == target)
        else {
            return Ok(None);
        };
        Ok(graph
            .stable_key(target)
            .map(|key| (key.clone(), declaration.visibility)))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(module_graph_child_fingerprint(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleGraphProviderDependenciesQuery(pub(super) ModuleId, pub(super) bool);

impl QueryKey<CompilerContext> for ModuleGraphProviderDependenciesQuery {
    type Value = StableModuleSequence;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_graph_provider_dependencies"
    }

    fn description(&self) -> String {
        format!(
            "module_graph_provider_dependencies({:?}, {})",
            self.0, self.1
        )
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        stable_module_sequence(
            db,
            graph.get(self.0).into_iter().flat_map(|module| {
                if self.1 {
                    module.trait_impl_dependencies.iter().copied()
                } else {
                    module.provider_dependencies.iter().copied()
                }
            }),
        )
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_sequence_fingerprint(
            MODULE_GRAPH_PROVIDER_DEPENDENCIES_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModulePackageRootQuery(pub(super) SymbolId);

impl QueryKey<CompilerContext> for ModulePackageRootQuery {
    type Value = Option<StableModuleKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_package_root"
    }

    fn description(&self) -> String {
        format!("module_package_root({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        Ok(graph
            .package_root(&self.0)
            .and_then(|root| graph.stable_key(root).cloned()))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(optional_stable_module_key_fingerprint(
            MODULE_PACKAGE_ROOT_DOMAIN,
            value.as_ref(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleNamedRootQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for ModuleNamedRootQuery {
    type Value = Option<StableModuleKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_named_root"
    }

    fn description(&self) -> String {
        format!("module_named_root({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        Ok(graph
            .root_module_for_name(self.0, self.1)
            .and_then(|root| graph.stable_key(root).cloned()))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(optional_stable_module_key_fingerprint(
            MODULE_PACKAGE_ROOT_DOMAIN,
            value.as_ref(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct LoadedModulesQuery;

impl QueryKey<CompilerContext> for LoadedModulesQuery {
    type Value = StableModuleSequence;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "loaded_modules"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(StableModuleSequence::from_source_identities(
            db.context()
                .loader_facts()
                .loaded_module_source_identities()?,
        ))
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_sequence_fingerprint(
            LOADED_MODULES_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramLoadDiagnosticsQuery;

impl QueryKey<CompilerContext> for ProgramLoadDiagnosticsQuery {
    type Value = ProgramDiagnosticBundles;

    fn name() -> &'static str {
        "program_load_diagnostics"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().loader_facts().load_diagnostics()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerTargetQuery;

impl QueryKey<CompilerContext> for CompilerTargetQuery {
    type Value = TargetConfig;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;
    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }

    fn name() -> &'static str {
        "compiler_target"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().loader_facts().target())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerCpuFeaturesQuery;

impl QueryKey<CompilerContext> for CompilerCpuFeaturesQuery {
    type Value = nia_target::CpuFeatures;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;
    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
    fn name() -> &'static str {
        "compiler_cpu_features"
    }
    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().loader_facts().cpu_features())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerBuildProfileQuery;

impl QueryKey<CompilerContext> for CompilerBuildProfileQuery {
    type Value = nia_target_config::BuildProfile;
    fn name() -> &'static str {
        "compiler_build_profile"
    }
    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().loader_facts().profile())
    }
}

/// Whether failed runtime checks report before trapping: the program links
/// the runtime that supplies the reporter, and it is a debug build. Release
/// builds trap without a report and link no reporter; measured on the json
/// benchmark, reports in every check site grew release code by 28%.
pub(super) fn reports_failed_checks(db: &QueryDb<CompilerContext>) -> QueryResult<bool> {
    Ok(matches!(
        db.get(CompilerRuntimeQuery)?.as_ref(),
        RuntimeSpec::Source(_)
    ) && *db.get(CompilerBuildProfileQuery)? == nia_target_config::BuildProfile::Debug)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerRuntimeQuery;

impl QueryKey<CompilerContext> for CompilerRuntimeQuery {
    type Value = RuntimeSpec;

    fn name() -> &'static str {
        "compiler_runtime"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().loader_facts().runtime())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerRootScopeQuery;

impl QueryKey<CompilerContext> for CompilerRootScopeQuery {
    type Value = crate::RootScope;

    fn name() -> &'static str {
        "compiler_root_scope"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().root_scope())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SourcePackageIdentitiesQuery;

impl QueryKey<CompilerContext> for SourcePackageIdentitiesQuery {
    type Value = SourcePackageIdentities;

    fn name() -> &'static str {
        "source_package_identities"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().inputs.read().source_packages.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModulePackageIdentityQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModulePackageIdentityQuery {
    type Value = Option<PackageId>;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_package_identity"
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let Some(root) = graph.current_package_root(self.0) else {
            return Ok(None);
        };
        if Some(root) == graph.std_package_root() {
            return Ok(Some(PackageId::toolchain("std")));
        }
        if Some(root) == graph.runtime_package_root() {
            return Ok(db
                .get(CompilerRuntimeQuery)?
                .source()
                .map(|runtime| runtime.package().id()));
        }
        let source = db.get(ModulePathQuery(self.0))?;
        Ok(db
            .get(SourcePackageIdentitiesQuery)?
            .owner(source.identity_ref())
            .cloned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProviderFactRevisionQuery;

impl QueryKey<CompilerContext> for ProviderFactRevisionQuery {
    type Value = crate::ProviderFactRevision;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "provider_fact_revision"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.get(ProviderFactWorklistQuery)?.revision())
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(provider_fact_revision_fingerprint(*value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProviderFactWorklistQuery;

impl QueryKey<CompilerContext> for ProviderFactWorklistQuery {
    type Value = crate::ProviderFactSnapshot;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "provider_fact_worklist"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().provider_fact_worklist()
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(provider_fact_worklist_fingerprint(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct BodyActivationWorklistQuery;

impl QueryKey<CompilerContext> for BodyActivationWorklistQuery {
    type Value = BodyActivationWorklist;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "body_activation_worklist"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let modules = graph
            .modules()
            .filter(|module| module.process_used_paths)
            .map(|module| {
                graph
                    .stable_key(module.id)
                    .cloned()
                    .map(|stable_key| (stable_key, module.id))
                    .ok_or_else(|| {
                        QueryError::internal(format!(
                            "activated module {:?} has no stable key",
                            module.id
                        ))
                    })
            })
            .collect::<QueryResult<_>>()?;
        Ok(BodyActivationWorklist {
            modules: Arc::new(modules),
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ExecutableFactEpochQuery;

impl QueryKey<CompilerContext> for ExecutableFactEpochQuery {
    type Value = ExecutableFactEpoch;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "executable_fact_epoch"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let loaded = db.get(LoadedModulesQuery)?;
        let loaded_ids = resolve_stable_module_sequence(db, &loaded)?;
        let runtime_root_modules = graph
            .modules()
            .filter(|module| {
                loaded_ids.contains(&module.id) && graph.is_executable_root_module(module.id)
            })
            .map(|module| module.id)
            .collect();
        let tracks_source_grammar = db
            .context()
            .loader_facts()
            .source_grammar_revision()?
            .is_some();
        Ok(ExecutableFactEpoch {
            tracks_source_grammar,
            entry_module: graph.entry(),
            runtime_root_modules,
            target: *db.get(CompilerTargetQuery)?.as_ref(),
            runtime: db.get(CompilerRuntimeQuery)?.as_ref().clone(),
            root_scope: *db.get(CompilerRootScopeQuery)?,
        })
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ExecutableRootModulesQuery;

impl QueryKey<CompilerContext> for ExecutableRootModulesQuery {
    type Value = (ModuleId, Vec<ModuleId>);

    fn name() -> &'static str {
        "executable_root_modules"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let graph = db.get(ModuleGraphQuery)?;
        let loaded = db.get(LoadedModulesQuery)?;
        let loaded_ids = resolve_stable_module_sequence(db, &loaded)?;
        let runtime_root_modules = graph
            .modules()
            .filter(|module| {
                loaded_ids.contains(&module.id) && graph.is_executable_root_module(module.id)
            })
            .map(|module| module.id)
            .collect();
        Ok((
            loaded_ids.first().copied().unwrap_or_else(|| graph.entry()),
            runtime_root_modules,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CompilerOptimizationQuery;

impl QueryKey<CompilerContext> for CompilerOptimizationQuery {
    type Value = OptimizationPolicy;

    fn name() -> &'static str {
        "compiler_optimization"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db.context().optimization())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct AnalyzableModuleIdsQuery;

impl QueryKey<CompilerContext> for AnalyzableModuleIdsQuery {
    type Value = StableModuleSequence;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "analyzable_module_ids"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.analyzable_module_ids)(db)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_sequence_fingerprint(
            ANALYZABLE_MODULE_IDS_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SemanticModuleIdsQuery;

impl QueryKey<CompilerContext> for SemanticModuleIdsQuery {
    type Value = StableModuleSequence;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "semantic_module_ids"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.semantic_module_ids)(db)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_sequence_fingerprint(
            SEMANTIC_MODULE_IDS_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModulePathQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModulePathQuery {
    type Value = SourcePath;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_path"
    }

    fn description(&self) -> String {
        format!("module_path({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_path(db, self.0)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(source_path_fingerprint(MODULE_SOURCE_PATH_DOMAIN, value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleSourceVersionQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleSourceVersionQuery {
    type Value = SourceVersion;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "module_source_version"
    }

    fn description(&self) -> String {
        format!("module_source_version({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_source_version(db, self.0)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(source_version_fingerprint(
            MODULE_SOURCE_VERSION_DOMAIN,
            *value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleOriginsQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleOriginsQuery {
    type Value = NodeOriginTable;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_origins"
    }

    fn description(&self) -> String {
        format!("module_origins({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_origins(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleParseErrorsQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleParseErrorsQuery {
    type Value = Vec<ParseError>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_parse_errors"
    }

    fn description(&self) -> String {
        format!("module_parse_errors({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_parse_errors(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

/// Explicit entry-package imports that the loader found no reference to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleUsingImportsQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleUsingImportsQuery {
    type Value = Vec<UsingImportFact>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_using_imports"
    }

    fn description(&self) -> String {
        format!("module_using_imports({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_using_imports(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleItemTreeInputQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DeclarationModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for DeclarationModuleItemTreeInputQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "declaration_module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("declaration_module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().declaration_module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ActiveModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ActiveModuleItemTreeInputQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "active_module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("active_module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().active_module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DeclarationActiveModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for DeclarationActiveModuleItemTreeInputQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "declaration_active_module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("declaration_active_module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().declaration_active_module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FullModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for FullModuleItemTreeInputQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "full_module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("full_module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().full_module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FullActiveModuleItemTreeInputQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for FullActiveModuleItemTreeInputQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "full_active_module_item_tree_input"
    }

    fn description(&self) -> String {
        format!("full_active_module_item_tree_input({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context().full_active_module_item_tree(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleDefsQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FullModuleDefsQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfaceModuleFactsQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ActiveModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DeclarationModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DeclarationActiveModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FullModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FullActiveModuleItemTreeQuery(pub(super) ModuleId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleClosureFunctionsQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleItemTreeQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_item_tree"
    }

    fn description(&self) -> String {
        format!("module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_item_tree)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for FullModuleItemTreeQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "full_module_item_tree"
    }

    fn description(&self) -> String {
        format!("full_module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.full_module_item_tree)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for ActiveModuleItemTreeQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "active_module_item_tree"
    }

    fn description(&self) -> String {
        format!("active_module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.active_module_item_tree)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for DeclarationModuleItemTreeQuery {
    type Value = ModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "declaration_module_item_tree"
    }

    fn description(&self) -> String {
        format!("declaration_module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let _raw_item_tree = db.get(ModuleItemTreeQuery(self.0))?;
        Ok(db
            .get(DeclarationModuleItemTreeInputQuery(self.0))?
            .as_ref()
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for DeclarationActiveModuleItemTreeQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "declaration_active_module_item_tree"
    }

    fn description(&self) -> String {
        format!("declaration_active_module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let _raw_item_tree = db.get(DeclarationModuleItemTreeQuery(self.0))?;
        Ok(db
            .get(DeclarationActiveModuleItemTreeInputQuery(self.0))?
            .as_ref()
            .clone())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for FullActiveModuleItemTreeQuery {
    type Value = ActiveModuleItemTree;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "full_active_module_item_tree"
    }

    fn description(&self) -> String {
        format!("full_active_module_item_tree({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.full_active_module_item_tree)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for ModuleClosureFunctionsQuery {
    type Value = HashSet<nia_node_id::VersionedNodeKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_closure_functions"
    }

    fn description(&self) -> String {
        format!("module_closure_functions({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let active = db.get(FullActiveModuleItemTreeQuery(self.0))?;
        Ok(module_closure_functions(&active))
    }
}

fn module_closure_functions(
    items: &ActiveModuleItemTree,
) -> HashSet<nia_node_id::VersionedNodeKey> {
    struct ClosureFinder {
        function: Option<nia_node_id::VersionedNodeKey>,
        functions: HashSet<nia_node_id::VersionedNodeKey>,
    }

    impl<'ast> nia_ast_walk::Visitor<'ast> for ClosureFinder {
        fn visit_function(&mut self, function: &'ast nia_ast::FunctionItem) {
            let previous = self.function.replace(function.node_key.clone());
            nia_ast_walk::walk_function(self, function);
            self.function = previous;
        }

        fn visit_expr(&mut self, expr: &'ast nia_ast::Expr) {
            if matches!(expr.kind, nia_ast::ExprKind::Closure { .. })
                && let Some(function) = &self.function
            {
                self.functions.insert(function.clone());
            }
            nia_ast_walk::walk_expr(self, expr);
        }
    }

    let mut finder = ClosureFinder {
        function: None,
        functions: HashSet::new(),
    };
    for item in items.items.iter() {
        nia_ast_walk::Visitor::visit_item(&mut finder, item);
    }
    finder.functions
}

impl QueryKey<CompilerContext> for ModuleDefsQuery {
    type Value = ModuleDefinitions;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_defs"
    }

    fn description(&self) -> String {
        format!("module_defs({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_defs)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for FullModuleDefsQuery {
    type Value = FullModuleDefinitions;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "full_module_defs"
    }

    fn description(&self) -> String {
        format!("full_module_defs({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.full_module_defs)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

impl QueryKey<CompilerContext> for PublicSurfaceModuleFactsQuery {
    type Value = DefCollection;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_surface_module_facts"
    }

    fn description(&self) -> String {
        format!("public_surface_module_facts({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        db.context()
            .loader_facts()
            .module_public_surface_facts(self.0)?
            .map(|facts| facts.materialize_for_public_surface(self.0))
            .ok_or_else(|| db.invalid_input(self, format!("missing loaded module {:?}", self.0)))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PublicUsingScopesQueryValue {
    pub(super) using_scopes: HashMap<ModuleId, ModuleUsingScope>,
    pub(super) diagnostics: Vec<ModuleDiagnosticBundle>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PublicSurfacesQueryValue {
    pub(super) surfaces: PublicSurfaces,
    pub(super) diagnostics: Vec<ModuleDiagnosticBundle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfacesQuery;

impl QueryKey<CompilerContext> for PublicSurfacesQuery {
    type Value = PublicSurfacesValue;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_surfaces"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.public_surfaces)(db)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModulePublicSurfaceQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModulePublicSurfaceQuery {
    type Value = Option<Arc<ModulePublicSurface>>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_public_surface"
    }

    fn description(&self) -> String {
        format!("module_public_surface({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_public_surface)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfaceScopeQuery(
    pub(super) ModuleId,
    pub(super) Option<nia_defs::PublicNamespace>,
    pub(super) SymbolId,
);

impl QueryKey<CompilerContext> for PublicSurfaceScopeQuery {
    type Value = nia_defs::ExportScope;
    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_surface_scope"
    }
    fn description(&self) -> String {
        format!(
            "public_surface_scope({:?}, {:?}, {:?})",
            self.0, self.1, self.2
        )
    }
    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let surface = db.get(ModulePublicSurfaceQuery(self.0))?;
        Ok(surface
            .as_ref()
            .as_ref()
            .and_then(|surface| match self.1 {
                Some(namespace) => surface.item_scopes.get(&(namespace, self.2)),
                None => surface.module_scopes.get(&self.2),
            })
            .cloned()
            .unwrap_or_default())
    }
    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfaceModuleQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for PublicSurfaceModuleQuery {
    type Value = Option<StableModuleKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "public_surface_module"
    }

    fn description(&self) -> String {
        format!("public_surface_module({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let surface = db.get(ModulePublicSurfaceQuery(self.0))?;
        let Some(surface) = surface.as_ref().as_ref() else {
            return Ok(None);
        };
        let Some(target) = surface.lookup_module(&self.1) else {
            return Ok(None);
        };
        Ok(db.get(ModuleGraphQuery)?.stable_key(target).cloned())
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(optional_stable_module_key_fingerprint(
            PUBLIC_SURFACE_MODULE_DOMAIN,
            value.as_ref(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfaceValueQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for PublicSurfaceValueQuery {
    type Value = Option<nia_defs::PublicItem>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_surface_value"
    }

    fn description(&self) -> String {
        format!("public_surface_value({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let surface = db.get(ModulePublicSurfaceQuery(self.0))?;
        Ok(surface
            .as_ref()
            .as_ref()
            .and_then(|surface| surface.lookup_value(&self.1).cloned()))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicSurfaceTypeQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for PublicSurfaceTypeQuery {
    type Value = Option<nia_defs::PublicItem>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_surface_type"
    }

    fn description(&self) -> String {
        format!("public_surface_type({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let surface = db.get(ModulePublicSurfaceQuery(self.0))?;
        Ok(surface
            .as_ref()
            .as_ref()
            .and_then(|surface| surface.lookup_type(&self.1).cloned()))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PublicUsingScopesQuery;

impl QueryKey<CompilerContext> for PublicUsingScopesQuery {
    type Value = PublicUsingScopesValue;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "public_using_scopes"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.public_using_scopes)(db)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleUsingScopeQuery(pub(super) ModuleId);

impl QueryKey<CompilerContext> for ModuleUsingScopeQuery {
    type Value = ModuleUsingScope;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "module_using_scope"
    }

    fn description(&self) -> String {
        format!("module_using_scope({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_using_scope)(db, self.0)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct UsingScopeModuleQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for UsingScopeModuleQuery {
    type Value = Option<StableModuleKey>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "using_scope_module"
    }

    fn description(&self) -> String {
        format!("using_scope_module({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        let scope = db.get(ModuleUsingScopeQuery(self.0))?;
        let Some(target) = scope.lookup_module(&self.1) else {
            return Ok(None);
        };
        Ok(db.get(ModuleGraphQuery)?.stable_key(target).cloned())
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(optional_stable_module_key_fingerprint(
            USING_SCOPE_MODULE_DOMAIN,
            value.as_ref(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct UsingScopeValueQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for UsingScopeValueQuery {
    type Value = Option<nia_defs::UsingEntry>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "using_scope_value"
    }

    fn description(&self) -> String {
        format!("using_scope_value({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleUsingScopeQuery(self.0))?
            .lookup_value(&self.1)
            .cloned())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct UsingScopeTypeQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for UsingScopeTypeQuery {
    type Value = Option<nia_defs::UsingEntry>;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "using_scope_type"
    }

    fn description(&self) -> String {
        format!("using_scope_type({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleUsingScopeQuery(self.0))?
            .lookup_type(&self.1)
            .cloned())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct UsingScopeUnresolvedQuery(pub(super) ModuleId, pub(super) SymbolId);

impl QueryKey<CompilerContext> for UsingScopeUnresolvedQuery {
    type Value = bool;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "using_scope_unresolved"
    }

    fn description(&self) -> String {
        format!("using_scope_unresolved({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleUsingScopeQuery(self.0))?
            .has_unresolved_name(&self.1))
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct TypeExposureIndexQuery;

impl QueryKey<CompilerContext> for TypeExposureIndexQuery {
    type Value = TypeExposureIndexValue;

    fn name() -> &'static str {
        "type_exposure_index"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.type_exposure_index)(db)
    }
}
