use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
};

use nia_compat::formats::{
    FRONTEND_CACHE, FRONTEND_DEPENDENCY_MANIFEST, FRONTEND_FACADE_FACTS,
    FRONTEND_MODULE_DEPENDENCIES, FRONTEND_PROVIDER_DEMAND_PLAN, FRONTEND_PROVIDER_SUMMARY,
    FRONTEND_PUBLIC_SURFACE_FACTS,
};
use nia_defs::{
    DefKind, PublicSurfaceDefFact, PublicSurfaceEnumScopeFact, PublicSurfaceModuleFacts,
    PublicSurfaceModuleScopeFacts,
};
use nia_imports::{ResolvedModuleDeclaration, StableModuleKey, Visibility};
use nia_loader_contract::{
    FrontendCacheNamespace, FrontendFacadeFactsCacheKey, FrontendModuleDependenciesCacheKey,
    FrontendModuleRootNamesFingerprint, FrontendProviderDemandPlanCacheKey,
    FrontendProviderSummaryCacheKey, FrontendPublicSurfaceFactsCacheKey, FrontendSourceCacheKey,
    ItemSignatureFingerprint, ProviderDemand, ProviderRequest, SourceContentFingerprint,
    source_content_fingerprint,
};
use nia_provider_summary::{
    Provider, ProviderSummary, ProviderTarget, ProviderTypeArgument, ProviderTypeRef,
};
use nia_query::{FingerprintDomain, QueryFingerprint, QueryFingerprintBuilder};
use nia_source::{SourceDatabase, SourceIdentity, SourcePath};
use nia_symbol::{SymbolId, stable_hash};
use nia_symbol_table::SymbolTable;

use crate::facade_facts::{ModuleFacadeFacts, ProviderSource, PublicReexportSource};
use crate::used_paths::{ExplicitUsingImport, ModuleDeclarations};
use nia_compat::cache_namespace::{
    ensure_cache_directory, lock_frontend_entry, open_cache_file, validate_cache_namespace,
};

mod provider_demand_plan;
mod public_surface_using;
mod used_module_path;

pub(crate) use provider_demand_plan::{CachedProviderDemandPlan, ProviderDemandPlanIdentity};
use public_surface_using::{
    public_surface_fact_symbols, read_module_using, validate_module_using, write_module_using,
};
use used_module_path::{
    collect_used_module_path_symbols, read_used_module_path, write_used_module_path,
};

