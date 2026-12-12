// SPDX-License-Identifier: GPL-3.0-or-later
//! Incremental source loading, module graph discovery, and frontend products.
//!
//! Loader query state is scoped to a [`nia_query::QuerySession`]. Persistent
//! frontend products use versioned logical source identities and verify their
//! source/module-map dependencies before reuse; a cache miss or invalidated
//! entry falls back to the in-memory query graph.
//! Provider-demand plans are immutable source snapshots grouped by logical
//! entry identity. Different trees can share an entry identity, so loading a
//! nonmatching snapshot never retires it. Only a corrupt record or a candidate
//! disproved by semantic verification is retired, by its record identity.
//!
//! The loader resolves logical module paths to physical source files, records
//! module activation, and builds the compiler source-input manifest with
//! content fingerprints. It records both the raw module item tree and the
//! active item tree selected for the current target.
//!
//! Source edits reparse incrementally inside the query graph. `set_source`
//! derives a UTF-8 replacement range; `edit_source` accepts an explicit edit
//! against a current source version and rejects stale or invalid edits. Under
//! one query retirement barrier, the loader reads an already-cached syntax
//! snapshot, prepares its reparse, retires old revision owners, and publishes
//! the new syntax value with an explicit source-text dependency.
//! `SyntaxModuleQuery` declares `KeyExecuteOrPublished`: ordinary cache misses
//! execute the same grammar, while edits may publish an equivalent prepared
//! value into an empty slot. Unparsed sources stay lazy, and there is no
//! loader-owned syntax cache outside the query graph. An isolated editor
//! session can reuse immutable syntax and source-local discovery facts from
//! another session after checking the source text and the facts' configuration.

mod cache_fs;
mod facade_facts;
mod frontend_cache;
mod frontend_snapshot;
mod graph;
mod provider_facts;
mod provider_loading;
mod queries;
mod source_edits;
mod used_paths;

#[cfg(test)]
mod tests;

pub use frontend_snapshot::SourceFrontendSnapshot;
use nia_imports::{ModuleGraphSession, ModuleMap, StableModuleKey};
use nia_loader_contract::{
    FrontendCacheNamespace, FrontendProgramSourceFingerprint, FrontendProviderDemandPlanCacheKey,
    LoadedProgram, LoaderFactProvider, ProviderDemand, SourceContentFingerprint,
    frontend_module_map_fingerprint, frontend_program_source_fingerprint,
    source_content_fingerprint,
};
use nia_query::{QueryDb, QueryError, QueryResult, QueryRetirement, QuerySession};
use nia_source::{SourceDatabase, SourceFile, SourceId, SourcePath, SourceRevision, SourceVersion};
use nia_symbol_table::SymbolTable;
use nia_target::TargetConfig;
use nia_target_config::{BuildProfile, CompilationMode, ConditionContext};
use nia_toolchain::ToolchainLayout;
use nia_toolchain::{RuntimeSpec, SourceRuntimeSpec};
use parking_lot::Mutex;
use provider_facts::{ProviderDemandsQuery, ProviderFactStore};
use queries::{LoadedProgramQuery, SourceTextQuery};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

/// Returns the physical and relocation-independent identity of the selected
/// private runtime source package.
pub(crate) fn runtime_package_root_path(runtime: &SourceRuntimeSpec) -> SourcePath {
    let package = runtime.package();
    SourcePath::with_identity(
        package.root_file().to_string_lossy().into_owned(),
        package.root_identity(),
    )
}

fn loader_query_registry() -> QueryResult<nia_query::QueryRegistry> {
    let mut registry = nia_query::QueryRegistry::new();
    macro_rules! register {
        ($($key:ty),+ $(,)?) => {
            $(registry.register::<LoaderContext, $key>()?;)+
        };
    }
    register!(
        graph::ModuleGraphQuery,
        graph::ModuleGraphRevisionQuery,
        graph::InitialModuleGraphQuery,
        graph::GraphModuleDeclarationsQuery,
        graph::TraitProviderModulesQuery,
        graph::ModuleSourceIdQuery,
        queries::SourceModuleIdQuery,
        queries::LoadDiagnosticsQuery,
        queries::ActiveModuleItemTreeFactQuery,
        queries::LoadedModuleQuery,
        queries::LoadedProgramQuery,
        queries::ModuleDeclarationsQuery,
        queries::ModuleFacadeFactsQuery,
        queries::ModuleItemTreeFactQuery,
        queries::ModuleOriginsFactQuery,
        queries::ModuleParseErrorsFactQuery,
        queries::ModuleUsingImportsFactQuery,
        queries::ParsedModuleQuery,
        queries::PublicSurfaceModuleFactsQuery,
        provider_facts::ProviderDemandsQuery,
        queries::ProviderSummaryQuery,
        queries::SourceStatusQuery,
        queries::SourceTextQuery,
        source_edits::SourceGrammarRevisionQuery,
        queries::SyntaxModuleQuery,
    );
    Ok(registry)
}

/// Loads a program from an entry path using the host target and default runtime.
pub fn load_program(
    entry_path: impl Into<String>,
    toolchain: Arc<ToolchainLayout>,
) -> QueryResult<LoadedProgram> {
    load_program_with_map(entry_path, ModuleMap::default(), toolchain)
}

/// Loads a program with explicit package/module mappings.
pub fn load_program_with_map(
    entry_path: impl Into<String>,
    module_map: ModuleMap,
    toolchain: Arc<ToolchainLayout>,
) -> QueryResult<LoadedProgram> {
    load_program_with_map_and_runtime(entry_path, module_map, RuntimeSpec::Bare, toolchain)
}

/// Loads a program with mappings and an explicit validated runtime.
pub fn load_program_with_map_and_runtime(
    entry_path: impl Into<String>,
    module_map: ModuleMap,
    runtime: RuntimeSpec,
    toolchain: Arc<ToolchainLayout>,
) -> QueryResult<LoadedProgram> {
    load_program_request(
        LoadRequest::new(entry_path)
            .with_module_map(module_map)
            .with_runtime(runtime)
            .with_toolchain_layout(toolchain),
    )
}

