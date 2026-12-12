use nia_ast::FunctionItem;
use nia_compat::formats::FRONTEND_CACHE;
use nia_ids::DefId;
use nia_imports::{ModuleMap, StableModuleKey};
use nia_item_tree::{ItemTreeNodeKind, ModuleItemTree, SignatureItemSet};
use nia_query::{FingerprintDomain, QueryFingerprint, QueryFingerprintBuilder};
use nia_source::SourceIdentity;
use nia_symbol::SymbolSet;
use nia_target::TargetConfig;

use nia_toolchain::RuntimeSpec;

const SOURCE_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.source");
const SIGNATURE_TYPE_RESOLUTION_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.signature-type-resolution");
const SIGNATURE_TYPE_LOWERING_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.signature-type-lowering");
const SIGNATURE_ITEM_SIGNATURES_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.signature-item-signatures");
const EXTENSION_VALIDATION_DIAGNOSTICS_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.extension-validation-diagnostics");
const EXECUTABLE_VALUE_REF_EDGES_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.executable-value-ref-edges");
const CHECK_CERTIFICATE_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.check-certificate");
const SYNTAX_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.syntax");
const ITEM_SIGNATURE_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.item-signature");
const PROVIDER_SUMMARY_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.provider-summary");
const PUBLIC_SURFACE_FACTS_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.public-surface-facts");
const FACADE_FACTS_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.facade-facts");
const MODULE_DEPENDENCIES_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.module-dependencies");
const PROVIDER_DEMAND_PLAN_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-key.provider-demand-plan");
const CACHE_NAMESPACE_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.cache-namespace");
const SOURCE_CONTENT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.source-content");
const PROGRAM_SOURCES_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.program-sources");
const MODULE_MAP_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.frontend.module-map");
const MODULE_ROOT_NAMES_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.module-root-names");
const LOSSLESS_SYNTAX_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.lossless-syntax");
const DEPENDENCY_DECLARATIONS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.dependency-declarations");
const SIGNATURE_INPUTS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.signature-inputs");
const ITEM_SIGNATURE_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.item-signature");

macro_rules! frontend_fingerprint {
    ($name:ident) => {
        #[doc = concat!("Stable two-lane `", stringify!($name), "` identity.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(QueryFingerprint);

        impl $name {
            /// Reconstructs the persisted identity from its two lanes.
            pub const fn from_parts(parts: [u64; 2]) -> Self {
                Self(QueryFingerprint::from_parts(parts))
            }

            /// Returns the two lanes for persistence and cache paths.
            pub const fn parts(self) -> [u64; 2] {
                self.0.parts()
            }
        }
    };
}

frontend_fingerprint!(SourceContentFingerprint);
frontend_fingerprint!(SyntaxFingerprint);
frontend_fingerprint!(ItemSignatureFingerprint);
frontend_fingerprint!(FrontendCacheNamespace);
frontend_fingerprint!(FrontendModuleMapFingerprint);
frontend_fingerprint!(FrontendModuleRootNamesFingerprint);
frontend_fingerprint!(FrontendProgramSourceFingerprint);
frontend_fingerprint!(FrontendCheckInputFingerprint);

/// Program scope certified by a persisted frontend check result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FrontendCheckScope {
    /// Every loaded module was checked.
    AllModules,
    /// Only the entry-reachable program scope was checked.
    Entry,
}

impl FrontendCheckScope {
    pub const fn tag(self) -> u8 {
        match self {
            Self::AllModules => 0,
            Self::Entry => 1,
        }
    }
}

macro_rules! frontend_cache_key {
    ($name:ident, $fingerprint:ident, $domain:ident) => {
        #[doc = concat!("Stable module-qualified `", stringify!($name), "`.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(QueryFingerprint);

        impl $name {
            /// Derives the key from cache namespace, stable module, and product input.
            pub fn new(
                namespace: FrontendCacheNamespace,
                module: &StableModuleKey,
                fingerprint: $fingerprint,
            ) -> Self {
                let mut builder = QueryFingerprintBuilder::new($domain);
                write_frontend_cache_key(&mut builder, namespace, module, fingerprint.parts());
                Self(builder.finish())
            }

            /// Reconstructs the persisted key from its two lanes.
            pub const fn from_parts(parts: [u64; 2]) -> Self {
                Self(QueryFingerprint::from_parts(parts))
            }

            /// Returns the two lanes for persistence and cache paths.
            pub const fn parts(self) -> [u64; 2] {
                self.0.parts()
            }
        }
    };
}

frontend_cache_key!(
    FrontendSourceCacheKey,
    SourceContentFingerprint,
    SOURCE_CACHE_KEY_DOMAIN
);

/// Cache key for one module's signature type-resolution product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendSignatureTypeResolutionCacheKey(QueryFingerprint);