const MAX_CACHE_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
const MAX_CACHE_ENTRY_BYTES: usize = MAX_CACHE_PAYLOAD_BYTES + 1024 * 1024;
const MAX_CACHE_SEQUENCE_LEN: usize = 1_000_000;
const PROVIDER_SUMMARY_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.provider-summary-payload");
const PROVIDER_DEMAND_PLAN_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.provider-demand-plan-payload");
const DEPENDENCY_MANIFEST_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.dependency-manifest-payload");
const FACADE_FACTS_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.facade-facts-payload");
const MODULE_DEPENDENCIES_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.module-dependencies-payload");
const PUBLIC_SURFACE_FACTS_PAYLOAD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.public-surface-facts-payload");
#[derive(Debug)]
pub(crate) struct PersistentFrontendCache {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderSummaryCacheLookup {
    Hit(ProviderSummary),
    NotFound,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FacadeFactsCacheLookup {
    Hit(ModuleFacadeFacts),
    NotFound,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ModuleDependenciesCacheLookup {
    Hit(ModuleDeclarations),
    NotFound,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PublicSurfaceFactsCacheLookup {
    Hit(PublicSurfaceModuleFacts),
    NotFound,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModuleDependenciesSource {
    pub(crate) fingerprint: SourceContentFingerprint,
    pub(crate) len: usize,
}

impl ModuleDependenciesSource {
    pub(crate) fn new(fingerprint: SourceContentFingerprint, len: usize) -> Self {
        Self { fingerprint, len }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PublicSurfaceFactsSource {
    pub(crate) fingerprint: SourceContentFingerprint,
    pub(crate) len: usize,
}

impl PublicSurfaceFactsSource {
    pub(crate) fn new(fingerprint: SourceContentFingerprint, len: usize) -> Self {
        Self { fingerprint, len }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DependencyManifestCacheLookup {
    Hit(ItemSignatureFingerprint),
    NotFound,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderDemandPlanCacheLookup {
    Hit(CachedProviderDemandPlan),
    NotFound,
    Invalidated,
    Corrupt,
}

impl PersistentFrontendCache {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn load_provider_summary(
        &self,
        key: FrontendProviderSummaryCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        item_signature: ItemSignatureFingerprint,
        symbols: &SymbolTable,
    ) -> io::Result<ProviderSummaryCacheLookup> {
        let path = self.provider_summary_path(key);
        validate_cache_namespace(
            &self.root,
            path.parent().expect("provider summary cache parent"),
        )
        .or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        let encoded = match read_cache_entry(&path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(&path);
                return Ok(ProviderSummaryCacheLookup::Corrupt);
            }
            None => return Ok(ProviderSummaryCacheLookup::NotFound),
        };
        let Some(entry) = decode_provider_summary(&encoded) else {
            retire_corrupt(&path, &encoded);
            return Ok(ProviderSummaryCacheLookup::Corrupt);
        };
        if entry.key != key.parts()
            || entry.namespace != namespace.parts()
            || entry.module != module.source_identity().normalized_path()
            || entry.item_signature != item_signature.parts()
            || path
                != self
                    .provider_summary_path(FrontendProviderSummaryCacheKey::from_parts(entry.key))
        {
            retire_corrupt(&path, &encoded);
            return Ok(ProviderSummaryCacheLookup::Corrupt);
        }
        let Some(summary) = decode_provider_summary_payload(entry.payload, symbols) else {
            retire_corrupt(&path, &encoded);
            return Ok(ProviderSummaryCacheLookup::Corrupt);
        };
        Ok(ProviderSummaryCacheLookup::Hit(summary))
    }

    pub(crate) fn publish_provider_summary(
        &self,
        key: FrontendProviderSummaryCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        item_signature: ItemSignatureFingerprint,
        summary: &ProviderSummary,
        symbols: &SymbolTable,
    ) -> io::Result<()> {
        let path = self.provider_summary_path(key);
        if path.is_file() {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid frontend cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let encoded =
            encode_provider_summary(key, namespace, module, item_signature, summary, symbols)?;
        atomic_publish(&path, &encoded)
    }

    pub(crate) fn remove_provider_summary(&self, key: FrontendProviderSummaryCacheKey) {
        remove_cache_entry(&self.root, &self.provider_summary_path(key));
    }

    pub(crate) fn load_facade_facts(
        &self,
        key: FrontendFacadeFactsCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        item_signature: ItemSignatureFingerprint,
        root_names: FrontendModuleRootNamesFingerprint,
        symbols: &SymbolTable,
    ) -> io::Result<FacadeFactsCacheLookup> {
        let path = self.facade_facts_path(key);
        validate_cache_namespace(
            &self.root,
            path.parent().expect("facade facts cache parent"),
        )
        .or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        let encoded = match read_cache_entry(&path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(&path);
                return Ok(FacadeFactsCacheLookup::Corrupt);
            }
            None => return Ok(FacadeFactsCacheLookup::NotFound),
        };
        let Some(entry) = decode_facade_facts(&encoded) else {
            retire_corrupt(&path, &encoded);
            return Ok(FacadeFactsCacheLookup::Corrupt);
        };
        if entry.key != key.parts()
            || entry.namespace != namespace.parts()
            || entry.module != module.source_identity().normalized_path()
            || entry.item_signature != item_signature.parts()
            || entry.root_names != root_names.parts()
            || path != self.facade_facts_path(FrontendFacadeFactsCacheKey::from_parts(entry.key))
        {
            retire_corrupt(&path, &encoded);
            return Ok(FacadeFactsCacheLookup::Corrupt);
        }
        let Some(facts) = decode_facade_facts_payload(entry.payload, symbols) else {
            retire_corrupt(&path, &encoded);
            return Ok(FacadeFactsCacheLookup::Corrupt);
        };
        Ok(FacadeFactsCacheLookup::Hit(facts))
    }

    pub(crate) fn publish_facade_facts(
        &self,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        item_signature: ItemSignatureFingerprint,
        root_names: FrontendModuleRootNamesFingerprint,
        facts: &ModuleFacadeFacts,
        symbols: &SymbolTable,
    ) -> io::Result<()> {
        let key = FrontendFacadeFactsCacheKey::new(namespace, module, item_signature, root_names);
        let path = self.facade_facts_path(key);
        if path.is_file() {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid frontend facade facts path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let encoded = encode_facade_facts(
            key,
            namespace,
            module,
            item_signature,
            root_names,
            facts,
            symbols,
        )?;
        atomic_publish(&path, &encoded)
    }

    pub(crate) fn remove_facade_facts(&self, key: FrontendFacadeFactsCacheKey) {
        remove_cache_entry(&self.root, &self.facade_facts_path(key));
    }

    pub(crate) fn load_module_dependencies(
        &self,
        key: FrontendModuleDependenciesCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: ModuleDependenciesSource,
        root_names: FrontendModuleRootNamesFingerprint,
        symbols: &SymbolTable,
    ) -> io::Result<ModuleDependenciesCacheLookup> {
        let path = self.module_dependencies_path(key);
        validate_cache_namespace(
            &self.root,
            path.parent().expect("module dependencies cache parent"),
        )
        .or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        let encoded = match read_cache_entry(&path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(&path);
                return Ok(ModuleDependenciesCacheLookup::Corrupt);
            }
            None => return Ok(ModuleDependenciesCacheLookup::NotFound),
        };
        let Some(entry) = decode_module_dependencies(&encoded) else {
            retire_corrupt(&path, &encoded);
            return Ok(ModuleDependenciesCacheLookup::Corrupt);
        };
        if entry.key != key.parts()
            || entry.namespace != namespace.parts()
            || entry.module != module.source_identity().normalized_path()
            || entry.source != source.fingerprint.parts()
            || entry.source_len != source.len
            || entry.root_names != root_names.parts()
            || path
                != self.module_dependencies_path(FrontendModuleDependenciesCacheKey::from_parts(
                    entry.key,
                ))
        {
            retire_corrupt(&path, &encoded);
            return Ok(ModuleDependenciesCacheLookup::Corrupt);
        }
        let Some(declarations) =
            decode_module_dependencies_payload(entry.payload, source.len, symbols)
        else {
            retire_corrupt(&path, &encoded);
            return Ok(ModuleDependenciesCacheLookup::Corrupt);
        };
        Ok(ModuleDependenciesCacheLookup::Hit(declarations))
    }

    pub(crate) fn publish_module_dependencies(
        &self,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: ModuleDependenciesSource,
        root_names: FrontendModuleRootNamesFingerprint,
        declarations: &ModuleDeclarations,
        symbols: &SymbolTable,
    ) -> io::Result<()> {
        let key = FrontendModuleDependenciesCacheKey::new(
            namespace,
            module,
            source.fingerprint,
            root_names,
        );
        let path = self.module_dependencies_path(key);
        if path.is_file() {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid frontend module dependencies path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let encoded = encode_module_dependencies(
            key,
            namespace,
            module,
            source,
            root_names,
            declarations,
            symbols,
        )?;
        atomic_publish(&path, &encoded)
    }

    pub(crate) fn remove_module_dependencies(&self, key: FrontendModuleDependenciesCacheKey) {
        remove_cache_entry(&self.root, &self.module_dependencies_path(key));
    }

    pub(crate) fn load_public_surface_facts(
        &self,
        key: FrontendPublicSurfaceFactsCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: PublicSurfaceFactsSource,
        symbols: &SymbolTable,
    ) -> io::Result<PublicSurfaceFactsCacheLookup> {
        let path = self.public_surface_facts_path(key);
        validate_cache_namespace(
            &self.root,
            path.parent().expect("public surface facts cache parent"),
        )
        .or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        let encoded = match read_cache_entry(&path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(&path);
                return Ok(PublicSurfaceFactsCacheLookup::Corrupt);
            }
            None => return Ok(PublicSurfaceFactsCacheLookup::NotFound),
        };
        let Some(entry) = decode_public_surface_facts(&encoded) else {
            retire_corrupt(&path, &encoded);
            return Ok(PublicSurfaceFactsCacheLookup::Corrupt);
        };
        if entry.key != key.parts()
            || entry.namespace != namespace.parts()
            || entry.module != module.source_identity().normalized_path()
            || entry.source != source.fingerprint.parts()
            || entry.source_len != source.len
            || path
                != self.public_surface_facts_path(FrontendPublicSurfaceFactsCacheKey::from_parts(
                    entry.key,
                ))
        {
            retire_corrupt(&path, &encoded);
            return Ok(PublicSurfaceFactsCacheLookup::Corrupt);
        }
        let Some(facts) = decode_public_surface_facts_payload(entry.payload, source.len, symbols)
        else {
            retire_corrupt(&path, &encoded);
            return Ok(PublicSurfaceFactsCacheLookup::Corrupt);
        };
        Ok(PublicSurfaceFactsCacheLookup::Hit(facts))
    }

    pub(crate) fn publish_public_surface_facts(
        &self,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: PublicSurfaceFactsSource,
        facts: &PublicSurfaceModuleFacts,
        symbols: &SymbolTable,
    ) -> io::Result<()> {
        let key = FrontendPublicSurfaceFactsCacheKey::new(namespace, module, source.fingerprint);
        let path = self.public_surface_facts_path(key);
        if path.is_file() {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid frontend public surface facts path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let encoded = encode_public_surface_facts(key, namespace, module, source, facts, symbols)?;
        atomic_publish(&path, &encoded)
    }

    pub(crate) fn remove_public_surface_facts(&self, key: FrontendPublicSurfaceFactsCacheKey) {
        remove_cache_entry(&self.root, &self.public_surface_facts_path(key));
    }

    pub(crate) fn load_dependency_manifest(
        &self,
        key: FrontendSourceCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: SourceContentFingerprint,
    ) -> io::Result<DependencyManifestCacheLookup> {
        let path = self.dependency_manifest_path(key);
        validate_cache_namespace(
            &self.root,
            path.parent().expect("dependency manifest cache parent"),
        )
        .or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        let encoded = match read_cache_entry(&path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(&path);
                return Ok(DependencyManifestCacheLookup::Corrupt);
            }
            None => return Ok(DependencyManifestCacheLookup::NotFound),
        };
        let Some(entry) = decode_dependency_manifest(&encoded) else {
            retire_corrupt(&path, &encoded);
            return Ok(DependencyManifestCacheLookup::Corrupt);
        };
        if entry.key != key.parts()
            || entry.namespace != namespace.parts()
            || entry.module != module.source_identity().normalized_path()
            || entry.source != source.parts()
            || path != self.dependency_manifest_path(FrontendSourceCacheKey::from_parts(entry.key))
        {
            retire_corrupt(&path, &encoded);
            return Ok(DependencyManifestCacheLookup::Corrupt);
        }
        Ok(DependencyManifestCacheLookup::Hit(
            ItemSignatureFingerprint::from_parts(entry.item_signature),
        ))
    }

    pub(crate) fn publish_dependency_manifest(
        &self,
        key: FrontendSourceCacheKey,
        namespace: FrontendCacheNamespace,
        module: &StableModuleKey,
        source: SourceContentFingerprint,
        item_signature: ItemSignatureFingerprint,
    ) -> io::Result<()> {
        let path = self.dependency_manifest_path(key);
        if path.is_file() {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid frontend manifest path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let encoded = encode_dependency_manifest(key, namespace, module, source, item_signature);
        atomic_publish(&path, &encoded)
    }

    pub(crate) fn remove_dependency_manifest(&self, key: FrontendSourceCacheKey) {
        remove_cache_entry(&self.root, &self.dependency_manifest_path(key));
    }

    pub(crate) fn provider_summary_path(&self, key: FrontendProviderSummaryCacheKey) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("provider-summaries")
            .join(format!("{first:016x}{second:016x}.fps"))
    }

    pub(crate) fn facade_facts_path(&self, key: FrontendFacadeFactsCacheKey) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("facade-facts")
            .join(format!("{first:016x}{second:016x}.fff"))
    }

    pub(crate) fn module_dependencies_path(
        &self,
        key: FrontendModuleDependenciesCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("module-dependencies")
            .join(format!("{first:016x}{second:016x}.fmd"))
    }

    pub(crate) fn dependency_manifest_path(&self, key: FrontendSourceCacheKey) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("dependency-manifests")
            .join(format!("{first:016x}{second:016x}.fdm"))
    }

    pub(crate) fn public_surface_facts_path(
        &self,
        key: FrontendPublicSurfaceFactsCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("public-surface-facts")
            .join(format!("{first:016x}{second:016x}.fpf"))
    }
}

fn read_cache_entry(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match open_cache_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut encoded = Vec::new();
    file.take((MAX_CACHE_ENTRY_BYTES + 1) as u64)
        .read_to_end(&mut encoded)?;
    Ok(Some(encoded))
}

/// Rechecks the bounded observation under the same stripe lock used by
/// publishers. A reader that decoded an old corrupt record cannot remove a
/// valid record installed while it was doing semantic rehydration.
fn retire_corrupt(path: &Path, observed: &[u8]) {
    let Ok(_lock) = lock_frontend_entry(path) else {
        return;
    };
    if matches!(read_cache_entry(path), Ok(Some(current)) if current == observed) {
        let _ = fs::remove_file(path);
    }
}

fn retire_oversized(path: &Path) {
    let Ok(_lock) = lock_frontend_entry(path) else {
        return;
    };
    if matches!(
        read_cache_entry(path),
        Ok(Some(current)) if current.len() > MAX_CACHE_ENTRY_BYTES
    ) {
        let _ = fs::remove_file(path);
    }
}

fn remove_cache_entry(root: &Path, path: &Path) {
    let parent = path.parent().expect("frontend cache entry parent");
    if let Err(error) = validate_cache_namespace(root, parent)
        && error.kind() != io::ErrorKind::NotFound
    {
        return;
    }
    let Ok(_lock) = lock_frontend_entry(path) else {
        return;
    };
    let _ = fs::remove_file(path);
}

fn record_installed(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !nia_compat::is_link_or_reparse_point(&metadata) => {
            Ok(true)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular frontend cache record",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn atomic_publish(path: &Path, encoded: &[u8]) -> io::Result<()> {
    validate_cache_entry_size(encoded.len())?;
    // Loader records are insert-only. A concurrent retirement after this
    // observation is a cache miss, just as it would be after publication.
    if record_installed(path)? {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid frontend cache path"))?;
    let mut staged = nia_compat::TemporaryFile::create_in(parent, "nia-frontend-cache", "tmp")?;
    staged.write_all(encoded)?;
    staged.close()?;

    let _lock = lock_frontend_entry(path)?;
    if record_installed(path)? {
        return Ok(());
    }
    // Frontend products are validated, disposable cache entries. Closing the
    // staged file before rename preserves atomic visibility to concurrent
    // readers; a crash may lose an entry, which becomes a cache miss or
    // corruption instead of imposing an fsync on every cold compilation.
    fs::rename(staged.path(), path)
}

fn validate_cache_entry_size(len: usize) -> io::Result<()> {
    if len > MAX_CACHE_ENTRY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frontend cache entry exceeds its size limit",
        ));
    }
    Ok(())
}

fn encode_dependency_manifest(
    key: FrontendSourceCacheKey,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    source: SourceContentFingerprint,
    item_signature: ItemSignatureFingerprint,
) -> Vec<u8> {
    let payload = parts_bytes(item_signature.parts());
    let checksum = dependency_manifest_checksum(&payload);
    let mut encoded = Vec::with_capacity(112 + module.source_identity().normalized_path().len());
    encoded.extend_from_slice(FRONTEND_DEPENDENCY_MANIFEST.magic);
    write_parts(&mut encoded, key.parts());
    write_parts(&mut encoded, namespace.parts());
    write_string(&mut encoded, module.source_identity().normalized_path());
    write_parts(&mut encoded, source.parts());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(&mut encoded, checksum.parts());
    encoded.extend_from_slice(&payload);
    encoded
}

struct DecodedDependencyManifest {
    key: [u64; 2],
    namespace: [u64; 2],
    module: String,
    source: [u64; 2],
    item_signature: [u64; 2],
}

fn decode_dependency_manifest(encoded: &[u8]) -> Option<DecodedDependencyManifest> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_DEPENDENCY_MANIFEST.magic).then_some(())?;
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let module = read_string(&mut cursor, encoded.len())?;
    let source = read_parts(&mut cursor)?;
    let payload = read_payload(cursor, dependency_manifest_checksum)?;
    (payload.len() == 16).then_some(())?;
    let mut payload_cursor = Cursor::new(payload);
    let item_signature = read_parts(&mut payload_cursor)?;
    Some(DecodedDependencyManifest {
        key,
        namespace,
        module,
        source,
        item_signature,
    })
}

fn encode_facade_facts(
    key: FrontendFacadeFactsCacheKey,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    item_signature: ItemSignatureFingerprint,
    root_names: FrontendModuleRootNamesFingerprint,
    facts: &ModuleFacadeFacts,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let payload = encode_facade_facts_payload(facts, symbols)?;
    let checksum = facade_facts_checksum(&payload);
    let mut encoded =
        Vec::with_capacity(112 + module.source_identity().normalized_path().len() + payload.len());
    encoded.extend_from_slice(FRONTEND_FACADE_FACTS.magic);
    write_parts(&mut encoded, key.parts());
    write_parts(&mut encoded, namespace.parts());
    write_string(&mut encoded, module.source_identity().normalized_path());
    write_parts(&mut encoded, item_signature.parts());
    write_parts(&mut encoded, root_names.parts());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(&mut encoded, checksum.parts());
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

struct DecodedFacadeFacts<'a> {
    key: [u64; 2],
    namespace: [u64; 2],
    module: String,
    item_signature: [u64; 2],
    root_names: [u64; 2],
    payload: &'a [u8],
}

fn decode_facade_facts(encoded: &[u8]) -> Option<DecodedFacadeFacts<'_>> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_FACADE_FACTS.magic).then_some(())?;
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let module = read_string(&mut cursor, encoded.len())?;
    let item_signature = read_parts(&mut cursor)?;
    let root_names = read_parts(&mut cursor)?;
    let payload = read_payload(cursor, facade_facts_checksum)?;
    Some(DecodedFacadeFacts {
        key,
        namespace,
        module,
        item_signature,
        root_names,
        payload,
    })
}

fn encode_facade_facts_payload(
    facts: &ModuleFacadeFacts,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let mut encoded = Vec::new();
    write_symbol_dictionary(&mut encoded, facade_fact_symbols(facts), symbols)?;
    let mut public_type_names = facts.public_type_names().collect::<Vec<_>>();
    public_type_names.sort_unstable();
    write_symbols(&mut encoded, &public_type_names);
    encoded.extend_from_slice(&(facts.public_reexports().len() as u64).to_le_bytes());
    for reexport in facts.public_reexports() {
        write_optional_symbol(&mut encoded, reexport.exposed_name);
        write_used_module_path(&mut encoded, &reexport.source);
    }
    encoded.extend_from_slice(&(facts.provider_source_paths().len() as u64).to_le_bytes());
    for source in facts.provider_source_paths() {
        write_used_module_path(&mut encoded, &source.path);
        write_visibility(&mut encoded, source.publication);
    }
    Ok(encoded)
}

fn decode_facade_facts_payload(payload: &[u8], symbols: &SymbolTable) -> Option<ModuleFacadeFacts> {
    let mut cursor = Cursor::new(payload);
    let dictionary = read_symbol_dictionary(&mut cursor, payload.len())?;
    let public_type_names = read_symbols(&mut cursor)?;
    is_strictly_sorted(&public_type_names).then_some(())?;
    let reexport_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut public_reexports = decoded_sequence(reexport_len);
    for _ in 0..reexport_len {
        public_reexports.push(PublicReexportSource {
            exposed_name: read_optional_symbol(&mut cursor)?,
            source: read_used_module_path(&mut cursor)?,
        });
    }
    is_strictly_sorted(&public_reexports).then_some(())?;
    let provider_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut provider_source_paths = decoded_sequence(provider_len);
    for _ in 0..provider_len {
        provider_source_paths.push(ProviderSource {
            path: read_used_module_path(&mut cursor)?,
            publication: {
                let visibility = read_visibility(&mut cursor)?;
                (visibility != Visibility::Private).then_some(())?;
                visibility
            },
        });
    }
    is_strictly_sorted(&provider_source_paths).then_some(())?;
    (usize::try_from(cursor.position()).ok()? == payload.len()).then_some(())?;
    let facts = ModuleFacadeFacts::from_cache_parts(
        public_type_names,
        public_reexports,
        provider_source_paths,
    );
    install_symbol_dictionary(&dictionary, facade_fact_symbols(&facts), symbols)?;
    Some(facts)
}

fn encode_module_dependencies(
    key: FrontendModuleDependenciesCacheKey,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    source: ModuleDependenciesSource,
    root_names: FrontendModuleRootNamesFingerprint,
    declarations: &ModuleDeclarations,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let payload = encode_module_dependencies_payload(declarations, symbols)?;
    let checksum = module_dependencies_checksum(&payload);
    let mut encoded =
        Vec::with_capacity(120 + module.source_identity().normalized_path().len() + payload.len());
    encoded.extend_from_slice(FRONTEND_MODULE_DEPENDENCIES.magic);
    write_parts(&mut encoded, key.parts());
    write_parts(&mut encoded, namespace.parts());
    write_string(&mut encoded, module.source_identity().normalized_path());
    write_parts(&mut encoded, source.fingerprint.parts());
    encoded.extend_from_slice(&(source.len as u64).to_le_bytes());
    write_parts(&mut encoded, root_names.parts());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(&mut encoded, checksum.parts());
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

struct DecodedModuleDependencies<'a> {
    key: [u64; 2],
    namespace: [u64; 2],
    module: String,
    source: [u64; 2],
    source_len: usize,
    root_names: [u64; 2],
    payload: &'a [u8],
}

fn decode_module_dependencies(encoded: &[u8]) -> Option<DecodedModuleDependencies<'_>> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_MODULE_DEPENDENCIES.magic).then_some(())?;
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let module = read_string(&mut cursor, encoded.len())?;
    let source = read_parts(&mut cursor)?;
    let source_len = usize::try_from(read_u64(&mut cursor)?).ok()?;
    let root_names = read_parts(&mut cursor)?;
    let payload = read_payload(cursor, module_dependencies_checksum)?;
    Some(DecodedModuleDependencies {
        key,
        namespace,
        module,
        source,
        source_len,
        root_names,
        payload,
    })
}

fn encode_module_dependencies_payload(
    declarations: &ModuleDeclarations,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let mut encoded = Vec::new();
    write_symbol_dictionary(
        &mut encoded,
        module_declaration_symbols(declarations),
        symbols,
    )?;
    encoded.extend_from_slice(&(declarations.declarations.len() as u64).to_le_bytes());
    for declaration in &declarations.declarations {
        encoded.extend_from_slice(&declaration.name.raw().to_le_bytes());
        write_visibility(&mut encoded, declaration.visibility);
        write_span(&mut encoded, declaration.span);
    }
    write_symbols(&mut encoded, &declarations.package_roots);
    encoded.extend_from_slice(&(declarations.used_module_paths.len() as u64).to_le_bytes());
    for path in &declarations.used_module_paths {
        write_used_module_path(&mut encoded, path);
    }
    encoded.extend_from_slice(&(declarations.explicit_imports.len() as u64).to_le_bytes());
    for import in &declarations.explicit_imports {
        write_span(&mut encoded, import.name_span);
        encoded.extend_from_slice(&import.alias.raw().to_le_bytes());
        write_used_module_path(&mut encoded, &import.path);
    }
    write_symbols(&mut encoded, &declarations.used_import_aliases);
    Ok(encoded)
}

fn decode_module_dependencies_payload(
    payload: &[u8],
    source_len: usize,
    symbols: &SymbolTable,
) -> Option<ModuleDeclarations> {
    let mut cursor = Cursor::new(payload);
    let dictionary = read_symbol_dictionary(&mut cursor, payload.len())?;
    let declaration_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut declarations = decoded_sequence(declaration_len);
    let mut declaration_names = HashSet::new();
    for _ in 0..declaration_len {
        let name = read_symbol(&mut cursor)?;
        declaration_names.insert(name).then_some(())?;
        declarations.push(ResolvedModuleDeclaration {
            name,
            visibility: read_visibility(&mut cursor)?,
            span: read_span(&mut cursor, source_len)?,
        });
    }
    let package_roots = read_symbols(&mut cursor)?;
    is_strictly_sorted(&package_roots).then_some(())?;
    let used_path_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut used_module_paths = decoded_sequence(used_path_len);
    for _ in 0..used_path_len {
        used_module_paths.push(read_used_module_path(&mut cursor)?);
    }
    is_strictly_sorted(&used_module_paths).then_some(())?;
    let import_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut explicit_imports = decoded_sequence(import_len);
    for _ in 0..import_len {
        explicit_imports.push(ExplicitUsingImport {
            name_span: read_span(&mut cursor, source_len)?,
            alias: read_symbol(&mut cursor)?,
            path: read_used_module_path(&mut cursor)?,
        });
    }
    let used_import_aliases = read_symbols(&mut cursor)?;
    is_strictly_sorted(&used_import_aliases).then_some(())?;
    (usize::try_from(cursor.position()).ok()? == payload.len()).then_some(())?;
    let declarations = ModuleDeclarations {
        declarations,
        package_roots,
        used_module_paths,
        explicit_imports,
        used_import_aliases,
    };
    install_symbol_dictionary(
        &dictionary,
        module_declaration_symbols(&declarations),
        symbols,
    )?;
    Some(declarations)
}

fn encode_public_surface_facts(
    key: FrontendPublicSurfaceFactsCacheKey,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    source: PublicSurfaceFactsSource,
    facts: &PublicSurfaceModuleFacts,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let payload = encode_public_surface_facts_payload(facts, symbols, source.len)?;
    let checksum = public_surface_facts_checksum(&payload);
    let mut encoded =
        Vec::with_capacity(112 + module.source_identity().normalized_path().len() + payload.len());
    encoded.extend_from_slice(FRONTEND_PUBLIC_SURFACE_FACTS.magic);
    write_parts(&mut encoded, key.parts());
    write_parts(&mut encoded, namespace.parts());
    write_string(&mut encoded, module.source_identity().normalized_path());
    write_parts(&mut encoded, source.fingerprint.parts());
    encoded.extend_from_slice(&(source.len as u64).to_le_bytes());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(&mut encoded, checksum.parts());
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

struct DecodedPublicSurfaceFacts<'a> {
    key: [u64; 2],
    namespace: [u64; 2],
    module: String,
    source: [u64; 2],
    source_len: usize,
    payload: &'a [u8],
}

fn decode_public_surface_facts(encoded: &[u8]) -> Option<DecodedPublicSurfaceFacts<'_>> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_PUBLIC_SURFACE_FACTS.magic).then_some(())?;
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let module = read_string(&mut cursor, encoded.len())?;
    let source = read_parts(&mut cursor)?;
    let source_len = usize::try_from(read_u64(&mut cursor)?).ok()?;
    let payload = read_payload(cursor, public_surface_facts_checksum)?;
    Some(DecodedPublicSurfaceFacts {
        key,
        namespace,
        module,
        source,
        source_len,
        payload,
    })
}

fn encode_public_surface_facts_payload(
    facts: &PublicSurfaceModuleFacts,
    symbols: &SymbolTable,
    source_len: usize,
) -> io::Result<Vec<u8>> {
    validate_public_surface_facts(facts, source_len).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot persist malformed public surface facts",
        )
    })?;
    let fact_symbols = public_surface_fact_symbols(facts)?;
    let mut encoded = Vec::new();
    write_symbol_dictionary(&mut encoded, fact_symbols, symbols)?;
    encoded.extend_from_slice(&(facts.defs.len() as u64).to_le_bytes());
    for def in &facts.defs {
        write_def_id(&mut encoded, def.id);
        encoded.extend_from_slice(&def.name.raw().to_le_bytes());
        write_def_kind(&mut encoded, def.kind);
        write_optional_def_id(&mut encoded, def.parent);
        write_visibility(&mut encoded, def.visibility);
        write_span(&mut encoded, def.span);
    }
    write_public_surface_scope_entries(&mut encoded, &facts.module_scope.modules);
    write_public_surface_scope_entries(&mut encoded, &facts.module_scope.types);
    write_public_surface_scope_entries(&mut encoded, &facts.module_scope.values);
    encoded.extend_from_slice(&(facts.enum_scopes.len() as u64).to_le_bytes());
    for scope in &facts.enum_scopes {
        write_def_id(&mut encoded, scope.owner);
        write_public_surface_scope_entries(&mut encoded, &scope.variants);
    }
    encoded.extend_from_slice(&(facts.module_usings.len() as u64).to_le_bytes());
    for using in &facts.module_usings {
        write_module_using(&mut encoded, using, 0)?;
    }
    Ok(encoded)
}