/// Loads a program using the complete request configuration.
pub fn load_program_request(request: LoadRequest) -> QueryResult<LoadedProgram> {
    LoaderDatabase::new(request)?.load_program()
}

/// Query-backed loader database with mutable source revisions.
#[derive(Clone)]
pub struct LoaderDatabase {
    db: QueryDb<LoaderContext>,
    sources: SourceDatabase,
}

/// Presence and stable content identity of one loaded source input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceInputContent {
    /// The module was discovered but has no readable source file.
    Missing,
    /// The module has source bytes and their stable identity.
    Present {
        /// Stable content fingerprint.
        fingerprint: SourceContentFingerprint,
        /// Source byte length used alongside the fingerprint.
        byte_len: usize,
    },
}

/// One logical module path and its source-input status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInput {
    /// Relocation-aware source path.
    pub path: SourcePath,
    /// Presence and content identity.
    pub content: SourceInputContent,
}

/// Deterministically sorted source manifest for a loaded module graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInputManifest {
    sources: Vec<SourceInput>,
    fingerprint: Option<FrontendProgramSourceFingerprint>,
}

impl SourceInputManifest {
    fn new(mut sources: Vec<SourceInput>) -> Self {
        sources.sort_unstable_by(|left, right| {
            left.path
                .identity()
                .normalized_path()
                .cmp(right.path.identity().normalized_path())
        });
        assert!(
            sources.windows(2).all(|pair| {
                pair[0].path.identity().normalized_path()
                    != pair[1].path.identity().normalized_path()
            }),
            "Nia ICE: loader source manifest contains duplicate logical identities"
        );
        let fingerprint = sources
            .iter()
            .map(|source| match source.content {
                SourceInputContent::Missing => None,
                SourceInputContent::Present {
                    fingerprint,
                    byte_len,
                } => Some((
                    StableModuleKey::from_source_identity(source.path.identity()),
                    fingerprint,
                    byte_len,
                )),
            })
            .collect::<Option<Vec<_>>>()
            .map(|sources| {
                frontend_program_source_fingerprint(
                    sources
                        .iter()
                        .map(|(module, fingerprint, len)| (module, *fingerprint, *len)),
                )
            });
        Self {
            sources,
            fingerprint,
        }
    }

    /// Returns entries sorted by normalized logical source identity.
    pub fn sources(&self) -> &[SourceInput] {
        &self.sources
    }

    /// A source-only result cannot certify reads outside the module graph.
    pub fn mark_external_inputs(&mut self) {
        self.fingerprint = None;
    }

    /// Returns a program fingerprint when the manifest covers all inputs.
    pub fn fingerprint(&self) -> Option<FrontendProgramSourceFingerprint> {
        self.fingerprint
    }
}

impl LoaderDatabase {
    /// Creates a loader with an isolated default query session.
    pub fn new(request: LoadRequest) -> QueryResult<Self> {
        Self::new_in_session(request, QuerySession::new()?)
    }

    #[cfg(test)]
    fn new_for_test(request: LoadRequest) -> Self {
        Self::new(request)
            .unwrap_or_else(|error| panic!("failed to create loader database: {error}"))
    }

