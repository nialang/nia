// SPDX-License-Identifier: GPL-3.0-or-later
//! Stable contracts between source loading and compiler queries.
//!
//! This crate owns the loader-facing data model. The loader produces these
//! facts and the compiler consumes them; neither side needs to depend on the
//! other's orchestration implementation.
//!
//! The contract covers loader facts, provider-demand revisions, loaded module
//! snapshots, loader diagnostics, and frontend cache identities. Both
//! `nia-loader-query` and `nia-compiler-query` depend on it, and the loader
//! never depends on compiler orchestration.

mod frontend_fingerprint;
mod program_diagnostics;

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use nia_defs::PublicSurfaceModuleFacts;
use nia_imports::ModuleGraphSnapshot;
use nia_item_tree::{ActiveModuleItemTree, ModuleItemTree};
use nia_node_id::{NodeOriginTable, NodeStore};
use nia_provider_summary::ProviderSummary;
use nia_query::{QueryResult, QuerySession};
use nia_source::{SourceIdentity, SourcePath, SourceVersion};
use nia_symbol::SymbolId;
use nia_symbol_table::SymbolTable;
use nia_syntax::ParseError;
use nia_target::TargetConfig;
use nia_target_config::{BuildProfile, CompilationMode};
use nia_toolchain::ToolchainIdentityFingerprint;

pub use frontend_fingerprint::*;
pub use nia_provider_summary::{
    ProviderDemand, ProviderFactRevision, ProviderFactRevisionTransition, ProviderRequest,
    ProviderTypeArgument,
};
pub use nia_toolchain::RuntimeSpec;
pub use program_diagnostics::{ProgramDiagnostic, ProgramDiagnosticBundles};

static NEXT_PROVIDER_DEMAND_OWNER: AtomicU64 = AtomicU64::new(1);

/// Identity of one compiler database's provider-demand namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProviderDemandOwner(u64);

impl ProviderDemandOwner {
    /// Allocates an owner unique within this process.
    pub fn new() -> Option<Self> {
        NEXT_PROVIDER_DEMAND_OWNER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .ok()
            .map(Self)
    }
}

/// Independently replaceable producer set belonging to a compiler database.
///
/// The loader's graph input is the union of all live sets. Replacing one set
/// changes that input only when a demand enters or leaves the union, so one
/// compiler database cannot withdraw facts still owned by another producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderDemandSetKind {
    /// Reachability-driven method, trait, and module discoveries.
    Discovery,
    /// Provider facts discovered while checking constant declarations.
    ConstDeclarations,
    /// Demands returned by a complete all-module check.
    ProgramCheck,
    /// Demands returned by an entry-reachable check.
    EntryCheck,
    /// Demands returned by complete code generation.
    Codegen,
    /// Demands returned by code-generation preparation.
    CodegenPreparation,
    /// Demands observed by individual editor semantic queries.
    Interactive,
    /// Demands restored from a persisted provider-demand plan.
    CachedPlan,
}

/// Ownership key for one complete provider-demand set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderDemandSetId {
    owner: ProviderDemandOwner,
    kind: ProviderDemandSetKind,
}

impl ProviderDemandSetId {
    /// Associates a producer kind with its compiler database owner.
    pub const fn new(owner: ProviderDemandOwner, kind: ProviderDemandSetKind) -> Self {
        Self { owner, kind }
    }

    /// Returns the compiler database that owns this set.
    pub const fn owner(self) -> ProviderDemandOwner {
        self.owner
    }
}

/// Returns whether any program diagnostic has error severity.
pub fn has_error_diagnostics(diagnostics: &[ProgramDiagnostic]) -> bool {
    diagnostics.iter().any(ProgramDiagnostic::is_error)
}

/// Loader item-tree projection required by a compiler query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActiveModuleItemTreeFactKind {
    /// Items contributing to one signature family.
    Signature(nia_item_tree::SignatureItemSet),
    /// Items required to evaluate constant signatures.
    ConstSignature,
    /// Complete target-active module tree.
    Full,
}

/// Immutable provider-demand facts and their revision lineage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFactSnapshot {
    revision: ProviderFactRevision,
    reset_revision: ProviderFactRevision,
    demands: std::collections::HashSet<ProviderDemand>,
}