impl FrontendSignatureTypeResolutionCacheKey {
    /// Derives a key from namespace, module, signature set, and program sources.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        set: SignatureItemSet,
        program_sources: FrontendProgramSourceFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(SIGNATURE_TYPE_RESOLUTION_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, program_sources.parts());
        builder.write_u8(signature_item_set_tag(set));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key for one module's signature type-lowering product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendSignatureTypeLoweringCacheKey(QueryFingerprint);

impl FrontendSignatureTypeLoweringCacheKey {
    /// Derives a key from namespace, module, signature set, and program sources.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        set: SignatureItemSet,
        program_sources: FrontendProgramSourceFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(SIGNATURE_TYPE_LOWERING_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, program_sources.parts());
        builder.write_u8(signature_item_set_tag(set));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key for one module's computed item signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendSignatureItemSignaturesCacheKey(QueryFingerprint);

impl FrontendSignatureItemSignaturesCacheKey {
    /// Derives a key from namespace, module, signature set, and program sources.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        set: SignatureItemSet,
        program_sources: FrontendProgramSourceFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(SIGNATURE_ITEM_SIGNATURES_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, program_sources.parts());
        builder.write_u8(signature_item_set_tag(set));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key for extension validation diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendExtensionValidationDiagnosticsCacheKey(QueryFingerprint);

impl FrontendExtensionValidationDiagnosticsCacheKey {
    /// Derives a key from namespace, stable module, and program sources.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        program_sources: FrontendProgramSourceFingerprint,
    ) -> Self {
        let mut builder =
            QueryFingerprintBuilder::new(EXTENSION_VALIDATION_DIAGNOSTICS_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, program_sources.parts());
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key for one executable body's value-reference edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendExecutableValueRefEdgesCacheKey(QueryFingerprint);

impl FrontendExecutableValueRefEdgesCacheKey {
    /// Derives a key from namespace, module, body owner, and program sources.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        owner: DefId,
        program_sources: FrontendProgramSourceFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(EXECUTABLE_VALUE_REF_EDGES_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, program_sources.parts());
        builder.write_u64(owner.0);
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key certifying a checked frontend input scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendCheckCertificateCacheKey(QueryFingerprint);

impl FrontendCheckCertificateCacheKey {
    /// Derives a key from namespace, entry module, complete input, and scope.
    pub fn new(
        namespace: FrontendCacheNamespace,
        entry: &StableModuleKey,
        input: FrontendCheckInputFingerprint,
        scope: FrontendCheckScope,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(CHECK_CERTIFICATE_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, entry, input.parts());
        builder.write_u8(scope.tag());
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}
frontend_cache_key!(
    FrontendSyntaxCacheKey,
    SyntaxFingerprint,
    SYNTAX_CACHE_KEY_DOMAIN
);
frontend_cache_key!(
    FrontendItemSignatureCacheKey,
    ItemSignatureFingerprint,
    ITEM_SIGNATURE_CACHE_KEY_DOMAIN
);
frontend_cache_key!(
    FrontendProviderSummaryCacheKey,
    ItemSignatureFingerprint,
    PROVIDER_SUMMARY_CACHE_KEY_DOMAIN
);
frontend_cache_key!(
    FrontendPublicSurfaceFactsCacheKey,
    SourceContentFingerprint,
    PUBLIC_SURFACE_FACTS_CACHE_KEY_DOMAIN
);

/// Cache key for module facade facts and their source-local root names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendFacadeFactsCacheKey(QueryFingerprint);

impl FrontendFacadeFactsCacheKey {
    /// Derives the key from namespace, module signature, and root names.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        item_signature: ItemSignatureFingerprint,
        root_names: FrontendModuleRootNamesFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(FACADE_FACTS_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, item_signature.parts());
        builder.write_fingerprint(QueryFingerprint::from_parts(root_names.parts()));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Cache key for module dependency facts and their source-local root names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendModuleDependenciesCacheKey(QueryFingerprint);

impl FrontendModuleDependenciesCacheKey {
    /// Derives the key from namespace, source, and root names.
    pub fn new(
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: SourceContentFingerprint,
        root_names: FrontendModuleRootNamesFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(MODULE_DEPENDENCIES_CACHE_KEY_DOMAIN);
        write_frontend_cache_key(&mut builder, namespace, module, source.parts());
        builder.write_fingerprint(QueryFingerprint::from_parts(root_names.parts()));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

/// Logical bucket for an entry program's provider-demand discovery plans.
/// Independent trees can share this identity; persisted records must also
/// identify and validate their complete source snapshots before reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrontendProviderDemandPlanCacheKey(QueryFingerprint);

impl FrontendProviderDemandPlanCacheKey {
    /// Derives the key from namespace, entry, module map, and used-path policy.
    pub fn new(
        namespace: FrontendCacheNamespace,
        entry: &SourceIdentity,
        module_map: FrontendModuleMapFingerprint,
        package_root_used_paths: bool,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(PROVIDER_DEMAND_PLAN_CACHE_KEY_DOMAIN);
        builder.write_fingerprint(QueryFingerprint::from_parts(namespace.parts()));
        builder.write_str(entry.normalized_path());
        builder.write_fingerprint(QueryFingerprint::from_parts(module_map.parts()));
        builder.write_u8(u8::from(package_root_used_paths));
        Self(builder.finish())
    }

    /// Reconstructs the persisted key from its two lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(QueryFingerprint::from_parts(parts))
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0.parts()
    }
}

impl FrontendCacheNamespace {
    /// Qualifies facts derived from a single source and its pruning conditions.
    /// Runtime selection contributes through the source and, for lexical
    /// dependency facts, the root names of that source.
    pub fn for_source_facts(
        conditions: nia_target_config::ConditionContext,
        toolchain: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Self {
        Self::for_inputs(
            &conditions.target,
            conditions.cpu,
            RuntimeSpec::Bare,
            conditions.profile,
            conditions.mode,
            toolchain,
        )
    }

    /// Derives a namespace for the current toolchain at the target's baseline
    /// CPU, the default profile, and normal compilation. Code that loads with
    /// any other inputs must use [`Self::for_inputs`].
    pub fn at_baseline_cpu(target: &TargetConfig, runtime: RuntimeSpec) -> Self {
        Self::for_inputs(
            target,
            nia_target::CpuFeatures::baseline(*target),
            runtime,
            nia_target_config::BuildProfile::default(),
            nia_target_config::CompilationMode::Normal,
            nia_toolchain::ToolchainIdentityFingerprint::current(),
        )
    }

    /// Derives a namespace from every input that changes frontend results:
    /// the toolchain, the target and the CPU features conditions test, the
    /// runtime, the profile, and the compilation mode.
    pub fn for_inputs(
        target: &TargetConfig,
        cpu: nia_target::CpuFeatures,
        runtime: RuntimeSpec,
        profile: nia_target_config::BuildProfile,
        mode: nia_target_config::CompilationMode,
        toolchain: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Self {
        let mut builder = QueryFingerprintBuilder::new(CACHE_NAMESPACE_DOMAIN);
        builder.write_u64(u64::from(FRONTEND_CACHE.protocol_epoch));
        for part in toolchain.parts() {
            builder.write_u64(part);
        }
        // The canonical name determines every derived target fact.
        builder.write_str(&target.name());
        builder.write_u64(u64::from(cpu.bits()));
        match runtime {
            RuntimeSpec::Bare => builder.write_u8(0),
            RuntimeSpec::Source(runtime) => {
                builder.write_u8(1);
                builder.write_str(&runtime.package().root_identity());
                builder.write_str(runtime.entry_point().module_identity());
                builder.write_str(runtime.entry_point().definition_name());
                builder.write_str(runtime.entry_point().linker_symbol());
                builder.write_u64(runtime.required_exports().len() as u64);
                for export in runtime.required_exports() {
                    builder.write_str(export.module_identity());
                    builder.write_str(export.definition_name());
                }
            }
        }
        builder.write_u8(match profile {
            nia_target_config::BuildProfile::Debug => 0,
            nia_target_config::BuildProfile::Release => 1,
        });
        builder.write_u8(match mode {
            nia_target_config::CompilationMode::Normal => 0,
            nia_target_config::CompilationMode::Test => 1,
        });
        Self(builder.finish())
    }
}

fn write_frontend_cache_key(
    builder: &mut QueryFingerprintBuilder,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    fingerprint: [u64; 2],
) {
    builder.write_fingerprint(QueryFingerprint::from_parts(namespace.parts()));
    builder.write_str(module.source_identity().normalized_path());
    builder.write_fingerprint(QueryFingerprint::from_parts(fingerprint));
}

/// Fingerprints exact UTF-8 source bytes.
pub fn source_content_fingerprint(source: &str) -> SourceContentFingerprint {
    let mut builder = QueryFingerprintBuilder::new(SOURCE_CONTENT_DOMAIN);
    builder.write_bytes(source.as_bytes());
    SourceContentFingerprint(builder.finish())
}

/// Fingerprints a path-sorted complete module source manifest.
pub fn frontend_program_source_fingerprint<'a>(
    sources: impl IntoIterator<Item = (&'a StableModuleKey, SourceContentFingerprint, usize)>,
) -> FrontendProgramSourceFingerprint {
    let mut sources = sources.into_iter().collect::<Vec<_>>();
    sources.sort_unstable_by(|left, right| {
        left.0
            .source_identity()
            .normalized_path()
            .cmp(right.0.source_identity().normalized_path())
    });
    let mut builder = QueryFingerprintBuilder::new(PROGRAM_SOURCES_DOMAIN);
    builder.write_u64(sources.len() as u64);
    for (module, source, len) in sources {
        builder.write_str(module.source_identity().normalized_path());
        builder.write_fingerprint(QueryFingerprint::from_parts(source.parts()));
        builder.write_u64(len as u64);
    }
    FrontendProgramSourceFingerprint(builder.finish())
}

fn signature_item_set_tag(set: SignatureItemSet) -> u8 {
    match set {
        SignatureItemSet::Functions => 0,
        SignatureItemSet::ExtensionFunctions => 1,
        SignatureItemSet::Values => 2,
        SignatureItemSet::Types => 3,
        SignatureItemSet::Traits => 4,
    }
}

/// Fingerprints module mappings independently of allocation and insertion order.
pub fn frontend_module_map_fingerprint(module_map: &ModuleMap) -> FrontendModuleMapFingerprint {
    let mut entries = module_map
        .entries()
        .map(|(name, path)| (name.raw(), path.identity()))
        .collect::<Vec<_>>();
    entries.sort_unstable_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.normalized_path().cmp(right.1.normalized_path()))
    });
    let mut builder = QueryFingerprintBuilder::new(MODULE_MAP_DOMAIN);
    builder.write_u64(entries.len() as u64);
    for (name, path) in entries {
        builder.write_u64(name);
        builder.write_str(path.normalized_path());
    }
    let scopes = module_map.scopes().collect::<Vec<_>>();
    builder.write_u64(scopes.len() as u64);
    for (prefix, scope) in scopes {
        builder.write_str(prefix);
        let mut entries = scope.collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(name, _)| name.raw());
        builder.write_u64(entries.len() as u64);
        for (name, path) in entries {
            builder.write_u64(name.raw());
            builder.write_str(path.identity_ref().normalized_path());
        }
    }
    FrontendModuleMapFingerprint(builder.finish())
}

/// Fingerprints the names used to classify module paths before graph resolution.
pub fn frontend_module_root_names_fingerprint(
    roots: &SymbolSet,
) -> FrontendModuleRootNamesFingerprint {
    let mut names = roots.iter().map(|name| name.raw()).collect::<Vec<_>>();
    names.sort_unstable();
    let mut builder = QueryFingerprintBuilder::new(MODULE_ROOT_NAMES_DOMAIN);
    builder.write_u64(names.len() as u64);
    for name in names {
        builder.write_u64(name);
    }
    FrontendModuleRootNamesFingerprint(builder.finish())
}

/// Fingerprints lossless syntax by its exact source text.
///
/// The lossless tree is a pure function of its text, so the text is the
/// complete syntax identity.
pub fn syntax_fingerprint(source: &str) -> SyntaxFingerprint {
    let mut builder = QueryFingerprintBuilder::new(LOSSLESS_SYNTAX_DOMAIN);
    builder.write_bytes(source.as_bytes());
    SyntaxFingerprint(builder.finish())
}

/// Other modules refer to definitions by stable identity. Preserve const
/// bodies because evaluating them can affect a declaration.
pub fn dependency_declarations_fingerprint(
    source: &str,
    tree: &ModuleItemTree,
) -> Option<(SourceContentFingerprint, usize)> {
    let mut builder = QueryFingerprintBuilder::new(DEPENDENCY_DECLARATIONS_DOMAIN);
    let len = write_declarations(&mut builder, source, tree, |function| !function.is_const)?;
    Some((SourceContentFingerprint(builder.finish()), len))
}

/// A signature product contains positions in its own source. Combine the
/// shared declaration manifest with its owner's exact bytes in constant time.
pub fn signature_inputs_fingerprint(
    declarations: FrontendProgramSourceFingerprint,
    resolution_graph: QueryFingerprint,
    owner: SourceContentFingerprint,
    len: usize,
) -> FrontendProgramSourceFingerprint {
    let mut builder = QueryFingerprintBuilder::new(SIGNATURE_INPUTS_DOMAIN);
    builder.write_fingerprint(declarations.0);
    builder.write_fingerprint(resolution_graph);
    builder.write_fingerprint(owner.0);
    builder.write_u64(len as u64);
    FrontendProgramSourceFingerprint(builder.finish())
}

/// Fingerprints module syntax while excluding function body ranges.
pub fn item_signature_fingerprint(
    source: &str,
    item_tree: &ModuleItemTree,
) -> ItemSignatureFingerprint {
    let mut builder = QueryFingerprintBuilder::new(ITEM_SIGNATURE_DOMAIN);
    if write_declarations(&mut builder, source, item_tree, |_| true).is_none() {
        return recovered_item_signature_fingerprint(source);
    }
    ItemSignatureFingerprint(builder.finish())
}

fn write_declarations(
    builder: &mut QueryFingerprintBuilder,
    source: &str,
    item_tree: &ModuleItemTree,
    omit_body: impl Fn(&FunctionItem) -> bool,
) -> Option<usize> {
    let mut body_spans = Vec::new();
    let mut collect = |function: &FunctionItem| {
        if omit_body(function)
            && let Some(body) = &function.body
        {
            body_spans.push(body.span);
        }
    };
    for item in item_tree.items.iter() {
        match &item.kind {
            ItemTreeNodeKind::Function(function) => collect(function),
            ItemTreeNodeKind::Trait(item_trait) => {
                for method in &item_trait.methods {
                    collect(&method.function);
                }
            }
            ItemTreeNodeKind::Extend(extend) => {
                for method in &extend.methods {
                    collect(&method.function);
                }
            }
            ItemTreeNodeKind::Module(_)
            | ItemTreeNodeKind::Using(_)
            | ItemTreeNodeKind::Struct(_)
            | ItemTreeNodeKind::Union(_)
            | ItemTreeNodeKind::Enum(_)
            | ItemTreeNodeKind::TypeAlias(_)
            | ItemTreeNodeKind::Binding(_) => {}
        }
    }
    body_spans.sort_unstable_by_key(|span| (span.start, span.end));

    let mut cursor = 0;
    let mut len = source.len();
    for span in body_spans {
        let prefix = source.get(cursor..span.start)?;
        let body = source.get(span.start..span.end)?;
        if !body.starts_with('{') || !body.ends_with('}') {
            return None;
        }
        builder.write_bytes(prefix.as_bytes());
        builder.write_u8(1);
        cursor = span.end;
        len -= body.len();
    }
    builder.write_bytes(source.get(cursor..)?.as_bytes());
    Some(len)
}

fn recovered_item_signature_fingerprint(source: &str) -> ItemSignatureFingerprint {
    // A stale item tree must not abort cache-key computation. The marker keeps
    // malformed-span recovery distinct from the normal body-elision stream.
    let mut builder = QueryFingerprintBuilder::new(ITEM_SIGNATURE_DOMAIN);
    builder.write_u8(0xff);
    builder.write_bytes(source.as_bytes());
    ItemSignatureFingerprint(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_imports::StableModuleKey;
    use nia_span::Span;

    fn test_target() -> TargetConfig {
        TargetConfig::parse("x86_64-unknown-linux").unwrap()
    }

    #[test]
    fn runtime_export_module_and_definition_partition_the_cache_namespace() {
        let target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        let namespace = |module, definition| {
            let runtime = RuntimeSpec::source_from_package(
                &nia_toolchain::ToolchainPackage::new("runtime", "runtime", "root.nia"),
                &target,
                [nia_toolchain::RuntimeExport::new(module, definition)],
            )
            .expect("Windows runtime");
            FrontendCacheNamespace::at_baseline_cpu(&target, runtime)
        };
        let original = namespace("toolchain:/runtime/probe.nia", "__chkstk");
        assert_ne!(
            original,
            namespace("toolchain:/runtime/other.nia", "__chkstk")
        );
        assert_ne!(original, namespace("toolchain:/runtime/probe.nia", "other"));
        assert_ne!(
            original,
            FrontendCacheNamespace::at_baseline_cpu(&target, RuntimeSpec::Bare)
        );
    }
    use nia_source::SourceIdentity;
    use nia_source::SourcePath;

    #[test]
    fn source_and_syntax_fingerprints_are_domain_separated() {
        let source = "fun main() i32 { 0 }";
        assert_eq!(syntax_fingerprint(source), syntax_fingerprint(source));
        assert_ne!(
            source_content_fingerprint(source).parts(),
            syntax_fingerprint(source).parts()
        );
        assert_eq!(std::mem::size_of::<SourceContentFingerprint>(), 16);
        assert_eq!(std::mem::size_of::<SyntaxFingerprint>(), 16);
        assert_eq!(std::mem::size_of::<ItemSignatureFingerprint>(), 16);
    }

    #[test]
    fn item_signature_fingerprint_excludes_function_and_method_bodies() {
        let before = signature_fingerprint(
            r#"
fun main(value: i32) i32 { value + 1 }
trait Value {
    fun get(self) i32 { 1 }
}
extend Value {
    fun twice(self) i32 { self.get() * 2 }
}
"#,
        );
        let body_edit = signature_fingerprint(
            r#"
fun main(value: i32) i32 { value + 200 }
trait Value {
    fun get(self) i32 { 99 }
}
extend Value {
    fun twice(self) i32 { self.get() * 400 }
}
"#,
        );
        let signature_edit = signature_fingerprint(
            r#"
fun main(value: i64) i32 { value + 200 }
trait Value {
    fun get(self) i32 { 99 }
}
extend Value {
    fun twice(self) i32 { self.get() * 400 }
}
"#,
        );

        assert_eq!(before, body_edit);
        assert_ne!(before, signature_edit);
    }

    #[test]
    fn item_signature_fingerprint_recovers_malformed_body_spans() {
        let source = "fun main() i32 { 1 }";
        let (module, errors) = nia_parser::parse_module(source);
        assert!(errors.is_empty(), "{errors:?}");
        let mut malformed_module = module.clone();
        if let ItemTreeNodeKind::Function(function) = &mut malformed_module.items[0].kind {
            let body = function.body.as_mut().expect("expected function body");
            body.span = Span::new(body.span.end, body.span.start);
        } else {
            panic!("expected function item");
        }
        let mut out_of_bounds_module = malformed_module.clone();
        let item_tree = ModuleItemTree::from_owned_module(malformed_module);
        let recovered = item_signature_fingerprint(source, &item_tree);
        assert_eq!(
            dependency_declarations_fingerprint(source, &item_tree),
            None
        );

        if let ItemTreeNodeKind::Function(function) = &mut out_of_bounds_module.items[0].kind {
            let body = function.body.as_mut().expect("expected function body");
            body.span = Span::new(0, source.len() + 1);
        } else {
            panic!("expected function item");
        }
        let out_of_bounds = item_signature_fingerprint(
            source,
            &ModuleItemTree::from_owned_module(out_of_bounds_module),
        );

        assert_ne!(
            recovered,
            item_signature_fingerprint(source, &ModuleItemTree::from_module(&module))
        );
        assert_eq!(recovered, out_of_bounds);
    }

    #[test]
    fn exact_source_and_syntax_fingerprints_track_body_edits() {
        let before = "fun main() i32 { 1 }";
        let after = "fun main() i32 { 2 }";

        assert_ne!(
            source_content_fingerprint(before),
            source_content_fingerprint(after)
        );
        assert_ne!(syntax_fingerprint(before), syntax_fingerprint(after));
    }

    #[test]
    fn frontend_cache_namespace_covers_toolchain_target_runtime_profile_and_mode() {
        let target = TargetConfig::parse("x86_64-unknown-linux").unwrap();
        let baseline = FrontendCacheNamespace::at_baseline_cpu(&target, RuntimeSpec::Bare);
        let namespaces = nia_target::SUPPORTED_TARGETS
            .iter()
            .map(|target| FrontendCacheNamespace::at_baseline_cpu(target, RuntimeSpec::Bare))
            .collect::<std::collections::HashSet<_>>();

        // Every maintained target owns a distinct namespace.
        assert_eq!(namespaces.len(), nia_target::SUPPORTED_TARGETS.len());
        assert_ne!(
            baseline,
            FrontendCacheNamespace::at_baseline_cpu(
                &target,
                RuntimeSpec::freestanding_from_package(
                    &nia_toolchain::ToolchainPackage::new("runtime", "runtime", "root.nia"),
                    &target,
                )
                .expect("test runtime"),
            )
        );
        assert_ne!(
            baseline,
            FrontendCacheNamespace::for_inputs(
                &target,
                nia_target::CpuFeatures::baseline(target),
                RuntimeSpec::Bare,
                nia_target_config::BuildProfile::Debug,
                nia_target_config::CompilationMode::Normal,
                nia_toolchain::ToolchainIdentityFingerprint::from_parts([9, 11]),
            )
        );
        assert_ne!(
            baseline,
            FrontendCacheNamespace::for_inputs(
                &target,
                nia_target::CpuFeatures::baseline(target),
                RuntimeSpec::Bare,
                nia_target_config::BuildProfile::Release,
                nia_target_config::CompilationMode::Normal,
                nia_toolchain::ToolchainIdentityFingerprint::current(),
            )
        );
        assert_ne!(
            baseline,
            FrontendCacheNamespace::for_inputs(
                &target,
                nia_target::CpuFeatures::baseline(target),
                RuntimeSpec::Bare,
                nia_target_config::BuildProfile::Debug,
                nia_target_config::CompilationMode::Test,
                nia_toolchain::ToolchainIdentityFingerprint::current(),
            )
        );
        assert_eq!(
            baseline,
            FrontendCacheNamespace::from_parts(baseline.parts())
        );
    }

    #[test]
    fn frontend_module_map_fingerprint_is_order_independent_and_path_sensitive() {
        let mut first = ModuleMap::new();
        first
            .insert("beta", SourcePath::new("deps/beta.nia"))
            .expect("insert module map entry");
        first
            .insert("alpha", SourcePath::new("deps/alpha.nia"))
            .expect("insert module map entry");
        let mut reordered = ModuleMap::new();
        reordered
            .insert("alpha", SourcePath::new("deps/alpha.nia"))
            .expect("insert module map entry");
        reordered
            .insert("beta", SourcePath::new("deps/beta.nia"))
            .expect("insert module map entry");
        let mut changed_path = reordered.clone();
        changed_path
            .insert("beta", SourcePath::new("vendor/beta.nia"))
            .expect("insert module map entry");
        let mut changed_name = ModuleMap::new();
        changed_name
            .insert("alpha", SourcePath::new("deps/alpha.nia"))
            .expect("insert module map entry");
        changed_name
            .insert("gamma", SourcePath::new("deps/beta.nia"))
            .expect("insert module map entry");

        let fingerprint = frontend_module_map_fingerprint(&first);
        assert_eq!(fingerprint, frontend_module_map_fingerprint(&reordered));
        assert_ne!(fingerprint, frontend_module_map_fingerprint(&changed_path));
        assert_ne!(fingerprint, frontend_module_map_fingerprint(&changed_name));
        assert_eq!(
            fingerprint,
            FrontendModuleMapFingerprint::from_parts(fingerprint.parts())
        );
        assert_eq!(std::mem::size_of::<FrontendModuleMapFingerprint>(), 16);
    }

    #[test]
    fn check_certificate_key_separates_entry_scope_and_input() {
        let namespace = FrontendCacheNamespace::at_baseline_cpu(&test_target(), RuntimeSpec::Bare);
        let entry = StableModuleKey::from_source_identity(SourceIdentity::new("src/main.nia"));
        let other_entry =
            StableModuleKey::from_source_identity(SourceIdentity::new("src/tool.nia"));
        let input = FrontendCheckInputFingerprint::from_parts([3, 5]);
        let key = FrontendCheckCertificateCacheKey::new(
            namespace,
            &entry,
            input,
            FrontendCheckScope::Entry,
        );

        assert_ne!(
            key,
            FrontendCheckCertificateCacheKey::new(
                namespace,
                &entry,
                input,
                FrontendCheckScope::AllModules,
            )
        );
        assert_ne!(
            key,
            FrontendCheckCertificateCacheKey::new(
                namespace,
                &entry,
                FrontendCheckInputFingerprint::from_parts([3, 7]),
                FrontendCheckScope::Entry,
            )
        );
        assert_ne!(
            key,
            FrontendCheckCertificateCacheKey::new(
                namespace,
                &other_entry,
                input,
                FrontendCheckScope::Entry,
            )
        );
        assert_eq!(
            key,
            FrontendCheckCertificateCacheKey::from_parts(key.parts())
        );
        assert_eq!(std::mem::size_of::<FrontendCheckCertificateCacheKey>(), 16);
    }

    #[test]
    fn provider_demand_plan_key_covers_loader_graph_identity() {
        let namespace = FrontendCacheNamespace::at_baseline_cpu(&test_target(), RuntimeSpec::Bare);
        let entry = SourceIdentity::new("src/main.nia");
        let other_entry = SourceIdentity::new("src/tool.nia");
        let mut module_map = ModuleMap::new();
        module_map
            .insert("dep", SourcePath::new("deps/dep.nia"))
            .expect("insert module map entry");
        let module_map = frontend_module_map_fingerprint(&module_map);
        let key = FrontendProviderDemandPlanCacheKey::new(namespace, &entry, module_map, false);

        assert_ne!(
            key,
            FrontendProviderDemandPlanCacheKey::new(namespace, &other_entry, module_map, false)
        );
        assert_ne!(
            key,
            FrontendProviderDemandPlanCacheKey::new(namespace, &entry, module_map, true)
        );
        assert_eq!(
            key,
            FrontendProviderDemandPlanCacheKey::from_parts(key.parts())
        );
        assert_eq!(
            std::mem::size_of::<FrontendProviderDemandPlanCacheKey>(),
            16
        );
    }

    #[test]
    fn signature_resolution_keys_cover_program_sources_module_and_item_set() {
        let namespace = FrontendCacheNamespace::at_baseline_cpu(&test_target(), RuntimeSpec::Bare);
        let module = StableModuleKey::from_source_identity(SourceIdentity::new("src/main.nia"));
        let dependency =
            StableModuleKey::from_source_identity(SourceIdentity::new("src/dependency.nia"));
        let source = source_content_fingerprint("fun main() i32 { 0 }");
        let dependency_source = source_content_fingerprint("pub struct Value {}");
        let program = frontend_program_source_fingerprint([
            (&module, source, 19),
            (&dependency, dependency_source, 19),
        ]);
        let reordered = frontend_program_source_fingerprint([
            (&dependency, dependency_source, 19),
            (&module, source, 19),
        ]);
        let changed = frontend_program_source_fingerprint([
            (
                &module,
                source_content_fingerprint("fun main() i32 { 1 }"),
                19,
            ),
            (&dependency, dependency_source, 19),
        ]);
        let key = FrontendSignatureTypeResolutionCacheKey::new(
            namespace,
            &module,
            SignatureItemSet::Functions,
            program,
        );
        let lowering_key = FrontendSignatureTypeLoweringCacheKey::new(
            namespace,
            &module,
            SignatureItemSet::Functions,
            program,
        );
        let signatures_key = FrontendSignatureItemSignaturesCacheKey::new(
            namespace,
            &module,
            SignatureItemSet::Functions,
            program,
        );
        let extension_validation_key =
            FrontendExtensionValidationDiagnosticsCacheKey::new(namespace, &module, program);
        let value_ref_edges_key =
            FrontendExecutableValueRefEdgesCacheKey::new(namespace, &module, DefId(7), program);

        assert_eq!(program, reordered);
        assert_ne!(program, changed);
        assert_ne!(
            key,
            FrontendSignatureTypeResolutionCacheKey::new(
                namespace,
                &module,
                SignatureItemSet::Types,
                program,
            )
        );
        assert_ne!(
            key,
            FrontendSignatureTypeResolutionCacheKey::new(
                namespace,
                &dependency,
                SignatureItemSet::Functions,
                program,
            )
        );
        assert_ne!(
            key,
            FrontendSignatureTypeResolutionCacheKey::new(
                namespace,
                &module,
                SignatureItemSet::Functions,
                changed,
            )
        );
        assert_eq!(
            key,
            FrontendSignatureTypeResolutionCacheKey::from_parts(key.parts())
        );
        assert_eq!(
            lowering_key,
            FrontendSignatureTypeLoweringCacheKey::from_parts(lowering_key.parts())
        );
        assert_ne!(key.parts(), lowering_key.parts());
        assert_ne!(key.parts(), signatures_key.parts());
        assert_ne!(lowering_key.parts(), signatures_key.parts());
        assert_ne!(signatures_key.parts(), extension_validation_key.parts());
        assert_ne!(
            extension_validation_key.parts(),
            value_ref_edges_key.parts()
        );
        assert_ne!(
            value_ref_edges_key,
            FrontendExecutableValueRefEdgesCacheKey::new(namespace, &module, DefId(8), program,)
        );
        assert_ne!(
            value_ref_edges_key,
            FrontendExecutableValueRefEdgesCacheKey::new(namespace, &dependency, DefId(7), program,)
        );
        assert_ne!(
            value_ref_edges_key,
            FrontendExecutableValueRefEdgesCacheKey::new(namespace, &module, DefId(7), changed,)
        );
        assert_eq!(
            extension_validation_key,
            FrontendExtensionValidationDiagnosticsCacheKey::from_parts(
                extension_validation_key.parts()
            )
        );
        assert_eq!(std::mem::size_of::<FrontendProgramSourceFingerprint>(), 16);
        assert_eq!(
            std::mem::size_of::<FrontendSignatureTypeResolutionCacheKey>(),
            16
        );
        assert_eq!(
            std::mem::size_of::<FrontendSignatureTypeLoweringCacheKey>(),
            16
        );
        assert_eq!(
            std::mem::size_of::<FrontendSignatureItemSignaturesCacheKey>(),
            16
        );
        assert_eq!(
            std::mem::size_of::<FrontendExtensionValidationDiagnosticsCacheKey>(),
            16
        );
        assert_eq!(
            value_ref_edges_key,
            FrontendExecutableValueRefEdgesCacheKey::from_parts(value_ref_edges_key.parts())
        );
        assert_eq!(
            std::mem::size_of::<FrontendExecutableValueRefEdgesCacheKey>(),
            16
        );
    }

    #[test]
    fn frontend_product_keys_separate_domains_modules_and_body_edits() {
        let target = test_target();
        let namespace = FrontendCacheNamespace::at_baseline_cpu(&target, RuntimeSpec::Bare);
        let module = StableModuleKey::from_source_identity(SourceIdentity::new("src/main.nia"));
        let other_module =
            StableModuleKey::from_source_identity(SourceIdentity::new("src/other.nia"));
        let before_source = "fun main() i32 { 1 }";
        let after_source = "fun main() i32 { 2 }";
        let before_signature = parsed_signature_fingerprint(before_source);
        let after_signature = parsed_signature_fingerprint(after_source);

        let source_key = FrontendSourceCacheKey::new(
            namespace,
            &module,
            source_content_fingerprint(before_source),
        );
        let syntax_key =
            FrontendSyntaxCacheKey::new(namespace, &module, syntax_fingerprint(before_source));
        let signature_key =
            FrontendItemSignatureCacheKey::new(namespace, &module, before_signature);
        let provider_key =
            FrontendProviderSummaryCacheKey::new(namespace, &module, before_signature);
        let public_surface_facts_key = FrontendPublicSurfaceFactsCacheKey::new(
            namespace,
            &module,
            source_content_fingerprint(before_source),
        );
        let mut module_map = ModuleMap::new();
        module_map
            .insert("dep", SourcePath::new("deps/dep.nia"))
            .expect("insert module map entry");
        let root_names = frontend_module_root_names_fingerprint(
            &module_map.source_root_names(&SourcePath::new("main.nia")),
        );
        let facade_key =
            FrontendFacadeFactsCacheKey::new(namespace, &module, before_signature, root_names);
        let dependencies_key = FrontendModuleDependenciesCacheKey::new(
            namespace,
            &module,
            source_content_fingerprint(before_source),
            root_names,
        );

        assert_ne!(
            source_key,
            FrontendSourceCacheKey::new(
                namespace,
                &module,
                source_content_fingerprint(after_source)
            )
        );
        assert_ne!(
            syntax_key,
            FrontendSyntaxCacheKey::new(namespace, &module, syntax_fingerprint(after_source))
        );
        assert_eq!(before_signature, after_signature);
        assert_eq!(
            signature_key,
            FrontendItemSignatureCacheKey::new(namespace, &module, after_signature)
        );
        assert_eq!(
            provider_key,
            FrontendProviderSummaryCacheKey::new(namespace, &module, after_signature)
        );
        assert_eq!(
            facade_key,
            FrontendFacadeFactsCacheKey::new(namespace, &module, after_signature, root_names)
        );
        assert_ne!(
            facade_key,
            FrontendFacadeFactsCacheKey::new(
                namespace,
                &module,
                after_signature,
                FrontendModuleRootNamesFingerprint::from_parts([1, 2])
            )
        );
        assert_ne!(
            dependencies_key,
            FrontendModuleDependenciesCacheKey::new(
                namespace,
                &module,
                source_content_fingerprint(after_source),
                root_names
            )
        );
        assert_ne!(
            public_surface_facts_key,
            FrontendPublicSurfaceFactsCacheKey::new(
                namespace,
                &module,
                source_content_fingerprint(after_source)
            )
        );
        assert_ne!(
            dependencies_key,
            FrontendModuleDependenciesCacheKey::new(
                namespace,
                &module,
                source_content_fingerprint(before_source),
                FrontendModuleRootNamesFingerprint::from_parts([1, 2])
            )
        );
        assert_ne!(
            signature_key,
            FrontendItemSignatureCacheKey::new(namespace, &other_module, after_signature)
        );
        assert_ne!(source_key.parts(), syntax_key.parts());
        assert_ne!(syntax_key.parts(), signature_key.parts());
        assert_ne!(signature_key.parts(), provider_key.parts());
        assert_ne!(provider_key.parts(), facade_key.parts());
        assert_ne!(source_key.parts(), dependencies_key.parts());
        assert_ne!(source_key.parts(), public_surface_facts_key.parts());
        assert_ne!(dependencies_key.parts(), public_surface_facts_key.parts());
        assert_eq!(
            provider_key,
            FrontendProviderSummaryCacheKey::from_parts(provider_key.parts())
        );
        assert_eq!(std::mem::size_of::<FrontendCacheNamespace>(), 16);
        assert_eq!(std::mem::size_of::<FrontendSourceCacheKey>(), 16);
        assert_eq!(std::mem::size_of::<FrontendSyntaxCacheKey>(), 16);
        assert_eq!(std::mem::size_of::<FrontendItemSignatureCacheKey>(), 16);
        assert_eq!(std::mem::size_of::<FrontendProviderSummaryCacheKey>(), 16);
        assert_eq!(std::mem::size_of::<FrontendFacadeFactsCacheKey>(), 16);
        assert_eq!(
            public_surface_facts_key,
            FrontendPublicSurfaceFactsCacheKey::from_parts(public_surface_facts_key.parts())
        );
        assert_eq!(
            std::mem::size_of::<FrontendPublicSurfaceFactsCacheKey>(),
            16
        );
        assert_eq!(
            dependencies_key,
            FrontendModuleDependenciesCacheKey::from_parts(dependencies_key.parts())
        );
        assert_eq!(
            std::mem::size_of::<FrontendModuleDependenciesCacheKey>(),
            16
        );
    }

    #[test]
    fn dependency_declarations_keep_const_bodies_and_ignore_runtime_bodies() {
        let key = |source: &str| {
            let (module, errors) = nia_parser::parse_module(source);
            assert!(errors.is_empty(), "{errors:?}");
            dependency_declarations_fingerprint(source, &ModuleItemTree::from_module(&module))
        };
        let original = key("fun main() i32 { 1 }").unwrap();
        assert_eq!(Some(original), key("fun main() i32 { 123 + 4 }"));
        assert_ne!(Some(original), key("fun main() u32 { 1 }"));
        assert_ne!(
            key("const fun size() usize { 3 }"),
            key("const fun size() usize { 4 }")
        );
        assert_ne!(
            key("const fun n() usize { 1 } fun main() i32 { 0 }"),
            key("const fun n() usize { 2 } fun main() i32 { 0 }")
        );
        assert_eq!(
            key("fun f() i32 { 1 } fun main() i32 { 0 }"),
            key("fun f() i32 { 123 } fun main() i32 { 0 }")
        );
    }

    fn signature_fingerprint(source: &str) -> ItemSignatureFingerprint {
        parsed_signature_fingerprint(source)
    }

    fn parsed_signature_fingerprint(source: &str) -> ItemSignatureFingerprint {
        let (module, errors) = nia_parser::parse_module(source);
        assert!(errors.is_empty(), "{errors:?}");
        item_signature_fingerprint(source, &ModuleItemTree::from_module(&module))
    }
}