    /// Creates a loader sharing dependency and execution state with `session`.
    pub fn new_in_session(request: LoadRequest, session: QuerySession) -> QueryResult<Self> {
        // A loader never guesses the host: the target is explicit or owned by
        // the toolchain that also supplies the runtime and standard library.
        let target = request
            .target
            .or_else(|| {
                request
                    .toolchain
                    .as_deref()
                    .map(|toolchain| *toolchain.artifact_target())
            })
            .ok_or_else(|| {
                QueryError::internal("load request has no artifact target or toolchain")
            })?;
        let entry_path = request.entry_path;
        let package_roots_with_used_paths = if request.package_root_used_paths {
            request
                .module_map
                .all_entries()
                .map(|(name, _)| name)
                .collect()
        } else {
            HashSet::new()
        };
        let module_map = effective_module_map(
            request.module_map,
            &entry_path,
            &request.runtime,
            request.toolchain.as_deref(),
        );
        let sources = request.sources;
        let mut frontend_snapshot = request.frontend_snapshot;
        let frontend_cache = request
            .frontend_cache_dir
            .filter(|_| !request.recover_declarations)
            .map(|root| Arc::new(frontend_cache::PersistentFrontendCache::new(root)));
        let toolchain_identity = request
            .toolchain
            .as_deref()
            .map(|toolchain| toolchain.identity().fingerprint())
            .unwrap_or_else(nia_toolchain::ToolchainIdentityFingerprint::current);
        let cpu_features = request
            .cpu_features
            .unwrap_or_else(|| nia_target::CpuFeatures::baseline(target));
        let conditions = ConditionContext {
            target,
            cpu: cpu_features,
            profile: request.profile,
            mode: request.compilation_mode,
        };
        let symbols = frontend_snapshot
            .bind(
                conditions,
                &module_map,
                request.recover_declarations,
                request.verify_frontend_cache,
            )
            .unwrap_or_default();
        // Provider requests carry package instance symbols from the module map
        // even when their canonical text never appears in parsed source.
        for name in module_map.package_symbol_names() {
            symbols
                .intern(&name)
                .map_err(|error| QueryError::internal(error.to_string()))?;
        }
        // The provider plan covers the resolved graph and its selected runtime.
        // Source facts only depend on conditions and, where needed, root names.
        let namespace = FrontendCacheNamespace::for_inputs(
            &target,
            cpu_features,
            request.runtime.clone(),
            request.profile,
            request.compilation_mode,
            toolchain_identity,
        );
        let source_facts_cache_namespace =
            FrontendCacheNamespace::for_source_facts(conditions, toolchain_identity);
        let runtime_package_root = request.runtime.source().map(runtime_package_root_path);
        let source_roots = std::iter::once(entry_path.clone())
            .chain(module_map.all_entries().map(|(_, path)| path.clone()))
            .chain(runtime_package_root.clone())
            .collect::<Vec<_>>();
        let module_map_fingerprint = frontend_module_map_fingerprint(&module_map);
        let provider_demand_plan_key = frontend_cache.as_ref().map(|_| {
            FrontendProviderDemandPlanCacheKey::new(
                namespace,
                &entry_path.identity(),
                module_map_fingerprint,
                request.package_root_used_paths,
            )
        });
        let cached_provider_demands = frontend_cache
            .as_ref()
            .zip(provider_demand_plan_key)
            .and_then(|(cache, key)| {
                let identity = frontend_cache::ProviderDemandPlanIdentity {
                    key,
                    namespace,
                    entry: &entry_path.identity(),
                    module_map: module_map_fingerprint,
                    package_root_used_paths: request.package_root_used_paths,
                };
                match cache.load_provider_demand_plan(identity, &source_roots, &sources, &symbols) {
                    Ok(frontend_cache::ProviderDemandPlanCacheLookup::Hit(demands)) => {
                        Some(demands)
                    }
                    Ok(
                        frontend_cache::ProviderDemandPlanCacheLookup::NotFound
                        | frontend_cache::ProviderDemandPlanCacheLookup::Invalidated
                        | frontend_cache::ProviderDemandPlanCacheLookup::Corrupt,
                    )
                    | Err(_) => None,
                }
            });
        let provider_facts = ProviderFactStore::new()?;
        let db = QueryDb::new_registered_with_timings_in_session(
            LoaderContext {
                entry_path,
                module_map,
                provider_demand_owner: nia_loader_contract::ProviderDemandOwner::new()
                    .ok_or_else(|| QueryError::internal("provider demand owner space exhausted"))?,
                sources: sources.clone(),
                module_graph_session: ModuleGraphSession::new(sources.source_table())?,
                source_grammar_revision: Mutex::new(0),
                module_declarations_reuse: Mutex::new(HashMap::new()),
                frontend_snapshot,
                node_store: nia_node_id::NodeStore::new(),
                diagnostic_store: Arc::new(nia_diagnostic::DiagnosticStore::new()?),
                symbols,
                target,
                cpu_features,
                profile: request.profile,
                compilation_mode: request.compilation_mode,
                runtime: request.runtime,
                toolchain_identity,
                frontend_cache_namespace: namespace,
                source_facts_cache_namespace,
                package_roots_with_used_paths,
                package_root_used_paths: request.package_root_used_paths,
                recover_declarations: request.recover_declarations,
                provider_facts,
                frontend_cache,
                verify_frontend_cache: request.verify_frontend_cache,
                provider_demand_plan_key,
                provider_demand_plan_candidate: Mutex::new(cached_provider_demands),
            },
            request.timings,
            loader_query_registry()?,
            session,
        )?;
        Ok(Self { db, sources })
    }

    /// Returns the query session governing this loader.
    pub fn query_session(&self) -> QuerySession {
        self.db.session()
    }

    /// Loads the complete program, replaying a verified provider-demand plan first.
    pub fn load_program(&self) -> QueryResult<LoadedProgram> {
        self.replay_provider_demand_plan(self.db.context().provider_demand_owner)?;
        self.db
            .get(LoadedProgramQuery)
            .map(|program| program.to_program())
    }

    /// Prepares the tracked graph used by compiler queries. Module syntax and
    /// diagnostics are requested individually by the compiler.
    pub fn prepare_compilation(
        &self,
        cancel: Option<&nia_query::CancellationToken>,
    ) -> QueryResult<()> {
        self.replay_provider_demand_plan(self.db.context().provider_demand_owner)?;
        nia_query::with_cancellation(cancel, || self.db.get(graph::ModuleGraphQuery).map(drop))
    }

    /// Returns the tracked module graph used by compiler queries.
    pub fn module_graph(&self) -> QueryResult<nia_imports::ModuleGraphSnapshot> {
        self.db
            .get(graph::ModuleGraphQuery)
            .map(|graph| graph.semantic.clone())
    }

    /// Lists the package names available to a source before its imports are resolved.
    pub fn source_package_aliases(
        &self,
        source: &SourcePath,
    ) -> impl Iterator<Item = (nia_symbol::SymbolId, &str)> {
        self.db
            .context()
            .module_map
            .visible_root_bindings(source)
            .map(|(symbol, name, _)| (symbol, name))
    }

    /// Builds a declaration view of a requested completion namespace.
    pub fn namespace_completion_graph(
        &self,
        current: nia_ids::ModuleId,
        root: nia_imports::ModuleRootSegment,
        imported_root: Option<nia_ids::ModuleId>,
        segments: &[nia_symbol::SymbolId],
        prefix: &str,
    ) -> QueryResult<Option<(nia_imports::ModuleGraph, Vec<Arc<nia_defs::DefCollection>>)>> {
        graph::namespace_completion_graph(&self.db, current, root, imported_root, segments, prefix)
    }

    /// Physical paths consulted by the settled graph, including missing sources
    /// and provider candidates that did not become modules.
    pub fn consulted_sources(&self) -> QueryResult<Arc<std::collections::BTreeSet<String>>> {
        Ok(self
            .db
            .get(graph::ModuleGraphQuery)?
            .consulted_sources
            .clone())
    }

    /// Builds a deterministic source manifest from the discovered module graph.
    pub fn source_input_manifest(&self) -> QueryResult<SourceInputManifest> {
        self.replay_provider_demand_plan(self.db.context().provider_demand_owner)?;
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        let mut sources = Vec::with_capacity(graph.semantic.modules().count());
        for module in graph.semantic.modules() {
            let source = self.db.get(SourceTextQuery(module.source_id))?;
            let content = source
                .file
                .as_ref()
                .map_or(SourceInputContent::Missing, |file| {
                    SourceInputContent::Present {
                        fingerprint: source_content_fingerprint(&file.text),
                        byte_len: file.text.len(),
                    }
                });
            sources.push(SourceInput {
                path: module.path.clone(),
                content,
            });
        }
        Ok(SourceInputManifest::new(sources))
    }