fn decode_public_surface_facts_payload(
    payload: &[u8],
    source_len: usize,
    symbols: &SymbolTable,
) -> Option<PublicSurfaceModuleFacts> {
    let mut cursor = Cursor::new(payload);
    let dictionary = read_symbol_dictionary(&mut cursor, payload.len())?;
    let def_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut defs = decoded_sequence(def_len);
    for _ in 0..def_len {
        defs.push(PublicSurfaceDefFact {
            id: read_def_id(&mut cursor)?,
            name: read_symbol(&mut cursor)?,
            kind: read_def_kind(&mut cursor)?,
            parent: read_optional_def_id(&mut cursor)?,
            visibility: read_visibility(&mut cursor)?,
            span: read_span(&mut cursor, source_len)?,
        });
    }
    let module_scope = PublicSurfaceModuleScopeFacts {
        modules: read_public_surface_scope_entries(&mut cursor)?,
        types: read_public_surface_scope_entries(&mut cursor)?,
        values: read_public_surface_scope_entries(&mut cursor)?,
    };
    let enum_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut enum_scopes = decoded_sequence(enum_len);
    for _ in 0..enum_len {
        enum_scopes.push(PublicSurfaceEnumScopeFact {
            owner: read_def_id(&mut cursor)?,
            variants: read_public_surface_scope_entries(&mut cursor)?,
        });
    }
    let using_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut module_usings = decoded_sequence(using_len);
    for _ in 0..using_len {
        module_usings.push(read_module_using(&mut cursor, source_len, 0)?);
    }
    (usize::try_from(cursor.position()).ok()? == payload.len()).then_some(())?;
    let facts = PublicSurfaceModuleFacts {
        defs,
        module_scope,
        enum_scopes,
        module_usings,
    };
    validate_public_surface_facts(&facts, source_len)?;
    install_symbol_dictionary(
        &dictionary,
        public_surface_fact_symbols(&facts).ok()?,
        symbols,
    )?;
    Some(facts)
}

