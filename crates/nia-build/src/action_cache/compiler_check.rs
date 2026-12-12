// SPDX-License-Identifier: GPL-3.0-or-later
//! Successful zero-diagnostic compiler-check records.
//!
//! Lookup validates the complete logical source manifest. Records contain no
//! session-local checked program and are published only from the final loader
//! manifest of the successful check; warnings and incomplete closures remain
//! uncacheable.

use std::{
    fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use nia_compat::formats::{COMPILER_CHECK_CACHE, COMPILER_CHECK_ENTRY};
use nia_compiler_query::{SourceContentFingerprint, frontend_program_source_fingerprint};
use nia_driver::{SourceInputContent, SourceInputManifest};
use nia_imports::StableModuleKey;
use nia_query::{FingerprintDomain, QueryFingerprint, QueryFingerprintBuilder};
use nia_source::SourceIdentity;
use nia_target_config::BuildProfile;
use nia_toolchain::ToolchainIdentity;

use super::{
    ActionCacheInvalidation, ActionCacheMissReason, BoundedCacheEntry, CACHE_STAGE_SEQUENCE,
    MAX_COMPILER_CACHE_ENTRY_BYTES, ensure_cache_directory, fingerprint_text,
    logical_path_identity, package_roots_identity, read_bounded_compiler_cache_entry, read_bytes,
    read_fingerprint, read_u64, typed_action_identity, validate_cache_namespace,
    validate_compiler_cache_entry_size, write_bytes, write_fingerprint, write_text,
};
use crate::{
    ActionKey, ActionKind, ArtifactConfiguration, ArtifactLinkage, ArtifactLto, CompilationMode,
    DebugInfo, OptimizationMode, PanicStrategy, PlanModule, PlanPackage, Runtime,
    SystemLibraryMode,
    lock::{LockWaitObserver, ScopedFileLock},
};
use nia_target::TargetConfig;

pub(super) const COMPILER_CHECK_COMPILER_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.compiler");
pub(super) const COMPILER_CHECK_RESOURCE_LAYOUT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.resource-layout");
pub(super) const COMPILER_CHECK_STANDARD_LIBRARY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.standard-library");
pub(super) const COMPILER_CHECK_BUILD_PROTOCOL_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.build-protocol");
pub(super) const COMPILER_CHECK_MODULE_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.module");
pub(super) const COMPILER_CHECK_PACKAGE_ROOTS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.package-roots");
pub(super) const COMPILER_CHECK_TARGET_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.target");
pub(super) const COMPILER_CHECK_PROFILE_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.profile");
pub(super) const COMPILER_CHECK_COMPILATION_MODE_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.compilation-mode");
pub(super) const COMPILER_CHECK_OPTIMIZATION_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.optimization");
pub(super) const COMPILER_CHECK_RUNTIME_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.runtime");
pub(super) const COMPILER_CHECK_CONFIGURATION_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.configuration");
const COMPILER_CHECK_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new(nia_compat::identities::COMPILER_CHECK_ACTION.name);
const COMPILER_CHECK_FINGERPRINT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.build.compiler-check.fingerprint");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToolchainComponents {
    compiler: QueryFingerprint,
    resource_layout: QueryFingerprint,
    standard_library: QueryFingerprint,
    build_protocol: QueryFingerprint,
}