    /// Returns the mutable-source database owned by this loader.
    pub fn sources(&self) -> &SourceDatabase {
        &self.sources
    }

    /// Returns the cached grammar tree for a current source revision.
    pub fn source_syntax(&self, version: SourceVersion) -> QueryResult<Arc<nia_syntax::Parse>> {
        self.db.get(queries::SyntaxModuleQuery(version))
    }

    /// Captures reusable source facts without loading additional files.
    pub fn source_frontend_snapshot(&self) -> QueryResult<SourceFrontendSnapshot> {
        self.db.with_retirement(|retirement| {
            SourceFrontendSnapshot::capture(retirement, self.db.context(), &self.sources)
        })
    }

    /// Replaces source text after retiring the previous revision under one quiescent barrier.
    pub fn set_source(
        &self,
        path: impl Into<String>,
        text: impl Into<Arc<str>>,
    ) -> QueryResult<SourceFile> {
        self.set_source_path(SourcePath::new(path.into()), text)
    }

    /// Replaces source text under an explicit logical source identity.
    pub fn set_source_path(
        &self,
        path: SourcePath,
        text: impl Into<Arc<str>>,
    ) -> QueryResult<SourceFile> {
        let text = text.into();
        self.update_source(path, |previous| {
            let edit = previous.map(|file| nia_syntax::TextEdit::between(&file.text, &text));
            Ok((text, edit))
        })
    }

    /// Invalidates one source and retires its revision-owned query identities.
    pub fn invalidate_source(
        &self,
        path: impl Into<String>,
    ) -> QueryResult<nia_query::QueryInvalidation> {
        let path = SourcePath::new(path.into());
        let source_id = self
            .sources
            .id_for_path(&path)
            .map_err(|error| QueryError::internal(error.to_string()))?;
        self.db.with_retirement(|retirement| {
            let previous_version = self.sources.source_for_id(source_id).map_or(
                SourceVersion {
                    id: source_id,
                    revision: SourceRevision::INITIAL,
                },
                |file| file.version(),
            );
            self.advance_source_grammar_revision(retirement)?;
            self.reset_provider_facts(retirement)?;
            let invalidation = retirement.invalidate(SourceTextQuery(source_id))?;
            queries::retire_source_revision_queries(retirement, previous_version)?;
            self.db
                .context()
                .node_store
                .retire_revision(previous_version);
            self.db
                .context()
                .module_declarations_reuse
                .lock()
                .remove(&source_id);
            Ok(invalidation)
        })
    }

    /// Returns loader query dependencies and per-slot statistics.
    pub fn query_trace(&self) -> QueryResult<nia_query::QueryTrace> {
        self.db.query_trace()
    }

    /// Replaces one producer's complete demand set and updates the graph.
    pub fn replace_provider_demand_set(
        &self,
        set: nia_loader_contract::ProviderDemandSetId,
        demands: impl IntoIterator<Item = ProviderDemand>,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        self.update_provider_demand_set_inner(set, demands, false)
    }

    /// Adds demands to one producer's retained set and updates the graph.
    pub fn extend_provider_demand_set(
        &self,
        set: nia_loader_contract::ProviderDemandSetId,
        demands: impl IntoIterator<Item = ProviderDemand>,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        self.update_provider_demand_set_inner(set, demands, true)
    }

    fn release_provider_demand_owner(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        let previous_revision = self.db.get(ProviderDemandsQuery)?.revision();
        let previous_graph = self.db.get(graph::ModuleGraphQuery)?;
        let delta = self.db.context().provider_facts.remove_owner(owner)?;
        if delta.added.is_empty() && delta.removed.is_empty() {
            return Ok(nia_loader_contract::ProviderGraphUpdate::Stable);
        }
        self.db.invalidate_without_report(ProviderDemandsQuery)?;
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        self.db.with_retirement(|retirement| {
            retirement.retire(&graph::ModuleGraphRevisionQuery(previous_revision))?;
            Ok(())
        })?;
        if graph == previous_graph {
            Ok(nia_loader_contract::ProviderGraphUpdate::Stable)
        } else {
            Ok(nia_loader_contract::ProviderGraphUpdate::Changed {
                invalidates_resolved_body_facts: delta
                    .removed
                    .iter()
                    .any(|demand| demand.request.invalidates_resolved_body_facts()),
            })
        }
    }

    #[cfg(test)]
    pub fn update_provider_demands(
        &self,
        demands: impl IntoIterator<Item = ProviderDemand>,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        self.replay_provider_demand_plan(self.db.context().provider_demand_owner)?;
        let set = nia_loader_contract::ProviderDemandSetId::new(
            self.db.context().provider_demand_owner,
            nia_loader_contract::ProviderDemandSetKind::EntryCheck,
        );
        self.extend_provider_demand_set(set, demands)
    }