fn validate_public_surface_facts(
    facts: &PublicSurfaceModuleFacts,
    source_len: usize,
) -> Option<()> {
    // Cached facts are trusted only after their canonical ordering, reference
    // closure, namespace kinds, and source-relative spans agree as one unit.
    facts
        .defs
        .windows(2)
        .all(|pair| pair[0].id < pair[1].id)
        .then_some(())?;
    let defs = facts
        .defs
        .iter()
        .map(|def| (def.id, def))
        .collect::<std::collections::HashMap<_, _>>();
    for def in &facts.defs {
        valid_source_span(def.span, source_len).then_some(())?;
        def.parent
            .is_none_or(|parent| defs.contains_key(&parent))
            .then_some(())?;
    }
    validate_public_surface_scope_entries(&facts.module_scope.modules, &defs, |kind| {
        kind == DefKind::Module
    })?;
    validate_public_surface_scope_entries(&facts.module_scope.types, &defs, |kind| {
        matches!(
            kind,
            DefKind::Struct | DefKind::Union | DefKind::Trait | DefKind::Enum | DefKind::TypeAlias
        )
    })?;
    validate_public_surface_scope_entries(&facts.module_scope.values, &defs, |kind| {
        matches!(kind, DefKind::Function | DefKind::Global | DefKind::Const)
    })?;
    facts
        .enum_scopes
        .windows(2)
        .all(|pair| pair[0].owner < pair[1].owner)
        .then_some(())?;
    for scope in &facts.enum_scopes {
        (defs.get(&scope.owner)?.kind == DefKind::Enum).then_some(())?;
        validate_public_surface_scope_entries(&scope.variants, &defs, |kind| {
            kind == DefKind::EnumVariant
        })?;
        for (_, variant) in &scope.variants {
            (defs.get(variant)?.parent == Some(scope.owner)).then_some(())?;
        }
    }
    for using in &facts.module_usings {
        validate_module_using(using, source_len, 0)?;
    }
    Some(())
}