impl ProviderFactSnapshot {
    /// Creates a snapshot and verifies that its reset revision shares a lineage.
    pub fn new(
        revision: ProviderFactRevision,
        reset_revision: ProviderFactRevision,
        demands: impl IntoIterator<Item = ProviderDemand>,
    ) -> nia_ice::IceResult<Self> {
        if !matches!(
            revision.transition_from(reset_revision),
            ProviderFactRevisionTransition::Unchanged | ProviderFactRevisionTransition::Advanced
        ) {
            return Err(nia_ice::Ice::new(
                "provider fact reset revision must belong to the current lineage",
            ));
        }
        Ok(Self {
            revision,
            reset_revision,
            demands: demands.into_iter().collect(),
        })
    }

    /// Creates an empty snapshot at `revision`.
    pub fn empty(revision: ProviderFactRevision) -> Self {
        Self {
            revision,
            reset_revision: revision,
            demands: std::collections::HashSet::new(),
        }
    }

    /// Returns the current provider-fact revision.
    pub fn revision(&self) -> ProviderFactRevision {
        self.revision
    }

    /// Returns the revision at which the current demand set was reset.
    pub fn reset_revision(&self) -> ProviderFactRevision {
        self.reset_revision
    }

    /// Returns the deduplicated provider demands in this snapshot.
    pub fn demands(&self) -> &std::collections::HashSet<ProviderDemand> {
        &self.demands
    }
}

/// Effect of applying a compiler provider-demand batch to the loader graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderGraphUpdate {
    /// No loader facts changed.
    Stable,
    /// Provider discovery changed the graph.
    Changed {
        /// Whether already resolved body facts must be recomputed.
        invalidates_resolved_body_facts: bool,
    },
}