    fn update_provider_demand_set_inner(
        &self,
        set: nia_loader_contract::ProviderDemandSetId,
        demands: impl IntoIterator<Item = ProviderDemand>,
        extend: bool,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        let demands = demands.into_iter().collect::<Vec<_>>();
        let previous_revision = self.db.get(ProviderDemandsQuery)?.revision();
        let previous_graph = self.db.get(graph::ModuleGraphQuery)?;
        let delta = self
            .db
            .context()
            .provider_facts
            .update_set(set, demands, extend)?;
        if delta.added.is_empty() && delta.removed.is_empty() {
            return Ok(nia_loader_contract::ProviderGraphUpdate::Stable);
        }
        self.db.invalidate_without_report(ProviderDemandsQuery)?;
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        let current_revision = self.db.get(ProviderDemandsQuery)?.revision();
        if delta.removed.is_empty() {
            let sealed = self.db.seal_and_retire_predecessor(
                &graph::ModuleGraphRevisionQuery(current_revision),
                &graph::ModuleGraphRevisionQuery(previous_revision),
            )?;
            if !sealed {
                if graph != previous_graph {
                    return Err(QueryError::internal(
                        "provider graph predecessor was unavailable for retirement",
                    ));
                }
                self.db.with_retirement(|retirement| {
                    retirement.retire(&graph::ModuleGraphRevisionQuery(current_revision))?;
                    Ok(())
                })?;
            }
        } else {
            self.db.with_retirement(|retirement| {
                retirement.retire(&graph::ModuleGraphRevisionQuery(previous_revision))?;
                Ok(())
            })?;
        }
        if graph == previous_graph {
            Ok(nia_loader_contract::ProviderGraphUpdate::Stable)
        } else {
            Ok(nia_loader_contract::ProviderGraphUpdate::Changed {
                invalidates_resolved_body_facts: if delta.removed.is_empty() {
                    self.db
                        .get(graph::ModuleGraphRevisionQuery(current_revision))?
                        .provider_lookup_changed_graph
                } else {
                    delta
                        .removed
                        .iter()
                        .any(|demand| demand.request.invalidates_resolved_body_facts())
                },
            })
        }
    }