impl ToolchainComponents {
    fn new(identity: &ToolchainIdentity) -> Self {
        Self {
            compiler: text_fingerprint(COMPILER_CHECK_COMPILER_DOMAIN, identity.compiler_version()),
            resource_layout: integer_fingerprint(
                COMPILER_CHECK_RESOURCE_LAYOUT_DOMAIN,
                u64::from(identity.protocol_epoch()),
            ),
            standard_library: integer_fingerprint(
                COMPILER_CHECK_STANDARD_LIBRARY_DOMAIN,
                u64::from(identity.protocol_epoch()),
            ),
            build_protocol: integer_fingerprint(
                COMPILER_CHECK_BUILD_PROTOCOL_DOMAIN,
                u64::from(identity.protocol_epoch()),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FingerprintComponents {
    pub(super) sources: QueryFingerprint,
    pub(super) module: QueryFingerprint,
    pub(super) package_roots: QueryFingerprint,
    pub(super) target: QueryFingerprint,
    pub(super) profile: QueryFingerprint,
    pub(super) compilation_mode: QueryFingerprint,
    pub(super) optimization: QueryFingerprint,
    pub(super) runtime: QueryFingerprint,
    pub(super) configuration: QueryFingerprint,
    pub(super) compiler: QueryFingerprint,
    pub(super) resource_layout: QueryFingerprint,
    pub(super) standard_library: QueryFingerprint,
    pub(super) build_protocol: QueryFingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FingerprintSet {
    pub(super) cache_key: QueryFingerprint,
    pub(super) fingerprint: QueryFingerprint,
    pub(super) components: FingerprintComponents,
}

struct FingerprintSetInput<'a> {
    action_identity: &'a [u8],
    module: &'a [u8],
    package_roots: &'a [u8],
    target: &'a [u8],
    profile: u8,
    compilation_mode: u8,
    optimization: u8,
    runtime: u8,
    configuration: &'a [u8],
    sources: QueryFingerprint,
    toolchain: ToolchainComponents,
}

impl FingerprintSet {
    fn new(input: FingerprintSetInput<'_>) -> Self {
        let cache_key = action_identity_fingerprint(input.action_identity);
        let components = FingerprintComponents {
            sources: input.sources,
            module: bytes_fingerprint(COMPILER_CHECK_MODULE_DOMAIN, input.module),
            package_roots: bytes_fingerprint(
                COMPILER_CHECK_PACKAGE_ROOTS_DOMAIN,
                input.package_roots,
            ),
            target: bytes_fingerprint(COMPILER_CHECK_TARGET_DOMAIN, input.target),
            profile: integer_fingerprint(COMPILER_CHECK_PROFILE_DOMAIN, u64::from(input.profile)),
            compilation_mode: integer_fingerprint(
                COMPILER_CHECK_COMPILATION_MODE_DOMAIN,
                u64::from(input.compilation_mode),
            ),
            optimization: integer_fingerprint(
                COMPILER_CHECK_OPTIMIZATION_DOMAIN,
                u64::from(input.optimization),
            ),
            runtime: integer_fingerprint(COMPILER_CHECK_RUNTIME_DOMAIN, u64::from(input.runtime)),
            configuration: bytes_fingerprint(
                COMPILER_CHECK_CONFIGURATION_DOMAIN,
                input.configuration,
            ),
            compiler: input.toolchain.compiler,
            resource_layout: input.toolchain.resource_layout,
            standard_library: input.toolchain.standard_library,
            build_protocol: input.toolchain.build_protocol,
        };
        Self {
            cache_key,
            fingerprint: combined_fingerprint(cache_key, components),
            components,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceRecord {
    pub(super) identity: String,
    pub(super) fingerprint: SourceContentFingerprint,
    pub(super) byte_len: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct CompilerCheckCacheIdentity {
    pub(super) fingerprints: FingerprintSet,
    pub(super) action: Vec<u8>,
    pub(super) module: Vec<u8>,
    pub(super) package_roots: Vec<u8>,
    pub(super) target: Vec<u8>,
    pub(super) profile: u8,
    pub(super) compilation_mode: u8,
    pub(super) optimization: u8,
    pub(super) runtime: u8,
    pub(super) configuration: Vec<u8>,
    pub(super) sources: Vec<SourceRecord>,
}

pub(crate) struct CompilerCheckCacheIdentityInput<'a> {
    pub(crate) action: &'a ActionKey,
    pub(crate) module: &'a PlanModule,
    pub(crate) packages: &'a [PlanPackage],
    pub(crate) source_packages: Option<QueryFingerprint>,
    pub(crate) target: &'a TargetConfig,
    pub(crate) profile: BuildProfile,
    pub(crate) compilation_mode: CompilationMode,
    pub(crate) runtime: Runtime,
    pub(crate) configuration: &'a ArtifactConfiguration,
    pub(crate) manifest: &'a SourceInputManifest,
    pub(crate) toolchain: &'a ToolchainIdentity,
    /// The driver's CPU model and features for the resolved CPU level.
    pub(crate) cpu: &'a str,
}

pub(super) struct CompilerInputs {
    pub(super) action: Vec<u8>,
    pub(super) module: Vec<u8>,
    pub(super) package_roots: Vec<u8>,
    pub(super) target: Vec<u8>,
    pub(super) profile: u8,
    pub(super) compilation_mode: u8,
    pub(super) optimization: u8,
    pub(super) runtime: u8,
    pub(super) configuration: Vec<u8>,
}

impl CompilerCheckCacheIdentity {
    pub(crate) fn new(input: CompilerCheckCacheIdentityInput<'_>) -> Option<Self> {
        let module_identity = module_identity(input.module);
        let mut package_roots = package_roots_identity(
            input.packages,
            std::iter::once(&input.module.root_source)
                .chain(input.module.imports.iter().map(|import| &import.path)),
        )?;
        if let Some(packages) = input.source_packages {
            for part in packages.parts() {
                package_roots.extend_from_slice(&part.to_le_bytes());
            }
        }
        let target_identity = target_identity(input.target, input.cpu);
        let profile = profile_tag(input.profile);
        let compilation_mode = compilation_mode_tag(input.compilation_mode);
        let optimization = optimization_tag(input.module.optimization);
        let runtime = runtime_tag(input.runtime);
        let configuration = artifact_configuration_identity(input.configuration);
        let action_identity = typed_action_identity(
            input.action,
            &ActionKind::CompilerCheck {
                module: input.module.key.clone(),
                target: *input.target,
                runtime: input.runtime,
                mode: input.compilation_mode,
                configuration: input.configuration.clone(),
            },
        );
        Self::from_inputs(
            CompilerInputs {
                action: action_identity,
                module: module_identity,
                package_roots,
                target: target_identity,
                profile,
                compilation_mode,
                optimization,
                runtime,
                configuration,
            },
            input.manifest,
            input.toolchain,
        )
    }

    pub(super) fn from_inputs(
        inputs: CompilerInputs,
        manifest: &SourceInputManifest,
        toolchain: &ToolchainIdentity,
    ) -> Option<Self> {
        let CompilerInputs {
            action,
            module,
            package_roots,
            target,
            profile,
            compilation_mode,
            optimization,
            runtime,
            configuration,
        } = inputs;
        Some(Self {
            fingerprints: FingerprintSet::new(FingerprintSetInput {
                action_identity: &action,
                module: &module,
                package_roots: &package_roots,
                target: &target,
                profile,
                compilation_mode,
                optimization,
                runtime,
                configuration: &configuration,
                sources: QueryFingerprint::from_parts(manifest.fingerprint()?.parts()),
                toolchain: ToolchainComponents::new(toolchain),
            }),
            action,
            module,
            package_roots,
            target,
            profile,
            compilation_mode,
            optimization,
            runtime,
            configuration,
            sources: source_records(manifest)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompilerCheckCacheLookup {
    Hit,
    Miss(ActionCacheMissReason),
}

#[derive(Debug)]
pub(crate) struct CompilerCheckCache {
    root: PathBuf,
    lock_observer: Option<LockWaitObserver>,
}

impl CompilerCheckCache {
    #[cfg(test)]
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::new_with_lock_observer(root, None)
    }

    pub(crate) fn new_with_lock_observer(
        root: PathBuf,
        lock_observer: Option<LockWaitObserver>,
    ) -> Self {
        Self {
            root,
            lock_observer,
        }
    }

    pub(crate) fn lookup(
        &self,
        identity: &CompilerCheckCacheIdentity,
    ) -> io::Result<CompilerCheckCacheLookup> {
        let path = self.path(identity.fingerprints);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid compiler-check cache path"))?;
        if let Err(error) = validate_cache_namespace(&self.root, parent)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let encoded = match read_bounded_compiler_cache_entry(&path) {
            Ok(BoundedCacheEntry::Bytes(encoded)) => encoded,
            Ok(BoundedCacheEntry::Oversized) => {
                self.retire_oversized(&path)?;
                return Ok(CompilerCheckCacheLookup::Miss(
                    ActionCacheMissReason::Corrupt,
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return self.lookup_invalidation(identity);
            }
            Err(error) => return Err(error),
        };
        let Some(entry) = decode_entry(&encoded) else {
            self.retire_corrupt(&path, &encoded)?;
            return Ok(CompilerCheckCacheLookup::Miss(
                ActionCacheMissReason::Corrupt,
            ));
        };
        if !entry_matches(&entry, identity) || path != self.path(entry.fingerprints) {
            self.retire_corrupt(&path, &encoded)?;
            return Ok(CompilerCheckCacheLookup::Miss(
                ActionCacheMissReason::Corrupt,
            ));
        }
        Ok(CompilerCheckCacheLookup::Hit)
    }

    pub(crate) fn publish(&self, identity: &CompilerCheckCacheIdentity) -> io::Result<()> {
        if self.lookup(identity)? == CompilerCheckCacheLookup::Hit {
            return Ok(());
        }
        let path = self.path(identity.fingerprints);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid compiler-check cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let staged = parent.join(format!(
            ".nia-compiler-check-cache-{}-{}.tmp",
            std::process::id(),
            CACHE_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let encoded = encode_entry(identity);
        validate_compiler_cache_entry_size(&encoded)?;
        let result = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staged)?;
            file.write_all(&encoded)?;
            file.sync_all()?;
            drop(file);
            self.install_immutable_entry(&staged, &path, identity)?;
            nia_compat::sync_directory(parent)
        })();
        if result.is_err() || staged.exists() {
            let _ = fs::remove_file(&staged);
        }
        result
    }

    fn lookup_invalidation(
        &self,
        expected: &CompilerCheckCacheIdentity,
    ) -> io::Result<CompilerCheckCacheLookup> {
        let directory = self.key_dir(expected.fingerprints.cache_key);
        if let Err(error) = validate_cache_namespace(&self.root, &directory) {
            if error.kind() == io::ErrorKind::NotFound {
                return Ok(CompilerCheckCacheLookup::Miss(
                    ActionCacheMissReason::NotFound,
                ));
            }
            return Err(error);
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CompilerCheckCacheLookup::Miss(
                    ActionCacheMissReason::NotFound,
                ));
            }
            Err(error) => return Err(error),
        };
        let mut nearest = None::<(usize, QueryFingerprint, Vec<ActionCacheInvalidation>)>;
        let mut corrupt = false;
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("entry") {
                continue;
            }
            let encoded = match read_bounded_compiler_cache_entry(&path)? {
                BoundedCacheEntry::Bytes(encoded) => encoded,
                BoundedCacheEntry::Oversized => {
                    self.retire_oversized(&path)?;
                    corrupt = true;
                    continue;
                }
            };
            let Some(entry) = decode_entry(&encoded) else {
                self.retire_corrupt(&path, &encoded)?;
                corrupt = true;
                continue;
            };
            if entry.fingerprints.cache_key != expected.fingerprints.cache_key
                || path != self.path(entry.fingerprints)
            {
                self.retire_corrupt(&path, &encoded)?;
                corrupt = true;
                continue;
            }
            let reasons = invalidations(
                entry.fingerprints.components,
                expected.fingerprints.components,
            );
            let candidate = (reasons.len(), entry.fingerprints.fingerprint, reasons);
            if nearest
                .as_ref()
                .is_none_or(|current| (candidate.0, candidate.1) < (current.0, current.1))
            {
                nearest = Some(candidate);
            }
        }
        if let Some((_, _, reasons)) = nearest {
            Ok(CompilerCheckCacheLookup::Miss(
                ActionCacheMissReason::Invalidated(reasons),
            ))
        } else if corrupt {
            Ok(CompilerCheckCacheLookup::Miss(
                ActionCacheMissReason::Corrupt,
            ))
        } else {
            Ok(CompilerCheckCacheLookup::Miss(
                ActionCacheMissReason::NotFound,
            ))
        }
    }

    fn key_dir(&self, cache_key: QueryFingerprint) -> PathBuf {
        self.root
            .join("actions")
            .join("compiler-checks")
            .join(COMPILER_CHECK_CACHE.path_component)
            .join(fingerprint_text(cache_key))
    }

    fn path(&self, fingerprints: FingerprintSet) -> PathBuf {
        self.key_dir(fingerprints.cache_key).join(format!(
            "{}.entry",
            fingerprint_text(fingerprints.fingerprint)
        ))
    }

    fn install_immutable_entry(
        &self,
        staged: &Path,
        path: &Path,
        identity: &CompilerCheckCacheIdentity,
    ) -> io::Result<()> {
        let _lock = self.acquire_mutation_lock(path)?;
        for _ in 0..4 {
            match fs::hard_link(staged, path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    match read_bounded_compiler_cache_entry(path)? {
                        BoundedCacheEntry::Bytes(encoded)
                            if decode_entry(&encoded)
                                .is_some_and(|entry| entry_matches(&entry, identity)) =>
                        {
                            return Ok(());
                        }
                        BoundedCacheEntry::Bytes(_) | BoundedCacheEntry::Oversized => {}
                    }
                    match fs::remove_file(path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "compiler-check cache entry changed during publication",
        ))
    }

    fn retire_corrupt(&self, path: &Path, observed: &[u8]) -> io::Result<()> {
        let _lock = self.acquire_mutation_lock(path)?;
        match read_bounded_compiler_cache_entry(path) {
            Ok(BoundedCacheEntry::Bytes(current)) if current == observed => {
                match fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                }
            }
            Ok(BoundedCacheEntry::Oversized) => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
            Ok(BoundedCacheEntry::Bytes(_)) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn retire_oversized(&self, path: &Path) -> io::Result<()> {
        let _lock = self.acquire_mutation_lock(path)?;
        match fs::metadata(path) {
            Ok(metadata) if metadata.len() > MAX_COMPILER_CACHE_ENTRY_BYTES as u64 => {
                match fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                }
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn acquire_mutation_lock(&self, path: &Path) -> io::Result<ScopedFileLock> {
        let mut builder = QueryFingerprintBuilder::new(super::ACTION_CACHE_MUTATION_LOCK_DOMAIN);
        builder.write_bytes(path.as_os_str().as_encoded_bytes());
        let lock = self
            .root
            .join("coordination")
            .join("action-cache-mutations")
            .join("compiler-checks")
            .join(COMPILER_CHECK_CACHE.path_component);
        ensure_cache_directory(&self.root, &lock)?;
        let lock = lock.join(format!("{}.lock", fingerprint_text(builder.finish())));
        let result = match &self.lock_observer {
            Some(observer) => ScopedFileLock::acquire_interruptible_observed(
                lock,
                || false,
                |event| observer.observe(event),
            )?,
            None => ScopedFileLock::acquire_interruptible(lock, || false)?,
        };
        result.ok_or_else(|| io::Error::other("action-cache mutation lock was cancelled"))
    }
}

#[derive(Debug)]
struct DecodedEntry {
    fingerprints: FingerprintSet,
    action: Vec<u8>,
    module: Vec<u8>,
    package_roots: Vec<u8>,
    target: Vec<u8>,
    profile: u8,
    compilation_mode: u8,
    optimization: u8,
    runtime: u8,
    configuration: Vec<u8>,
    sources: Vec<SourceRecord>,
}

fn encode_entry(identity: &CompilerCheckCacheIdentity) -> Vec<u8> {
    let mut encoded = Vec::new();
    encoded.extend_from_slice(COMPILER_CHECK_ENTRY.magic);
    write_fingerprint_set(&mut encoded, identity.fingerprints);
    write_bytes(&mut encoded, &identity.action);
    write_bytes(&mut encoded, &identity.module);
    write_bytes(&mut encoded, &identity.package_roots);
    write_bytes(&mut encoded, &identity.target);
    encoded.push(identity.profile);
    encoded.push(identity.compilation_mode);
    encoded.push(identity.optimization);
    encoded.push(identity.runtime);
    write_bytes(&mut encoded, &identity.configuration);
    encoded.extend_from_slice(&(identity.sources.len() as u64).to_le_bytes());
    for source in &identity.sources {
        write_text(&mut encoded, &source.identity);
        write_fingerprint(
            &mut encoded,
            QueryFingerprint::from_parts(source.fingerprint.parts()),
        );
        encoded.extend_from_slice(&(source.byte_len as u64).to_le_bytes());
    }
    encoded
}

fn decode_entry(encoded: &[u8]) -> Option<DecodedEntry> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    std::io::Read::read_exact(&mut cursor, &mut magic).ok()?;
    (magic == *COMPILER_CHECK_ENTRY.magic).then_some(())?;
    let fingerprints = read_fingerprint_set(&mut cursor)?;
    let action = read_bytes(&mut cursor, encoded.len())?;
    let module = read_bytes(&mut cursor, encoded.len())?;
    let package_roots = read_bytes(&mut cursor, encoded.len())?;
    let target = read_bytes(&mut cursor, encoded.len())?;
    let profile = read_tag(&mut cursor, 2)?;
    let compilation_mode = read_tag(&mut cursor, 2)?;
    let optimization = read_tag(&mut cursor, 6)?;
    let runtime = read_tag(&mut cursor, 2)?;
    let configuration = read_bytes(&mut cursor, encoded.len())?;
    let source_len = usize::try_from(read_u64(&mut cursor)?).ok()?;
    (source_len <= encoded.len()).then_some(())?;
    let mut sources = Vec::with_capacity(source_len);
    for _ in 0..source_len {
        let identity = String::from_utf8(read_bytes(&mut cursor, encoded.len())?).ok()?;
        (SourceIdentity::new(&identity).normalized_path() == identity).then_some(())?;
        let fingerprint =
            SourceContentFingerprint::from_parts(read_fingerprint(&mut cursor)?.parts());
        let byte_len = usize::try_from(read_u64(&mut cursor)?).ok()?;
        sources.push(SourceRecord {
            identity,
            fingerprint,
            byte_len,
        });
    }
    (usize::try_from(cursor.position()).ok()? == encoded.len()).then_some(())?;
    sources
        .windows(2)
        .all(|pair| pair[0].identity < pair[1].identity)
        .then_some(())?;
    let source_fingerprint = source_records_fingerprint(&sources);
    let components = FingerprintComponents {
        sources: source_fingerprint,
        module: bytes_fingerprint(COMPILER_CHECK_MODULE_DOMAIN, &module),
        package_roots: bytes_fingerprint(COMPILER_CHECK_PACKAGE_ROOTS_DOMAIN, &package_roots),
        target: bytes_fingerprint(COMPILER_CHECK_TARGET_DOMAIN, &target),
        profile: integer_fingerprint(COMPILER_CHECK_PROFILE_DOMAIN, u64::from(profile)),
        compilation_mode: integer_fingerprint(
            COMPILER_CHECK_COMPILATION_MODE_DOMAIN,
            u64::from(compilation_mode),
        ),
        optimization: integer_fingerprint(
            COMPILER_CHECK_OPTIMIZATION_DOMAIN,
            u64::from(optimization),
        ),
        runtime: integer_fingerprint(COMPILER_CHECK_RUNTIME_DOMAIN, u64::from(runtime)),
        configuration: bytes_fingerprint(COMPILER_CHECK_CONFIGURATION_DOMAIN, &configuration),
        compiler: fingerprints.components.compiler,
        resource_layout: fingerprints.components.resource_layout,
        standard_library: fingerprints.components.standard_library,
        build_protocol: fingerprints.components.build_protocol,
    };
    (components == fingerprints.components).then_some(())?;
    (action_fingerprint(&action)? == fingerprints.cache_key).then_some(())?;
    (combined_fingerprint(fingerprints.cache_key, components) == fingerprints.fingerprint)
        .then_some(DecodedEntry {
            fingerprints,
            action,
            module,
            package_roots,
            target,
            profile,
            compilation_mode,
            optimization,
            runtime,
            configuration,
            sources,
        })
}

fn write_fingerprint_set(encoded: &mut Vec<u8>, fingerprints: FingerprintSet) {
    for fingerprint in [
        fingerprints.cache_key,
        fingerprints.fingerprint,
        fingerprints.components.sources,
        fingerprints.components.module,
        fingerprints.components.package_roots,
        fingerprints.components.target,
        fingerprints.components.profile,
        fingerprints.components.compilation_mode,
        fingerprints.components.optimization,
        fingerprints.components.runtime,
        fingerprints.components.configuration,
        fingerprints.components.compiler,
        fingerprints.components.resource_layout,
        fingerprints.components.standard_library,
        fingerprints.components.build_protocol,
    ] {
        write_fingerprint(encoded, fingerprint);
    }
}

fn read_fingerprint_set(cursor: &mut Cursor<&[u8]>) -> Option<FingerprintSet> {
    Some(FingerprintSet {
        cache_key: read_fingerprint(cursor)?,
        fingerprint: read_fingerprint(cursor)?,
        components: FingerprintComponents {
            sources: read_fingerprint(cursor)?,
            module: read_fingerprint(cursor)?,
            package_roots: read_fingerprint(cursor)?,
            target: read_fingerprint(cursor)?,
            profile: read_fingerprint(cursor)?,
            compilation_mode: read_fingerprint(cursor)?,
            optimization: read_fingerprint(cursor)?,
            runtime: read_fingerprint(cursor)?,
            configuration: read_fingerprint(cursor)?,
            compiler: read_fingerprint(cursor)?,
            resource_layout: read_fingerprint(cursor)?,
            standard_library: read_fingerprint(cursor)?,
            build_protocol: read_fingerprint(cursor)?,
        },
    })
}

fn entry_matches(entry: &DecodedEntry, identity: &CompilerCheckCacheIdentity) -> bool {
    entry.fingerprints == identity.fingerprints
        && entry.action == identity.action
        && entry.module == identity.module
        && entry.package_roots == identity.package_roots
        && entry.target == identity.target
        && entry.profile == identity.profile
        && entry.compilation_mode == identity.compilation_mode
        && entry.optimization == identity.optimization
        && entry.runtime == identity.runtime
        && entry.configuration == identity.configuration
        && entry.sources == identity.sources
}

pub(super) fn invalidations(
    found: FingerprintComponents,
    expected: FingerprintComponents,
) -> Vec<ActionCacheInvalidation> {
    let mut reasons = Vec::new();
    for (changed, reason) in [
        (
            found.sources != expected.sources,
            ActionCacheInvalidation::Sources,
        ),
        (
            found.module != expected.module,
            ActionCacheInvalidation::Module,
        ),
        (
            found.package_roots != expected.package_roots,
            ActionCacheInvalidation::PackageRoots,
        ),
        (
            found.target != expected.target,
            ActionCacheInvalidation::Target,
        ),
        (
            found.profile != expected.profile,
            ActionCacheInvalidation::Profile,
        ),
        (
            found.compilation_mode != expected.compilation_mode,
            ActionCacheInvalidation::CompilationMode,
        ),
        (
            found.optimization != expected.optimization,
            ActionCacheInvalidation::Optimization,
        ),
        (
            found.runtime != expected.runtime,
            ActionCacheInvalidation::Runtime,
        ),
        (
            found.configuration != expected.configuration,
            ActionCacheInvalidation::Artifact,
        ),
        (
            found.compiler != expected.compiler,
            ActionCacheInvalidation::Compiler,
        ),
        (
            found.resource_layout != expected.resource_layout,
            ActionCacheInvalidation::ResourceLayout,
        ),
        (
            found.standard_library != expected.standard_library,
            ActionCacheInvalidation::StandardLibrary,
        ),
        (
            found.build_protocol != expected.build_protocol,
            ActionCacheInvalidation::BuildProtocol,
        ),
    ] {
        if changed {
            reasons.push(reason);
        }
    }
    reasons
}

fn source_records(manifest: &SourceInputManifest) -> Option<Vec<SourceRecord>> {
    manifest
        .sources()
        .iter()
        .map(|source| match source.content {
            SourceInputContent::Missing => None,
            SourceInputContent::Present {
                fingerprint,
                byte_len,
            } => Some(SourceRecord {
                identity: source.path.identity().normalized_path().to_string(),
                fingerprint,
                byte_len,
            }),
        })
        .collect()
}

pub(super) fn source_records_fingerprint(sources: &[SourceRecord]) -> QueryFingerprint {
    let modules = sources
        .iter()
        .map(|source| {
            (
                StableModuleKey::from_source_identity(SourceIdentity::new(&source.identity)),
                source.fingerprint,
                source.byte_len,
            )
        })
        .collect::<Vec<_>>();
    QueryFingerprint::from_parts(
        frontend_program_source_fingerprint(
            modules
                .iter()
                .map(|(module, fingerprint, len)| (module, *fingerprint, *len)),
        )
        .parts(),
    )
}

fn action_identity_fingerprint(identity: &[u8]) -> QueryFingerprint {
    let mut cursor = Cursor::new(identity);
    cursor.set_position((nia_compat::identities::ACTION_IDENTITY.name.len() + 2) as u64);
    let prefix = [
        nia_compat::identities::ACTION_IDENTITY.name.as_bytes(),
        b"\0\x01",
    ]
    .concat();
    if identity.get(..prefix.len()) != Some(prefix.as_slice()) {
        let mut builder = QueryFingerprintBuilder::new(COMPILER_CHECK_KEY_DOMAIN);
        builder.write_bytes(identity);
        return builder.finish();
    }
    if let Some(key) = read_bytes(&mut cursor, identity.len()) {
        let mut builder = QueryFingerprintBuilder::new(COMPILER_CHECK_KEY_DOMAIN);
        builder.write_bytes(&key);
        return builder.finish();
    }
    let mut builder = QueryFingerprintBuilder::new(COMPILER_CHECK_KEY_DOMAIN);
    builder.write_bytes(identity);
    builder.finish()
}

pub(super) fn action_fingerprint(encoded: &[u8]) -> Option<QueryFingerprint> {
    Some(action_identity_fingerprint(encoded))
}

fn module_identity(module: &PlanModule) -> Vec<u8> {
    let mut encoded = Vec::new();
    write_text(&mut encoded, module.key.package().as_str());
    write_text(&mut encoded, module.key.name());
    write_bytes(&mut encoded, &logical_path_identity(&module.root_source));
    encoded.extend_from_slice(&(module.imports.len() as u64).to_le_bytes());
    for import in &module.imports {
        write_text(&mut encoded, &import.name);
        write_bytes(&mut encoded, &logical_path_identity(&import.path));
    }
    encoded
}

pub(super) fn target_identity(target: &TargetConfig, cpu: &str) -> Vec<u8> {
    // The canonical name determines every derived target fact. The CPU is the
    // model and features code generation uses, never a level name: an
    // unselected level follows the invocation, and `native` names whichever
    // machine runs the build.
    let mut encoded = Vec::new();
    write_text(&mut encoded, &target.name());
    write_text(&mut encoded, cpu);
    encoded
}

pub(super) fn profile_tag(profile: BuildProfile) -> u8 {
    match profile {
        BuildProfile::Debug => 0,
        BuildProfile::Release => 1,
    }
}

fn compilation_mode_tag(mode: CompilationMode) -> u8 {
    match mode {
        CompilationMode::Normal => 0,
        CompilationMode::Test => 1,
    }
}

pub(super) fn optimization_tag(optimization: OptimizationMode) -> u8 {
    match optimization {
        OptimizationMode::O0 => 0,
        OptimizationMode::O1 => 1,
        OptimizationMode::O2 => 2,
        OptimizationMode::O3 => 3,
        OptimizationMode::Os => 4,
        OptimizationMode::Oz => 5,
    }
}

fn runtime_tag(runtime: Runtime) -> u8 {
    match runtime {
        Runtime::Bare => 0,
        Runtime::Freestanding => 1,
    }
}

pub(super) fn read_tag(cursor: &mut Cursor<&[u8]>, exclusive_max: u8) -> Option<u8> {
    let position = usize::try_from(cursor.position()).ok()?;
    let value = *cursor.get_ref().get(position)?;
    cursor.set_position(cursor.position().checked_add(1)?);
    (value < exclusive_max).then_some(value)
}

fn combined_fingerprint(
    cache_key: QueryFingerprint,
    components: FingerprintComponents,
) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(COMPILER_CHECK_FINGERPRINT_DOMAIN);
    builder.write_fingerprint(cache_key);
    for component in [
        components.sources,
        components.module,
        components.package_roots,
        components.target,
        components.profile,
        components.compilation_mode,
        components.optimization,
        components.runtime,
        components.configuration,
        components.compiler,
        components.resource_layout,
        components.standard_library,
        components.build_protocol,
    ] {
        builder.write_fingerprint(component);
    }
    builder.finish()
}

fn artifact_configuration_identity(configuration: &ArtifactConfiguration) -> Vec<u8> {
    let mut encoded = vec![
        match configuration.linkage {
            ArtifactLinkage::Static => 0,
            ArtifactLinkage::StaticPie => 1,
            ArtifactLinkage::Dynamic => 2,
        },
        match configuration.debug_info {
            DebugInfo::None => 0,
            DebugInfo::LineTables => 1,
            DebugInfo::Full => 2,
        },
        match configuration.panic_strategy {
            PanicStrategy::Abort => 0,
            PanicStrategy::Unwind => 1,
        },
        match configuration.lto {
            None => 0,
            Some(ArtifactLto::Off) => 1,
            Some(ArtifactLto::Thin) => 2,
            Some(ArtifactLto::Full) => 3,
        },
    ];
    encoded.extend_from_slice(&(configuration.defines.len() as u64).to_le_bytes());
    for define in &configuration.defines {
        write_text(&mut encoded, &define.name);
        match &define.value {
            Some(value) => {
                encoded.push(1);
                write_text(&mut encoded, value);
            }
            None => encoded.push(0),
        }
    }
    encoded.extend_from_slice(&(configuration.system_libraries.len() as u64).to_le_bytes());
    for library in &configuration.system_libraries {
        write_text(&mut encoded, &library.name);
        encoded.push(match library.mode {
            SystemLibraryMode::Default => 0,
            SystemLibraryMode::Static => 1,
            SystemLibraryMode::Dynamic => 2,
        });
    }
    encoded
}

pub(super) fn bytes_fingerprint(domain: FingerprintDomain, bytes: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(domain);
    builder.write_bytes(bytes);
    builder.finish()
}

fn text_fingerprint(domain: FingerprintDomain, text: &str) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(domain);
    builder.write_str(text);
    builder.finish()
}

pub(super) fn integer_fingerprint(domain: FingerprintDomain, value: u64) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(domain);
    builder.write_u64(value);
    builder.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogicalPath, LogicalPathRoot, ModuleKey, PackageKey};

    fn fingerprint(value: u64) -> QueryFingerprint {
        QueryFingerprint::from_parts([value, value])
    }

    fn identity() -> CompilerCheckCacheIdentity {
        let action = ActionKey::new(PackageKey::root(), "check").unwrap();
        let module = PlanModule {
            key: ModuleKey::new(PackageKey::root(), "app").unwrap(),
            root_source: LogicalPath::new(
                LogicalPathRoot::Package(PackageKey::root()),
                "src/main.nia",
            )
            .unwrap(),
            optimization: OptimizationMode::O2,
            imports: Vec::new(),
        };
        let target = TargetConfig::parse("x86_64-unknown-linux").unwrap();
        let sources = vec![SourceRecord {
            identity: "build-package:root:/src/main.nia".to_string(),
            fingerprint: nia_compiler_query::source_content_fingerprint("fun main() i32 { 0 }"),
            byte_len: 19,
        }];
        let module_identity = module_identity(&module);
        let target_identity = target_identity(&target, "x86-64\0");
        let profile = profile_tag(BuildProfile::Debug);
        let compilation_mode = compilation_mode_tag(CompilationMode::Normal);
        let package_roots = vec![0, 0, 0, 0, 0, 0, 0, 0];
        let action_identity = typed_action_identity(
            &action,
            &ActionKind::CompilerCheck {
                module: module.key.clone(),
                target,
                runtime: Runtime::Bare,
                mode: CompilationMode::Normal,
                configuration: ArtifactConfiguration::default(),
            },
        );
        let fingerprints = FingerprintSet::new(FingerprintSetInput {
            action_identity: &action_identity,
            module: &module_identity,
            package_roots: &package_roots,
            target: &target_identity,
            profile,
            compilation_mode,
            optimization: optimization_tag(module.optimization),
            runtime: runtime_tag(Runtime::Bare),
            configuration: &[],
            sources: source_records_fingerprint(&sources),
            toolchain: ToolchainComponents {
                compiler: fingerprint(1),
                resource_layout: fingerprint(2),
                standard_library: fingerprint(3),
                build_protocol: fingerprint(4),
            },
        });
        CompilerCheckCacheIdentity {
            fingerprints,
            action: action_identity,
            module: module_identity,
            package_roots,
            target: target_identity,
            profile,
            compilation_mode,
            optimization: optimization_tag(module.optimization),
            runtime: runtime_tag(Runtime::Bare),
            configuration: Vec::new(),
            sources,
        }
    }

    #[test]
    fn compiler_check_entry_round_trips_and_rejects_noncanonical_bytes() {
        let identity = identity();
        let encoded = encode_entry(&identity);
        assert!(decode_entry(&encoded).is_some_and(|entry| entry_matches(&entry, &identity)));

        for end in 0..encoded.len() {
            assert!(
                decode_entry(&encoded[..end]).is_none(),
                "accepted {end}-byte prefix"
            );
        }

        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_entry(&trailing).is_none());

        let mut mismatched = identity.clone();
        mismatched.action[8] ^= 1;
        assert!(decode_entry(&encode_entry(&mismatched)).is_none());
    }

    #[test]
    fn compiler_check_invalidation_is_component_exact() {
        let baseline = identity().fingerprints.components;
        for (changed, expected) in [
            (
                FingerprintComponents {
                    sources: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Sources,
            ),
            (
                FingerprintComponents {
                    module: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Module,
            ),
            (
                FingerprintComponents {
                    package_roots: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::PackageRoots,
            ),
            (
                FingerprintComponents {
                    target: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Target,
            ),
            (
                FingerprintComponents {
                    profile: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Profile,
            ),
            (
                FingerprintComponents {
                    compilation_mode: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::CompilationMode,
            ),
            (
                FingerprintComponents {
                    optimization: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Optimization,
            ),
            (
                FingerprintComponents {
                    runtime: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Runtime,
            ),
            (
                FingerprintComponents {
                    configuration: fingerprint(10),
                    ..baseline
                },
                ActionCacheInvalidation::Artifact,
            ),
        ] {
            assert_eq!(invalidations(baseline, changed), [expected]);
        }
    }

    #[test]
    fn compiler_check_corruption_republishes_and_stale_retirement_preserves_it() {
        let root = std::env::temp_dir().join(format!(
            "nia-compiler-check-cache-replacement-{}-{}",
            std::process::id(),
            CACHE_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let cache = CompilerCheckCache::new(root.clone());
        let identity = identity();
        cache.publish(&identity).expect("publish check entry");
        assert_eq!(
            cache.lookup(&identity).expect("load check entry"),
            CompilerCheckCacheLookup::Hit
        );

        let path = cache.path(identity.fingerprints);
        let observed = b"corrupt check entry".to_vec();
        fs::write(&path, &observed).expect("install corrupt check entry");
        assert_eq!(
            cache.lookup(&identity).expect("load corrupt check entry"),
            CompilerCheckCacheLookup::Miss(ActionCacheMissReason::Corrupt)
        );
        assert!(!path.exists());

        cache.publish(&identity).expect("republish check entry");
        cache
            .retire_corrupt(&path, &observed)
            .expect("retire stale check observation");
        assert_eq!(
            cache
                .lookup(&identity)
                .expect("load replacement check entry"),
            CompilerCheckCacheLookup::Hit
        );

        fs::remove_dir_all(root).expect("remove compiler check cache fixture");
    }

    #[test]
    fn compiler_check_lookup_retires_oversized_entries_without_reading_them() {
        let identity = identity();
        let root = std::env::temp_dir().join(format!(
            "nia-compiler-check-cache-oversized-{}-{}",
            std::process::id(),
            CACHE_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let cache = CompilerCheckCache::new(root.clone());
        let path = cache.path(identity.fingerprints);
        fs::create_dir_all(path.parent().expect("cache parent")).expect("create cache parent");
        let file = fs::File::create(&path).expect("create oversized entry");
        file.set_len((MAX_COMPILER_CACHE_ENTRY_BYTES + 1) as u64)
            .expect("size oversized entry");

        assert_eq!(
            cache.lookup(&identity).expect("lookup oversized entry"),
            CompilerCheckCacheLookup::Miss(ActionCacheMissReason::Corrupt)
        );
        assert!(!path.exists(), "oversized entry must be retired");

        fs::remove_dir_all(root).expect("remove compiler check cache fixture");
    }
}