/// Loader-owned facts consumed by the incremental compiler database.
pub trait LoaderFactProvider: Send + Sync {
    fn query_session(&self) -> Option<QuerySession>;
    /// Whether semantic queries may consume declarations recovered from invalid syntax.
    fn recovers_declarations(&self) -> bool {
        false
    }
    fn provider_facts(&self) -> QueryResult<ProviderFactSnapshot>;
    fn replace_provider_demand_set(
        &self,
        set: ProviderDemandSetId,
        demands: Vec<ProviderDemand>,
    ) -> QueryResult<ProviderGraphUpdate>;
    fn extend_provider_demand_set(
        &self,
        set: ProviderDemandSetId,
        demands: Vec<ProviderDemand>,
    ) -> QueryResult<ProviderGraphUpdate>;
    fn release_provider_demand_owner(
        &self,
        _owner: ProviderDemandOwner,
    ) -> QueryResult<ProviderGraphUpdate> {
        Ok(ProviderGraphUpdate::Stable)
    }
    fn settle_provider_demands(
        &self,
        _owner: ProviderDemandOwner,
    ) -> QueryResult<ProviderGraphUpdate> {
        Ok(ProviderGraphUpdate::Stable)
    }
    /// Transfers replayed provider facts to a compiler whose check certificate
    /// matches the exact source, graph and demand snapshot.
    fn accept_provider_demand_plan(&self, _owner: ProviderDemandOwner) -> QueryResult<()> {
        Ok(())
    }
    fn node_store(&self) -> NodeStore;
    /// Advances when a source change can alter another module's executable facts,
    /// including disk invalidation. The edited module also has its own source version.
    /// Snapshot providers without tracked source transitions can omit this revision.
    fn source_grammar_revision(&self) -> QueryResult<Option<u64>> {
        Ok(None)
    }
    fn module_graph(&self) -> QueryResult<ModuleGraphSnapshot>;
    fn loaded_module_source_identities(&self) -> QueryResult<Vec<SourceIdentity>>;
    fn module_path(&self, module_id: nia_ids::ModuleId) -> QueryResult<Option<SourcePath>>;
    fn module_source_version(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<SourceVersion>>;
    fn module_source_fingerprint(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<(SourceContentFingerprint, usize)>>;
    /// Source identity with runtime bodies elided for consumers of foreign
    /// declarations. Providers that lack clean syntax return no projection.
    fn module_dependency_declarations_fingerprint(
        &self,
        _module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<(SourceContentFingerprint, usize)>> {
        Ok(None)
    }
    fn module_source_text(&self, _module_id: nia_ids::ModuleId) -> QueryResult<Option<Arc<str>>> {
        Ok(None)
    }
    fn module_provider_summary(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<ProviderSummary>>;
    /// Returns the active trait and extension function names of one module.
    fn module_extension_function_names(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<Vec<SymbolId>>> {
        Ok(self
            .active_module_item_tree(module_id, ActiveModuleItemTreeFactKind::Full)?
            .map(|tree| tree.extension_function_names()))
    }
    fn module_public_surface_facts(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<PublicSurfaceModuleFacts>> {
        let Some(tree) =
            self.active_module_item_tree(module_id, ActiveModuleItemTreeFactKind::Full)?
        else {
            return Ok(None);
        };
        let defs = nia_defs::collect_module_defs_from_active_item_tree_with_node_store_and_symbols(
            module_id,
            &tree,
            &self.node_store(),
            &self.symbols(),
        )?;
        Ok(Some(PublicSurfaceModuleFacts::from_defs(&defs)))
    }
    fn module_origins(&self, module_id: nia_ids::ModuleId) -> QueryResult<Option<NodeOriginTable>>;
    fn module_parse_errors(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<Vec<ParseError>>>;
    fn module_using_imports(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<Vec<UsingImportFact>>>;
    fn module_item_tree(&self, module_id: nia_ids::ModuleId)
    -> QueryResult<Option<ModuleItemTree>>;
    fn active_module_item_tree(
        &self,
        module_id: nia_ids::ModuleId,
        kind: ActiveModuleItemTreeFactKind,
    ) -> QueryResult<Option<ActiveModuleItemTree>>;
    fn load_diagnostics(&self) -> QueryResult<ProgramDiagnosticBundles>;
    fn symbols(&self) -> SymbolTable;
    fn target(&self) -> TargetConfig;
    /// Features `hasFeature` reported while pruning this program. It has no
    /// default: assuming the baseline would silently ignore `--cpu`.
    fn cpu_features(&self) -> nia_target::CpuFeatures;
    fn profile(&self) -> BuildProfile {
        BuildProfile::default()
    }
    fn compilation_mode(&self) -> CompilationMode {
        CompilationMode::default()
    }
    fn runtime(&self) -> RuntimeSpec;
    fn toolchain_identity(&self) -> ToolchainIdentityFingerprint {
        ToolchainIdentityFingerprint::current()
    }
}

/// Complete loader snapshot usable as an untracked compiler input.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedProgram {
    pub graph: ModuleGraphSnapshot,
    pub provider_fact_revision: ProviderFactRevision,
    pub symbols: SymbolTable,
    pub target: TargetConfig,
    pub cpu_features: nia_target::CpuFeatures,
    pub profile: BuildProfile,
    pub compilation_mode: CompilationMode,
    pub runtime: RuntimeSpec,
    pub toolchain_identity: ToolchainIdentityFingerprint,
    pub modules: Vec<LoadedModule>,
    pub diagnostics: Vec<ProgramDiagnostic>,
}

impl LoaderFactProvider for LoadedProgram {
    fn query_session(&self) -> Option<QuerySession> {
        None
    }
    fn provider_facts(&self) -> QueryResult<ProviderFactSnapshot> {
        Ok(ProviderFactSnapshot::empty(self.provider_fact_revision))
    }
    fn replace_provider_demand_set(
        &self,
        _set: ProviderDemandSetId,
        _demands: Vec<ProviderDemand>,
    ) -> QueryResult<ProviderGraphUpdate> {
        Ok(ProviderGraphUpdate::Stable)
    }
    fn extend_provider_demand_set(
        &self,
        _set: ProviderDemandSetId,
        _demands: Vec<ProviderDemand>,
    ) -> QueryResult<ProviderGraphUpdate> {
        Ok(ProviderGraphUpdate::Stable)
    }
    fn node_store(&self) -> NodeStore {
        self.modules
            .first()
            .map(|module| module.origins.node_store().clone())
            .unwrap_or_default()
    }
    fn module_graph(&self) -> QueryResult<ModuleGraphSnapshot> {
        Ok(self.graph.clone())
    }
    fn loaded_module_source_identities(&self) -> QueryResult<Vec<SourceIdentity>> {
        Ok(self
            .modules
            .iter()
            .map(|module| module.source_identity.clone())
            .collect())
    }
    fn module_path(&self, module_id: nia_ids::ModuleId) -> QueryResult<Option<SourcePath>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.path.clone()))
    }
    fn module_source_version(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<SourceVersion>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.source_version))
    }
    fn module_source_fingerprint(
        &self,
        _module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<(SourceContentFingerprint, usize)>> {
        Ok(None)
    }
    fn module_source_text(&self, module_id: nia_ids::ModuleId) -> QueryResult<Option<Arc<str>>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.source_text.clone()))
    }
    fn module_provider_summary(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<ProviderSummary>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.provider_summary.clone()))
    }
    fn module_origins(&self, module_id: nia_ids::ModuleId) -> QueryResult<Option<NodeOriginTable>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.origins.clone()))
    }
    fn module_parse_errors(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<Vec<ParseError>>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.parse_errors.clone()))
    }
    fn module_using_imports(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<Vec<UsingImportFact>>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.using_imports.clone()))
    }
    fn module_item_tree(
        &self,
        module_id: nia_ids::ModuleId,
    ) -> QueryResult<Option<ModuleItemTree>> {
        Ok(self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| module.item_tree.clone()))
    }
    fn active_module_item_tree(
        &self,
        module_id: nia_ids::ModuleId,
        kind: ActiveModuleItemTreeFactKind,
    ) -> QueryResult<Option<ActiveModuleItemTree>> {
        let Some(tree) = self
            .modules
            .iter()
            .find(|module| module.id == module_id)
            .map(|module| &module.active_item_tree)
        else {
            return Ok(None);
        };
        Ok(Some(match kind {
            ActiveModuleItemTreeFactKind::Signature(set) => tree.signature_items(set),
            ActiveModuleItemTreeFactKind::ConstSignature => tree.const_signature_items(),
            ActiveModuleItemTreeFactKind::Full => tree.clone(),
        }))
    }
    fn load_diagnostics(&self) -> QueryResult<ProgramDiagnosticBundles> {
        Ok(ProgramDiagnosticBundles::from_diagnostics(
            self.diagnostics.clone(),
        )?)
    }
    fn symbols(&self) -> SymbolTable {
        self.symbols.clone()
    }
    fn target(&self) -> TargetConfig {
        self.target
    }
    fn cpu_features(&self) -> nia_target::CpuFeatures {
        self.cpu_features
    }
    fn profile(&self) -> BuildProfile {
        self.profile
    }
    fn compilation_mode(&self) -> CompilationMode {
        self.compilation_mode
    }
    fn runtime(&self) -> RuntimeSpec {
        self.runtime.clone()
    }
    fn toolchain_identity(&self) -> ToolchainIdentityFingerprint {
        self.toolchain_identity
    }
}