fn validate_public_surface_scope_entries(
    entries: &[(SymbolId, nia_defs::DefId)],
    defs: &std::collections::HashMap<nia_defs::DefId, &PublicSurfaceDefFact>,
    valid_kind: impl Fn(DefKind) -> bool,
) -> Option<()> {
    entries
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
        .then_some(())?;
    for (name, def_id) in entries {
        let def = defs.get(def_id)?;
        (def.name == *name && valid_kind(def.kind)).then_some(())?;
    }
    Some(())
}

fn valid_source_span(span: nia_span::Span, source_len: usize) -> bool {
    span.start <= span.end && span.end <= source_len
}

fn write_public_surface_scope_entries(
    encoded: &mut Vec<u8>,
    entries: &[(SymbolId, nia_defs::DefId)],
) {
    encoded.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for (name, def_id) in entries {
        encoded.extend_from_slice(&name.raw().to_le_bytes());
        write_def_id(encoded, *def_id);
    }
}

fn read_public_surface_scope_entries(
    cursor: &mut Cursor<&[u8]>,
) -> Option<Vec<(SymbolId, nia_defs::DefId)>> {
    let len = read_len(cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut entries = decoded_sequence(len);
    for _ in 0..len {
        entries.push((read_symbol(cursor)?, read_def_id(cursor)?));
    }
    Some(entries)
}

fn write_def_id(encoded: &mut Vec<u8>, def_id: nia_defs::DefId) {
    encoded.extend_from_slice(&def_id.0.to_le_bytes());
}

fn read_def_id(cursor: &mut Cursor<&[u8]>) -> Option<nia_defs::DefId> {
    Some(nia_defs::DefId(read_u64(cursor)?))
}

fn write_optional_def_id(encoded: &mut Vec<u8>, def_id: Option<nia_defs::DefId>) {
    match def_id {
        Some(def_id) => {
            encoded.push(1);
            write_def_id(encoded, def_id);
        }
        None => encoded.push(0),
    }
}

fn read_optional_def_id(cursor: &mut Cursor<&[u8]>) -> Option<Option<nia_defs::DefId>> {
    match read_u8(cursor)? {
        0 => Some(None),
        1 => Some(Some(read_def_id(cursor)?)),
        _ => None,
    }
}

fn write_def_kind(encoded: &mut Vec<u8>, kind: DefKind) {
    encoded.push(match kind {
        DefKind::Module => 0,
        DefKind::Function => 1,
        DefKind::Global => 2,
        DefKind::Const => 3,
        DefKind::Struct => 4,
        DefKind::StructField => 5,
        DefKind::Union => 6,
        DefKind::UnionField => 7,
        DefKind::Trait => 8,
        DefKind::TraitAssociatedType => 9,
        DefKind::TraitMethod => 10,
        DefKind::Method => 11,
        DefKind::Enum => 12,
        DefKind::EnumVariant => 13,
        DefKind::TypeAlias => 14,
        DefKind::EnumVariantField => 15,
    });
}

fn read_def_kind(cursor: &mut Cursor<&[u8]>) -> Option<DefKind> {
    match read_u8(cursor)? {
        0 => Some(DefKind::Module),
        1 => Some(DefKind::Function),
        2 => Some(DefKind::Global),
        3 => Some(DefKind::Const),
        4 => Some(DefKind::Struct),
        5 => Some(DefKind::StructField),
        6 => Some(DefKind::Union),
        7 => Some(DefKind::UnionField),
        8 => Some(DefKind::Trait),
        9 => Some(DefKind::TraitAssociatedType),
        10 => Some(DefKind::TraitMethod),
        11 => Some(DefKind::Method),
        12 => Some(DefKind::Enum),
        13 => Some(DefKind::EnumVariant),
        14 => Some(DefKind::TypeAlias),
        15 => Some(DefKind::EnumVariantField),
        _ => None,
    }
}

fn write_visibility(encoded: &mut Vec<u8>, visibility: Visibility) {
    encoded.push(match visibility {
        Visibility::Private => 0,
        Visibility::PublicSuper => 1,
        Visibility::PublicRoot => 2,
        Visibility::Public => 3,
    });
}

fn read_visibility(cursor: &mut Cursor<&[u8]>) -> Option<Visibility> {
    match read_u8(cursor)? {
        0 => Some(Visibility::Private),
        1 => Some(Visibility::PublicSuper),
        2 => Some(Visibility::PublicRoot),
        3 => Some(Visibility::Public),
        _ => None,
    }
}

fn write_span(encoded: &mut Vec<u8>, span: nia_span::Span) {
    encoded.extend_from_slice(&(span.start as u64).to_le_bytes());
    encoded.extend_from_slice(&(span.end as u64).to_le_bytes());
}

fn read_span(cursor: &mut Cursor<&[u8]>, source_len: usize) -> Option<nia_span::Span> {
    let start = usize::try_from(read_u64(cursor)?).ok()?;
    let end = usize::try_from(read_u64(cursor)?).ok()?;
    (start <= end && end <= source_len).then_some(nia_span::Span { start, end })
}

fn encode_provider_summary(
    key: FrontendProviderSummaryCacheKey,
    namespace: FrontendCacheNamespace,
    module: &StableModuleKey,
    item_signature: ItemSignatureFingerprint,
    summary: &ProviderSummary,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let payload = encode_provider_summary_payload(summary, symbols)?;
    let checksum = payload_checksum(&payload);
    let mut encoded =
        Vec::with_capacity(96 + module.source_identity().normalized_path().len() + payload.len());
    encoded.extend_from_slice(FRONTEND_PROVIDER_SUMMARY.magic);
    write_parts(&mut encoded, key.parts());
    write_parts(&mut encoded, namespace.parts());
    write_string(&mut encoded, module.source_identity().normalized_path());
    write_parts(&mut encoded, item_signature.parts());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(&mut encoded, checksum.parts());
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

struct DecodedProviderSummary<'a> {
    key: [u64; 2],
    namespace: [u64; 2],
    module: String,
    item_signature: [u64; 2],
    payload: &'a [u8],
}

fn decode_provider_summary(encoded: &[u8]) -> Option<DecodedProviderSummary<'_>> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_PROVIDER_SUMMARY.magic).then_some(())?;
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let module = read_string(&mut cursor, encoded.len())?;
    let item_signature = read_parts(&mut cursor)?;
    let payload = read_payload(cursor, payload_checksum)?;
    Some(DecodedProviderSummary {
        key,
        namespace,
        module,
        item_signature,
        payload,
    })
}