    fn replay_provider_demand_plan(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<()> {
        if self.db.context().verify_frontend_cache {
            return Ok(());
        }
        let candidate = self
            .db
            .context()
            .provider_demand_plan_candidate
            .lock()
            .clone();
        if let Some(candidate) = candidate {
            let set = nia_loader_contract::ProviderDemandSetId::new(
                owner,
                nia_loader_contract::ProviderDemandSetKind::CachedPlan,
            );
            self.update_provider_demand_set_inner(set, candidate.demands, false)?;
        }
        Ok(())
    }

    fn reset_provider_facts(
        &self,
        retirement: &QueryRetirement<'_, LoaderContext>,
    ) -> QueryResult<()> {
        let previous_revision = self.db.context().provider_facts.revision_if_nonempty();
        if let Some(previous_revision) = previous_revision {
            retirement.invalidate_without_report(ProviderDemandsQuery)?;
            retirement.retire(&graph::ModuleGraphRevisionQuery(previous_revision))?;
        }
        // Retire only the in-memory candidate. The persisted snapshot may
        // still be used by another tree with the same logical identities.
        *self.db.context().provider_demand_plan_candidate.lock() = None;
        self.db.context().provider_facts.clear()?;
        Ok(())
    }

    fn settle_provider_demand_plan(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        let context = self.db.context();
        let candidate = context.provider_demand_plan_candidate.lock().take();
        let cached_set = nia_loader_contract::ProviderDemandSetId::new(
            owner,
            nia_loader_contract::ProviderDemandSetKind::CachedPlan,
        );
        let bootstrap_set = nia_loader_contract::ProviderDemandSetId::new(
            context.provider_demand_owner,
            nia_loader_contract::ProviderDemandSetKind::CachedPlan,
        );
        // A replayed plan is a bootstrap input, with its own loader owner.
        // Actual compiler observations must independently justify its demands.
        let bootstrap_update = if candidate.is_some() && bootstrap_set != cached_set {
            self.update_provider_demand_set_inner(bootstrap_set, [], false)?
        } else {
            nia_loader_contract::ProviderGraphUpdate::Stable
        };
        let update = self.update_provider_demand_set_inner(cached_set, [], false)?;
        let update = match (bootstrap_update, update) {
            (nia_loader_contract::ProviderGraphUpdate::Stable, update)
            | (update, nia_loader_contract::ProviderGraphUpdate::Stable) => update,
            (
                nia_loader_contract::ProviderGraphUpdate::Changed {
                    invalidates_resolved_body_facts: first,
                },
                nia_loader_contract::ProviderGraphUpdate::Changed {
                    invalidates_resolved_body_facts: second,
                },
            ) => nia_loader_contract::ProviderGraphUpdate::Changed {
                invalidates_resolved_body_facts: first || second,
            },
        };
        if let nia_loader_contract::ProviderGraphUpdate::Changed { .. } = update {
            if let (Some(cache), Some(key), Some(candidate)) = (
                context.frontend_cache.as_ref(),
                context.provider_demand_plan_key,
                candidate,
            ) {
                cache.remove_provider_demand_plan_record(key, candidate.record);
            }
            return Ok(update);
        }
        let (Some(cache), Some(key)) = (
            context.frontend_cache.as_ref(),
            context.provider_demand_plan_key,
        ) else {
            return Ok(update);
        };
        let provider_facts = self.db.context().provider_facts.demands_for_owner(owner);
        if candidate
            .as_ref()
            .is_some_and(|candidate| candidate.demands == provider_facts)
        {
            return Ok(update);
        }
        if let Some(candidate) = candidate {
            cache.remove_provider_demand_plan_record(key, candidate.record);
        }
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        let source_paths = graph
            .semantic
            .modules()
            .map(|module| module.path.clone())
            .collect::<Vec<_>>();
        let namespace = context.frontend_cache_namespace();
        let module_map = frontend_module_map_fingerprint(&context.module_map);
        let identity = frontend_cache::ProviderDemandPlanIdentity {
            key,
            namespace,
            entry: &context.entry_path.identity(),
            module_map,
            package_root_used_paths: context.package_root_used_paths,
        };
        let _ = cache.publish_provider_demand_plan(
            identity,
            &source_paths,
            &provider_facts,
            &context.sources,
            &context.symbols,
        );
        Ok(update)
    }

    fn source_id_for_module(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_source::SourceId>> {
        Ok(*self.db.get(graph::ModuleSourceIdQuery(module_id))?)
    }
}

impl LoaderFactProvider for LoaderDatabase {
    fn query_session(&self) -> Option<QuerySession> {
        Some(self.query_session())
    }

    fn recovers_declarations(&self) -> bool {
        self.db.context().recover_declarations
    }

    fn provider_facts(&self) -> QueryResult<nia_loader_contract::ProviderFactSnapshot> {
        Ok(self.db.get(ProviderDemandsQuery)?.as_snapshot()?)
    }

    fn replace_provider_demand_set(
        &self,
        set: nia_loader_contract::ProviderDemandSetId,
        demands: Vec<ProviderDemand>,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        LoaderDatabase::replace_provider_demand_set(self, set, demands)
    }

    fn extend_provider_demand_set(
        &self,
        set: nia_loader_contract::ProviderDemandSetId,
        demands: Vec<ProviderDemand>,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        LoaderDatabase::extend_provider_demand_set(self, set, demands)
    }

    fn release_provider_demand_owner(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        LoaderDatabase::release_provider_demand_owner(self, owner)
    }

    fn settle_provider_demands(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<nia_loader_contract::ProviderGraphUpdate> {
        self.settle_provider_demand_plan(owner)
    }

    fn accept_provider_demand_plan(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<()> {
        use nia_loader_contract::{ProviderDemandSetId, ProviderDemandSetKind};
        let context = self.db.context();
        context.provider_facts.transfer_set(
            ProviderDemandSetId::new(
                context.provider_demand_owner,
                ProviderDemandSetKind::CachedPlan,
            ),
            ProviderDemandSetId::new(owner, ProviderDemandSetKind::CachedPlan),
        );
        context.provider_demand_plan_candidate.lock().take();
        Ok(())
    }

    fn node_store(&self) -> nia_node_id::NodeStore {
        self.db.context().node_store.clone()
    }

    fn source_grammar_revision(&self) -> QueryResult<Option<u64>> {
        Ok(Some(
            *self.db.get(source_edits::SourceGrammarRevisionQuery)?,
        ))
    }

    fn module_graph(&self) -> QueryResult<nia_imports::ModuleGraphSnapshot> {
        LoaderDatabase::module_graph(self)
    }

    fn loaded_module_source_identities(&self) -> QueryResult<Vec<nia_source::SourceIdentity>> {
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        let mut identities = Vec::new();
        for module in graph.semantic.modules() {
            // An unreadable module stays in the graph for its load error but
            // is not a loaded module: no phase can analyze a missing source.
            if matches!(
                *self.db.get(queries::SourceStatusQuery(module.source_id))?,
                queries::SourceStatus::Present(_)
            ) {
                identities.push(module.path.identity());
            }
        }
        Ok(identities)
    }

    fn module_path(&self, module_id: nia_imports::ModuleId) -> QueryResult<Option<SourcePath>> {
        let graph = self.db.get(graph::ModuleGraphQuery)?;
        Ok(graph
            .semantic
            .get(module_id)
            .map(|module| module.path.clone()))
    }

    fn module_source_version(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_source::SourceVersion>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(match *self.db.get(queries::SourceStatusQuery(source_id))? {
            queries::SourceStatus::Present(version) => Some(version),
            queries::SourceStatus::Missing => None,
        })
    }

    fn module_source_fingerprint(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<(nia_loader_contract::SourceContentFingerprint, usize)>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        let source = self.db.get(queries::SourceTextQuery(source_id))?;
        let Some(file) = source.file.as_ref() else {
            return Ok(None);
        };
        Ok(Some((
            nia_loader_contract::source_content_fingerprint(&file.text),
            file.text.len(),
        )))
    }

    fn module_dependency_declarations_fingerprint(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<(nia_loader_contract::SourceContentFingerprint, usize)>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        let source = self.db.get(queries::SourceTextQuery(source_id))?;
        let Some(file) = source.file.as_ref() else {
            return Ok(None);
        };
        let parsed = queries::source_parsed_module(&self.db, file.version())?;
        if !parsed.semantic.parse_errors.is_empty() {
            return Ok(None);
        }
        Ok(nia_loader_contract::dependency_declarations_fingerprint(
            &file.text,
            &parsed.semantic.item_tree,
        ))
    }

    fn module_source_text(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<Arc<str>>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(self
            .db
            .get(queries::SourceTextQuery(source_id))?
            .file
            .as_ref()
            .map(|file| file.text.clone()))
    }

    fn module_provider_summary(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_provider_summary::ProviderSummary>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        let key = queries::ProviderSummaryQuery(source_id);
        Ok(Some(self.db.get(key)?.as_ref().clone()))
    }

    fn module_extension_function_names(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<Vec<nia_symbol::SymbolId>>> {
        self.source_id_for_module(module_id)?
            .map(|source| queries::extension_function_names(&self.db, source))
            .transpose()
    }

    fn module_public_surface_facts(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_defs::PublicSurfaceModuleFacts>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        let key = queries::public_surface_module_facts_query(&self.db, source_id)?;
        Ok(Some(self.db.get(key)?.as_ref().clone()))
    }

    fn module_origins(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_node_id::NodeOriginTable>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(Some(
            self.db
                .get(queries::ModuleOriginsFactQuery(source_id))?
                .as_ref()
                .clone(),
        ))
    }

    fn module_parse_errors(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<Vec<nia_syntax::ParseError>>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(Some(
            self.db
                .get(queries::ModuleParseErrorsFactQuery(source_id))?
                .as_ref()
                .clone(),
        ))
    }

    fn module_using_imports(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<Vec<nia_loader_contract::UsingImportFact>>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(Some(
            self.db
                .get(queries::ModuleUsingImportsFactQuery(source_id))?
                .as_ref()
                .clone(),
        ))
    }

    fn module_item_tree(
        &self,
        module_id: nia_imports::ModuleId,
    ) -> QueryResult<Option<nia_item_tree::ModuleItemTree>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(Some(
            self.db
                .get(queries::ModuleItemTreeFactQuery(source_id))?
                .as_ref()
                .clone(),
        ))
    }

    fn active_module_item_tree(
        &self,
        module_id: nia_imports::ModuleId,
        kind: nia_loader_contract::ActiveModuleItemTreeFactKind,
    ) -> QueryResult<Option<nia_item_tree::ActiveModuleItemTree>> {
        let Some(source_id) = self.source_id_for_module(module_id)? else {
            return Ok(None);
        };
        Ok(Some(
            self.db
                .get(queries::ActiveModuleItemTreeFactQuery(source_id, kind))?
                .as_ref()
                .clone(),
        ))
    }

    fn load_diagnostics(&self) -> QueryResult<nia_loader_contract::ProgramDiagnosticBundles> {
        self.db
            .get(queries::LoadDiagnosticsQuery)
            .map(|diagnostics| diagnostics.as_ref().clone())
    }

    fn symbols(&self) -> SymbolTable {
        self.db.context().symbols.clone()
    }

    fn target(&self) -> TargetConfig {
        self.db.context().target
    }

    fn cpu_features(&self) -> nia_target::CpuFeatures {
        self.db.context().cpu_features
    }

    fn profile(&self) -> BuildProfile {
        self.db.context().profile
    }

    fn compilation_mode(&self) -> CompilationMode {
        self.db.context().compilation_mode
    }

    fn runtime(&self) -> nia_loader_contract::RuntimeSpec {
        self.db.context().runtime.clone()
    }

    fn toolchain_identity(&self) -> nia_toolchain::ToolchainIdentityFingerprint {
        self.db.context().toolchain_identity
    }
}

/// Complete loader configuration, including source, target, runtime, and cache policy.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    /// Entry source path.
    pub entry_path: SourcePath,
    /// Explicit package/module mappings.
    pub module_map: ModuleMap,
    /// Initial in-memory source database.
    pub sources: SourceDatabase,
    /// Optional immutable source facts used to seed this loader's queries.
    pub frontend_snapshot: SourceFrontendSnapshot,
    /// Artifact target used for conditional frontend selection; `None` uses
    /// the attached toolchain's artifact target.
    pub target: Option<TargetConfig>,
    /// CPU features `hasFeature` reports; `None` uses the target's baseline,
    /// which is what a load without a CPU level means.
    pub cpu_features: Option<nia_target::CpuFeatures>,
    /// Build profile used for profile-conditional frontend selection.
    pub profile: BuildProfile,
    /// Whether test-only source participates in frontend selection.
    pub compilation_mode: CompilationMode,
    /// Validated runtime startup selection.
    pub runtime: RuntimeSpec,
    /// Whether package-root `using` paths participate in the source manifest.
    pub package_root_used_paths: bool,
    /// Whether to discover modules from declarations surviving syntax recovery.
    pub recover_declarations: bool,
    /// Optional persistent frontend cache root.
    pub frontend_cache_dir: Option<PathBuf>,
    /// Whether semantically valid cache products must be recomputed and verified.
    pub verify_frontend_cache: bool,
    /// Optional resolved toolchain supplying std modules and identity.
    pub toolchain: Option<Arc<ToolchainLayout>>,
    /// Timing instrumentation for the loader query database.
    pub timings: nia_timing::TimingMode,
}

impl LoadRequest {
    /// Creates a request from a string entry path with host/default settings.
    pub fn new(entry_path: impl Into<String>) -> Self {
        Self::from_source_path(SourcePath::new(entry_path.into()))
    }

    /// Creates a request preserving an already normalized [`SourcePath`].
    pub fn from_source_path(entry_path: SourcePath) -> Self {
        Self {
            entry_path,
            module_map: ModuleMap::default(),
            sources: SourceDatabase::new(),
            frontend_snapshot: SourceFrontendSnapshot::default(),
            target: None,
            cpu_features: None,
            profile: BuildProfile::default(),
            compilation_mode: CompilationMode::default(),
            runtime: RuntimeSpec::Bare,
            package_root_used_paths: false,
            recover_declarations: false,
            frontend_cache_dir: None,
            verify_frontend_cache: false,
            toolchain: None,
            timings: nia_timing::TimingMode::Off,
        }
    }

    /// Replaces explicit module/package mappings.
    pub fn with_module_map(mut self, module_map: ModuleMap) -> Self {
        self.module_map = module_map;
        self
    }

    /// Configures timing instrumentation for loader queries.
    pub fn with_timings(mut self, timings: nia_timing::TimingMode) -> Self {
        self.timings = timings;
        self
    }

    /// Supplies an initial source database, useful for in-memory compilation.
    pub fn with_sources(mut self, sources: SourceDatabase) -> Self {
        self.sources = sources;
        self
    }

    /// Supplies immutable source facts eligible for reuse in this loader.
    pub fn with_frontend_snapshot(mut self, snapshot: SourceFrontendSnapshot) -> Self {
        self.frontend_snapshot = snapshot;
        self
    }

    /// Enables declaration discovery in an incomplete editor buffer.
    pub fn with_declaration_recovery(mut self, enabled: bool) -> Self {
        self.recover_declarations = enabled;
        self
    }

    /// Selects the artifact target used by conditional item selection.
    pub fn with_target(mut self, target: TargetConfig) -> Self {
        self.target = Some(target);
        self
    }

    /// Selects the CPU features conditional compilation tests.
    pub fn with_cpu_features(mut self, cpu_features: nia_target::CpuFeatures) -> Self {
        self.cpu_features = Some(cpu_features);
        self
    }

    /// Selects the build profile used by conditional source selection.
    pub fn with_profile(mut self, profile: BuildProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Selects whether test-only source participates in compilation.
    pub fn with_compilation_mode(mut self, mode: CompilationMode) -> Self {
        self.compilation_mode = mode;
        self
    }

    /// Selects a validated runtime startup specification.
    pub fn with_runtime(mut self, runtime: RuntimeSpec) -> Self {
        self.runtime = runtime;
        self
    }

    /// Enables package-root paths in provider/source dependency identity.
    pub fn with_package_root_used_paths(mut self, package_root_used_paths: bool) -> Self {
        self.package_root_used_paths = package_root_used_paths;
        self
    }

    /// Selects or disables the persistent frontend cache root.
    pub fn with_frontend_cache_dir(mut self, frontend_cache_dir: Option<PathBuf>) -> Self {
        self.frontend_cache_dir = frontend_cache_dir;
        self
    }

    /// Enables semantic verification and replacement of valid-but-stale cache products.
    pub fn with_frontend_cache_verification(mut self, verify: bool) -> Self {
        self.verify_frontend_cache = verify;
        self
    }

    /// Supplies a resolved toolchain for std modules and compatibility identity.
    pub fn with_toolchain_layout(mut self, toolchain: Arc<ToolchainLayout>) -> Self {
        self.toolchain = Some(toolchain);
        self
    }
}

#[cfg(test)]
fn load_program_from_sources(
    entry_path: impl Into<String>,
    module_map: ModuleMap,
    sources: SourceDatabase,
) -> LoadedProgram {
    load_program_request(
        LoadRequest::new(entry_path)
            .with_module_map(module_map)
            .with_sources(sources)
            .with_toolchain_layout(tests::test_toolchain_layout()),
    )
    .expect("test program load must succeed")
}

#[cfg(test)]
fn load_program_trace(
    entry_path: impl Into<String>,
    module_map: ModuleMap,
) -> nia_query::QueryTrace {
    let entry_path = SourcePath::new(entry_path.into());
    let module_map = effective_module_map(
        module_map,
        &entry_path,
        &RuntimeSpec::Bare,
        Some(tests::test_toolchain_layout().as_ref()),
    );
    let sources = SourceDatabase::new();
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
        tests::test_toolchain_layout().identity().fingerprint(),
    );
    let db = QueryDb::new_registered(
        LoaderContext {
            entry_path,
            module_map,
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
            profile: BuildProfile::default(),
            compilation_mode: CompilationMode::default(),
            runtime: RuntimeSpec::Bare,
            toolchain_identity: tests::test_toolchain_layout().identity().fingerprint(),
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
            provider_demand_plan_candidate: Mutex::new(None),
        },
        loader_query_registry().expect("create loader query registry"),
    )
    .expect("create loader query database");
    let _program = db
        .get(LoadedProgramQuery)
        .expect("test program load must succeed");
    db.query_trace().expect("query trace")
}

/// Adds the names the loader supplies: the runtime's private `program`
/// dependency, when a source runtime is injected, and the default `std`.
fn effective_module_map(
    module_map: ModuleMap,
    entry_path: &SourcePath,
    runtime: &RuntimeSpec,
    toolchain: Option<&ToolchainLayout>,
) -> ModuleMap {
    let module_map = match runtime.source() {
        Some(runtime) => module_map.with_runtime_program(
            &nia_source::SourceIdentity::new(runtime.package().directory_identity()),
            entry_path.clone(),
        ),
        None => module_map,
    };
    let Some(toolchain) = toolchain else {
        return module_map;
    };
    let std = toolchain.std_package();
    let std_path = SourcePath::with_identity(
        std.root_file().to_string_lossy().into_owned(),
        std.root_identity(),
    );
    module_map.with_default_std(std_path)
}

pub(crate) struct LoaderContext {
    pub(crate) entry_path: SourcePath,
    pub(crate) module_map: ModuleMap,
    pub(crate) provider_demand_owner: nia_loader_contract::ProviderDemandOwner,
    pub(crate) sources: SourceDatabase,
    pub(crate) module_graph_session: ModuleGraphSession,
    pub(crate) source_grammar_revision: Mutex<u64>,
    pub(crate) module_declarations_reuse: Mutex<HashMap<SourceId, CachedModuleDeclarations>>,
    frontend_snapshot: SourceFrontendSnapshot,
    pub(crate) node_store: nia_node_id::NodeStore,
    pub(crate) diagnostic_store: Arc<nia_diagnostic::DiagnosticStore>,
    pub(crate) symbols: SymbolTable,
    pub(crate) target: TargetConfig,
    pub(crate) cpu_features: nia_target::CpuFeatures,
    pub(crate) profile: BuildProfile,
    pub(crate) compilation_mode: CompilationMode,
    pub(crate) runtime: RuntimeSpec,
    pub(crate) toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    frontend_cache_namespace: FrontendCacheNamespace,
    source_facts_cache_namespace: FrontendCacheNamespace,
    pub(crate) package_roots_with_used_paths: HashSet<nia_symbol::SymbolId>,
    pub(crate) package_root_used_paths: bool,
    pub(crate) recover_declarations: bool,
    pub(crate) provider_facts: ProviderFactStore,
    pub(crate) frontend_cache: Option<Arc<frontend_cache::PersistentFrontendCache>>,
    pub(crate) verify_frontend_cache: bool,
    pub(crate) provider_demand_plan_key: Option<FrontendProviderDemandPlanCacheKey>,
    pub(crate) provider_demand_plan_candidate:
        Mutex<Option<frontend_cache::CachedProviderDemandPlan>>,
}

pub(crate) struct CachedModuleDeclarations {
    pub(crate) version: SourceVersion,
    pub(crate) semantic: used_paths::ModuleDeclarations,
}

impl LoaderContext {
    pub(crate) fn conditions(&self) -> ConditionContext {
        ConditionContext {
            target: self.target,
            cpu: self.cpu_features,
            profile: self.profile,
            mode: self.compilation_mode,
        }
    }

    /// Namespace of graph-wide frontend cache entries.
    pub(crate) fn frontend_cache_namespace(&self) -> FrontendCacheNamespace {
        self.frontend_cache_namespace
    }
}

// Tests compile Nia in-process on many threads; they run on the allocator
// the `nia` binary uses.
#[cfg(test)]
nia_alloc::global_allocator!();