/// Loaded source/module facts for one module.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedModule {
    pub id: nia_ids::ModuleId,
    pub path: SourcePath,
    pub source_identity: SourceIdentity,
    pub source_version: SourceVersion,
    pub source_text: Arc<str>,
    pub item_tree: ModuleItemTree,
    pub active_item_tree: ActiveModuleItemTree,
    pub provider_summary: ProviderSummary,
    pub origins: NodeOriginTable,
    pub parse_errors: Vec<ParseError>,
    pub using_imports: Vec<UsingImportFact>,
}

/// An explicit `using` name of a program-tree module.
///
/// The loader owns reference collection. An import whose name nothing
/// references may still make extension methods visible, which only body
/// checking can tell, so the compiler decides whether it is unused and owns
/// the warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingImportFact {
    /// Name exposed to the local scope, including an alias.
    pub name: nia_symbol::SymbolId,
    /// Span of the selected name or alias.
    pub name_span: nia_span::Span,
    /// Whether a path in the module names the import.
    pub referenced: bool,
    /// The module the import names, when it names one: its extensions, and
    /// those it re-exports or publishes, are visible with the import.
    pub module: Option<nia_ids::ModuleId>,
    /// The provider modules that method demands selected by searching this
    /// import.
    pub demand_providers: Vec<nia_ids::ModuleId>,
}