fn encode_provider_summary_payload(
    summary: &ProviderSummary,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let mut encoded = Vec::new();
    write_symbol_dictionary(&mut encoded, provider_summary_symbols(summary), symbols)?;
    encoded.extend_from_slice(&(summary.providers().len() as u64).to_le_bytes());
    for provider in summary.providers() {
        write_provider_type_ref(&mut encoded, &provider.target.ty);
        match &provider.trait_ref {
            Some(trait_ref) => {
                encoded.push(1);
                write_provider_type_ref(&mut encoded, trait_ref);
            }
            None => encoded.push(0),
        }
        write_symbols(&mut encoded, &provider.associated_methods);
        write_symbols(&mut encoded, &provider.associated_values);
    }
    encoded.push(u8::from(summary.defines_external_symbols()));
    Ok(encoded)
}

fn decode_provider_summary_payload(
    payload: &[u8],
    symbols: &SymbolTable,
) -> Option<ProviderSummary> {
    let mut cursor = Cursor::new(payload);
    let dictionary = read_symbol_dictionary(&mut cursor, payload.len())?;
    let provider_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut providers = decoded_sequence(provider_len);
    for _ in 0..provider_len {
        let target = ProviderTarget {
            ty: read_provider_type_ref(&mut cursor)?,
        };
        let trait_ref = match read_u8(&mut cursor)? {
            0 => None,
            1 => Some(read_provider_type_ref(&mut cursor)?),
            _ => return None,
        };
        providers.push(Provider {
            target,
            trait_ref,
            associated_methods: read_symbols(&mut cursor)?,
            associated_values: read_symbols(&mut cursor)?,
        });
    }
    let defines_external_symbols = match read_u8(&mut cursor)? {
        0 => false,
        1 => true,
        _ => return None,
    };
    (usize::try_from(cursor.position()).ok()? == payload.len()).then_some(())?;
    let summary = ProviderSummary::new(providers, defines_external_symbols);
    install_symbol_dictionary(&dictionary, provider_summary_symbols(&summary), symbols)?;
    Some(summary)
}

fn write_provider_type_ref(encoded: &mut Vec<u8>, ty: &ProviderTypeRef) {
    match ty.last_name {
        Some(symbol) => {
            encoded.push(1);
            encoded.extend_from_slice(&symbol.raw().to_le_bytes());
        }
        None => encoded.push(0),
    }
    encoded.extend_from_slice(&(ty.type_argument_names.len() as u64).to_le_bytes());
    for argument in &ty.type_argument_names {
        write_optional_symbol(encoded, *argument);
    }
    write_optional_symbol(encoded, ty.target_module_hint);
    encoded.push(u8::from(ty.target_is_local_nominal));
    encoded.push(u8::from(ty.is_generic_or_structural_target));
    encoded.push(u8::from(ty.semantic_is_conservative));
}

fn read_provider_type_ref(cursor: &mut Cursor<&[u8]>) -> Option<ProviderTypeRef> {
    let last_name = match read_u8(cursor)? {
        0 => None,
        1 => Some(SymbolId::from_stable_hash(read_u64(cursor)?)),
        _ => return None,
    };
    let argument_len = read_len(cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut type_argument_names = decoded_sequence(argument_len);
    for _ in 0..argument_len {
        type_argument_names.push(read_optional_symbol(cursor)?);
    }
    let target_module_hint = read_optional_symbol(cursor)?;
    let target_is_local_nominal = read_bool(cursor)?;
    Some(ProviderTypeRef {
        last_name,
        type_argument_names,
        target_module_hint,
        target_is_local_nominal,
        is_generic_or_structural_target: read_bool(cursor)?,
        semantic_is_conservative: read_bool(cursor)?,
    })
}

fn provider_summary_symbols(summary: &ProviderSummary) -> BTreeSet<SymbolId> {
    let mut symbols = BTreeSet::new();
    for provider in summary.providers() {
        symbols.extend(provider.target.ty.last_name);
        symbols.extend(provider.target.ty.target_module_hint);
        symbols.extend(
            provider
                .target
                .ty
                .type_argument_names
                .iter()
                .flatten()
                .copied(),
        );
        symbols.extend(
            provider
                .trait_ref
                .as_ref()
                .and_then(|trait_ref| trait_ref.last_name),
        );
        if let Some(trait_ref) = &provider.trait_ref {
            symbols.extend(trait_ref.type_argument_names.iter().flatten().copied());
        }
        symbols.extend(provider.associated_methods.iter().copied());
        symbols.extend(provider.associated_values.iter().copied());
    }
    symbols
}

fn facade_fact_symbols(facts: &ModuleFacadeFacts) -> BTreeSet<SymbolId> {
    let mut symbols = facts.public_type_names().collect::<BTreeSet<_>>();
    for reexport in facts.public_reexports() {
        symbols.extend(reexport.exposed_name);
        collect_used_module_path_symbols(&reexport.source, &mut symbols);
    }
    for source in facts.provider_source_paths() {
        collect_used_module_path_symbols(&source.path, &mut symbols);
    }
    symbols
}

fn module_declaration_symbols(declarations: &ModuleDeclarations) -> BTreeSet<SymbolId> {
    let mut symbols = BTreeSet::new();
    symbols.extend(
        declarations
            .declarations
            .iter()
            .map(|declaration| declaration.name),
    );
    symbols.extend(declarations.package_roots.iter().copied());
    for path in &declarations.used_module_paths {
        collect_used_module_path_symbols(path, &mut symbols);
    }
    for import in &declarations.explicit_imports {
        symbols.insert(import.alias);
        collect_used_module_path_symbols(&import.path, &mut symbols);
    }
    symbols.extend(declarations.used_import_aliases.iter().copied());
    symbols
}

fn write_symbol_dictionary(
    encoded: &mut Vec<u8>,
    symbols: BTreeSet<SymbolId>,
    table: &SymbolTable,
) -> io::Result<()> {
    encoded.extend_from_slice(&(symbols.len() as u64).to_le_bytes());
    for symbol in symbols {
        let text = table.resolve(symbol).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot persist unresolved symbol {:#018x}", symbol.raw()),
            )
        })?;
        encoded.extend_from_slice(&symbol.raw().to_le_bytes());
        write_string(encoded, &text);
    }
    Ok(())
}

fn read_symbol_dictionary(
    cursor: &mut Cursor<&[u8]>,
    payload_len: usize,
) -> Option<Vec<(SymbolId, String)>> {
    let len = read_len(cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut dictionary = decoded_sequence(len);
    for _ in 0..len {
        let symbol = SymbolId::from_stable_hash(read_u64(cursor)?);
        let text = read_string(cursor, payload_len)?;
        (symbol == SymbolId::from_stable_hash(stable_hash(&text))).then_some(())?;
        dictionary.push((symbol, text));
    }
    dictionary
        .windows(2)
        .all(|pair| pair[0].0 < pair[1].0)
        .then_some(dictionary)
}

fn install_symbol_dictionary(
    dictionary: &[(SymbolId, String)],
    expected: BTreeSet<SymbolId>,
    symbols: &SymbolTable,
) -> Option<()> {
    dictionary
        .iter()
        .map(|(symbol, _)| *symbol)
        .eq(expected)
        .then_some(())?;
    for (symbol, text) in dictionary {
        (symbols.intern(text).ok()? == *symbol).then_some(())?;
    }
    Some(())
}

fn write_symbols(encoded: &mut Vec<u8>, symbols: &[SymbolId]) {
    encoded.extend_from_slice(&(symbols.len() as u64).to_le_bytes());
    for symbol in symbols {
        encoded.extend_from_slice(&symbol.raw().to_le_bytes());
    }
}

fn read_symbols(cursor: &mut Cursor<&[u8]>) -> Option<Vec<SymbolId>> {
    let len = read_len(cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut symbols = decoded_sequence(len);
    for _ in 0..len {
        symbols.push(SymbolId::from_stable_hash(read_u64(cursor)?));
    }
    Some(symbols)
}

fn write_optional_symbol(encoded: &mut Vec<u8>, symbol: Option<SymbolId>) {
    match symbol {
        Some(symbol) => {
            encoded.push(1);
            encoded.extend_from_slice(&symbol.raw().to_le_bytes());
        }
        None => encoded.push(0),
    }
}

fn read_optional_symbol(cursor: &mut Cursor<&[u8]>) -> Option<Option<SymbolId>> {
    match read_u8(cursor)? {
        0 => Some(None),
        1 => Some(Some(read_symbol(cursor)?)),
        _ => None,
    }
}

fn read_symbol(cursor: &mut Cursor<&[u8]>) -> Option<SymbolId> {
    Some(SymbolId::from_stable_hash(read_u64(cursor)?))
}

fn is_strictly_sorted<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn payload_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(PROVIDER_SUMMARY_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn provider_demand_plan_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(PROVIDER_DEMAND_PLAN_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn dependency_manifest_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(DEPENDENCY_MANIFEST_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn facade_facts_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(FACADE_FACTS_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn module_dependencies_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(MODULE_DEPENDENCIES_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn public_surface_facts_checksum(payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(PUBLIC_SURFACE_FACTS_PAYLOAD_DOMAIN);
    builder.write_bytes(payload);
    builder.finish()
}

fn parts_bytes(parts: [u64; 2]) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&parts[0].to_le_bytes());
    bytes[8..].copy_from_slice(&parts[1].to_le_bytes());
    bytes
}

fn write_parts(encoded: &mut Vec<u8>, parts: [u64; 2]) {
    for part in parts {
        encoded.extend_from_slice(&part.to_le_bytes());
    }
}

fn read_parts(cursor: &mut Cursor<&[u8]>) -> Option<[u64; 2]> {
    Some([read_u64(cursor)?, read_u64(cursor)?])
}

fn write_string(encoded: &mut Vec<u8>, value: &str) {
    encoded.extend_from_slice(&(value.len() as u64).to_le_bytes());
    encoded.extend_from_slice(value.as_bytes());
}

/// The checksum covers the entire remaining payload. Borrow it only after
/// checking that the record contains exactly the declared number of bytes.
fn read_payload(
    mut cursor: Cursor<&[u8]>,
    checksum: fn(&[u8]) -> QueryFingerprint,
) -> Option<&[u8]> {
    let len = read_len(&mut cursor, MAX_CACHE_PAYLOAD_BYTES)?;
    let expected = read_parts(&mut cursor)?;
    let tail = cursor
        .get_ref()
        .get(usize::try_from(cursor.position()).ok()?..)?;
    (tail.len() == len && checksum(tail).parts() == expected).then_some(tail)
}

fn read_string(cursor: &mut Cursor<&[u8]>, encoded_len: usize) -> Option<String> {
    let len = read_len(cursor, encoded_len)?;
    let start = usize::try_from(cursor.position()).ok()?;
    let end = start.checked_add(len)?;
    let text = std::str::from_utf8(cursor.get_ref().get(start..end)?).ok()?;
    cursor.set_position(end as u64);
    Some(text.to_owned())
}

// A count alone does not establish how many complete elements follow.
// Bound speculative reservation and grow only as elements are decoded.
fn decoded_sequence<T>(count: usize) -> Vec<T> {
    Vec::with_capacity(count.min(4096 / size_of::<T>().max(1)))
}

fn read_len(cursor: &mut Cursor<&[u8]>, limit: usize) -> Option<usize> {
    let len = usize::try_from(read_u64(cursor)?).ok()?;
    // Even a sequence of single-byte tags must fit in the remaining input.
    let remaining = cursor
        .get_ref()
        .len()
        .checked_sub(usize::try_from(cursor.position()).ok()?)?;
    (len <= limit && len <= remaining).then_some(len)
}

fn read_bool(cursor: &mut Cursor<&[u8]>) -> Option<bool> {
    match read_u8(cursor)? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn read_u8(cursor: &mut Cursor<&[u8]>) -> Option<u8> {
    let mut bytes = [0; 1];
    cursor.read_exact(&mut bytes).ok()?;
    Some(bytes[0])
}

fn read_u64(cursor: &mut Cursor<&[u8]>) -> Option<u64> {
    let mut bytes = [0; 8];
    cursor.read_exact(&mut bytes).ok()?;
    Some(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(name: &str) -> nia_test_support::TestDir {
        nia_test_support::test_dir(&format!("frontend-cache-{name}"))
    }

    #[test]
    fn decoded_sequences_grow_only_as_elements_arrive() {
        let mut items = decoded_sequence::<[u8; 128]>(MAX_CACHE_SEQUENCE_LEN);
        assert!(items.capacity() <= 32);
        items.extend([[0; 128]; 64]);
        assert_eq!(items.len(), 64);
    }

    #[test]
    fn cache_decoding_rejects_lengths_beyond_remaining_input() {
        let mut bytes = 4u64.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"abc");
        assert_eq!(
            read_len(&mut Cursor::new(bytes.as_slice()), MAX_CACHE_SEQUENCE_LEN),
            None
        );
        bytes.push(b'd');
        assert_eq!(
            read_len(&mut Cursor::new(bytes.as_slice()), MAX_CACHE_SEQUENCE_LEN),
            Some(4)
        );
        assert_eq!(read_len(&mut Cursor::new(bytes.as_slice()), 3), None);
    }

    #[test]
    fn cache_payload_borrows_the_exact_checked_record_tail() {
        let mut bytes = encode_provider_summary(
            FrontendProviderSummaryCacheKey::from_parts([1, 2]),
            FrontendCacheNamespace::from_parts([3, 4]),
            &StableModuleKey::from_source_identity(SourceIdentity::new("src/main.nia")),
            ItemSignatureFingerprint::from_parts([5, 6]),
            &ProviderSummary::default(),
            &SymbolTable::new(),
        )
        .unwrap();
        let decoded = decode_provider_summary(&bytes).unwrap();
        assert_eq!(
            decoded.payload.as_ptr(),
            bytes[bytes.len() - decoded.payload.len()..].as_ptr()
        );
        assert!(decode_provider_summary(&bytes[..bytes.len() - 1]).is_none());
        bytes.push(0);
        assert!(decode_provider_summary(&bytes).is_none());
        bytes.pop();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(decode_provider_summary(&bytes).is_none());
    }

    #[test]
    fn cache_entry_size_limit_is_shared_by_all_publishers() {
        validate_cache_entry_size(MAX_CACHE_ENTRY_BYTES).expect("limit itself is valid");
        let error =
            validate_cache_entry_size(MAX_CACHE_ENTRY_BYTES + 1).expect_err("oversized entry");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn stale_corruption_retirement_preserves_replacement() {
        let root = test_root("stale-retirement");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::write(&path, b"corrupt").expect("write corrupt entry");
        let observed = read_cache_entry(&path)
            .expect("read corrupt entry")
            .expect("cache entry must exist");
        fs::write(&path, b"replacement").expect("publish replacement");

        retire_corrupt(&path, &observed);

        assert_eq!(fs::read(&path).expect("read replacement"), b"replacement");
    }

    #[test]
    fn oversized_retirement_preserves_bounded_replacement() {
        let root = test_root("oversized-retirement");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        {
            let file = fs::File::create(&path).expect("create oversized entry");
            file.set_len((MAX_CACHE_ENTRY_BYTES + 1) as u64)
                .expect("extend oversized entry");
        }
        fs::write(&path, b"replacement").expect("publish replacement");

        retire_oversized(&path);

        assert_eq!(fs::read(&path).expect("read replacement"), b"replacement");
    }

    #[test]
    fn mutation_locks_are_bounded_per_product_directory() {
        let root = test_root("bounded-locks");
        for index in 0..64 {
            let path = root.join(format!("{index:02x}000000000000000000000000000000.bin"));
            atomic_publish(&path, b"record").unwrap();
            retire_corrupt(&path, b"record");
            assert!(!path.exists());
        }
        let count = fs::read_dir(&root).unwrap().count();
        assert!((1..=16).contains(&count), "left {count} coordination files");
    }

    #[test]
    fn existing_record_skips_mutation_coordination() {
        let root = test_root("installed-publication");
        let path = root.join("abc.fpd");
        fs::write(&path, b"installed").unwrap();
        atomic_publish(&path, b"second").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"installed");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_linked_record_even_if_target_exists() {
        let root = test_root("linked-publication");
        let path = root.join("abc.fpd");
        let target = root.join("outside");
        fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(atomic_publish(&path, b"record").is_err());
        assert_eq!(fs::read(target).unwrap(), b"untouched");
        assert!(path.is_symlink());
    }

    #[test]
    fn concurrent_publication_installs_one_complete_record() {
        let root = test_root("publication-winner");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for bytes in [b"first".as_slice(), b"second".as_slice()] {
                let (ready, path) = (&ready, &path);
                scope.spawn(move || {
                    ready.wait();
                    atomic_publish(path, bytes).unwrap();
                });
            }
        });
        assert!(matches!(
            fs::read(&path).unwrap().as_slice(),
            b"first" | b"second"
        ));
        assert!(
            fs::read_dir(&root)
                .expect("list cache directory")
                .all(|entry| !entry
                    .expect("list cache entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with("nia-frontend-cache-"))
        );
    }

    #[test]
    fn failed_publication_reclaims_staging_file() {
        let root = test_root("failed-publication");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::create_dir(root.join("mutation-e.lock")).expect("block coordination after staging");

        assert!(atomic_publish(&path, b"cache record").is_err());

        assert!(!path.exists());
        assert!(root.join("mutation-e.lock").is_dir());
        assert!(
            fs::read_dir(&root)
                .expect("list cache directory")
                .all(|entry| !entry
                    .expect("list cache entry")
                    .file_name()
                    .to_string_lossy()
                    .starts_with("nia-frontend-cache-"))
        );
    }

    #[test]
    fn dependency_manifest_identity_rejects_each_stale_field() {
        let root = test_root("dependency-manifest-identity");
        let cache = PersistentFrontendCache::new(root.to_path_buf());
        let key = FrontendSourceCacheKey::from_parts([1, 2]);
        let stale_key = FrontendSourceCacheKey::from_parts([3, 4]);
        let namespace = FrontendCacheNamespace::from_parts([5, 6]);
        let stale_namespace = FrontendCacheNamespace::from_parts([7, 8]);
        let module = StableModuleKey::from_source_identity(SourceIdentity::new("src/main.nia"));
        let stale_module =
            StableModuleKey::from_source_identity(SourceIdentity::new("src/other.nia"));
        let source = SourceContentFingerprint::from_parts([9, 10]);
        let stale_source = SourceContentFingerprint::from_parts([11, 12]);
        let item_signature = ItemSignatureFingerprint::from_parts([13, 14]);

        cache
            .publish_dependency_manifest(key, namespace, &module, source, item_signature)
            .expect("publish dependency manifest");
        assert_eq!(
            cache
                .load_dependency_manifest(key, namespace, &module, source)
                .expect("load dependency manifest"),
            DependencyManifestCacheLookup::Hit(item_signature)
        );

        let path = cache.dependency_manifest_path(key);
        for stale in [
            encode_dependency_manifest(stale_key, namespace, &module, source, item_signature),
            encode_dependency_manifest(key, stale_namespace, &module, source, item_signature),
            encode_dependency_manifest(key, namespace, &stale_module, source, item_signature),
            encode_dependency_manifest(key, namespace, &module, stale_source, item_signature),
        ] {
            fs::write(&path, stale).expect("install stale dependency manifest");
            assert_eq!(
                cache
                    .load_dependency_manifest(key, namespace, &module, source)
                    .expect("load stale dependency manifest"),
                DependencyManifestCacheLookup::Corrupt
            );
            assert!(!path.exists());
        }
    }

    #[test]
    fn trait_provider_demand_plans_restore_both_owner_package_symbols() {
        let root = test_root("trait-provider-owner-symbols");
        let cache = PersistentFrontendCache::new(root.to_path_buf());
        let sources = SourceDatabase::new();
        let entry = SourcePath::new("src/main.nia");
        sources
            .set_source(entry.clone(), "fun main() () {}")
            .expect("install source");
        let symbols = SymbolTable::new();
        let demands = HashSet::from([ProviderDemand {
            source_path: entry.clone(),
            request: ProviderRequest::TraitImpl {
                target_type_name: Some(symbols.intern("Widget").unwrap()),
                target_package: Some(symbols.intern("models").unwrap()),
                target_module_segments: vec![symbols.intern("types").unwrap()],
                trait_name: symbols.intern("Show").unwrap(),
                trait_package: Some(symbols.intern("display").unwrap()),
                trait_type_arguments: Vec::new(),
            },
        }]);
        let identity = ProviderDemandPlanIdentity {
            key: FrontendProviderDemandPlanCacheKey::from_parts([1, 2]),
            namespace: FrontendCacheNamespace::from_parts([3, 4]),
            entry: &entry.identity(),
            module_map: nia_loader_contract::FrontendModuleMapFingerprint::from_parts([5, 6]),
            package_root_used_paths: false,
        };
        cache
            .publish_provider_demand_plan(
                identity,
                std::slice::from_ref(&entry),
                &demands,
                &sources,
                &symbols,
            )
            .expect("publish provider plan");
        let restored_symbols = SymbolTable::new();
        let restored = cache
            .load_provider_demand_plan(identity, &[entry], &sources, &restored_symbols)
            .expect("restore provider plan");
        let ProviderDemandPlanCacheLookup::Hit(restored) = restored else {
            panic!("a plan with package ownership must remain reusable");
        };
        assert_eq!(restored.demands, demands);
    }

    #[test]
    fn all_frontend_products_share_the_versioned_namespace_root() {
        let root = test_root("namespace-root");
        let cache = PersistentFrontendCache::new(root.to_path_buf());
        let provider_key = FrontendProviderSummaryCacheKey::from_parts([1, 2]);
        let plan_key = FrontendProviderDemandPlanCacheKey::from_parts([3, 4]);
        let provider_path = cache.provider_summary_path(provider_key);
        let plan_path = cache.provider_demand_plan_directory(plan_key);
        let expected_root = root
            .join("artifacts/frontend")
            .join(FRONTEND_CACHE.path_component);
        assert_eq!(
            provider_path.parent().and_then(Path::parent),
            Some(expected_root.as_path())
        );
        assert_eq!(
            plan_path.parent().and_then(Path::parent),
            Some(expected_root.as_path())
        );
        assert_eq!(
            provider_path.parent().and_then(Path::parent),
            plan_path.parent().and_then(Path::parent)
        );
    }
}
