// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn signature_product_directory(root: &Path, product: &str) -> PathBuf {
    root.join("artifacts")
        .join("frontend")
        .join(FRONTEND_CACHE.path_component)
        .join(product)
}

impl PersistentSignatureCache {
    fn function_facts_path(&self, key: QueryFingerprint) -> PathBuf {
        let [a, b] = key.parts();
        signature_product_directory(&self.root, "function-facts")
            .join(format!("{a:016x}{b:016x}.nff"))
    }

    pub(crate) fn load_function_facts(
        &self,
        key: QueryFingerprint,
        context: &function_facts::Context<'_>,
    ) -> Result<Option<nia_sema_ir::FunctionSemanticFacts>, SignatureCacheLoadError> {
        let path = self.function_facts_path(key);
        match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::NotFound => Ok(None),
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                Ok(None)
            }
            SignatureCacheEntryRead::Bytes(bytes) => {
                let facts = context.decode(key, &bytes)?;
                if facts.is_none() {
                    retire_corrupt(&path, &bytes);
                    nia_timing::emit_counter("frontend.function_facts_corrupt", 1);
                }
                Ok(facts)
            }
        }
    }

    pub(crate) fn publish_function_facts(
        &self,
        key: QueryFingerprint,
        bytes: Option<&[u8]>,
        replace: bool,
    ) -> io::Result<()> {
        let path = self.function_facts_path(key);
        let Some(bytes) = bytes else {
            if replace {
                remove_cache_entry(&path);
            }
            return Ok(());
        };
        ensure_cache_directory(&self.root, path.parent().expect("function facts directory"))?;
        atomic_publish(&path, bytes, replace)
    }

    pub(crate) fn new(root: PathBuf) -> Self {
        let type_resolution_directory_exists =
            signature_product_directory(&root, "signature-type-resolutions").is_dir();
        let type_lowering_directory_exists =
            signature_product_directory(&root, "signature-type-lowerings").is_dir();
        let item_signature_directory_exists =
            signature_product_directory(&root, "signature-item-signatures").is_dir();
        Self {
            root,
            type_resolution_directory_exists: AtomicBool::new(type_resolution_directory_exists),
            type_lowering_directory_exists: AtomicBool::new(type_lowering_directory_exists),
            item_signature_directory_exists: AtomicBool::new(item_signature_directory_exists),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn load_type_resolution(
        &self,
        identity: SignatureTypeResolutionIdentity<'_>,
        modules: &HashMap<String, ModuleId>,
        symbols: &SymbolTable,
        node_store: &nia_node_id::NodeStore,
    ) -> io::Result<SignatureTypeResolutionLookup> {
        if !self
            .type_resolution_directory_exists
            .load(Ordering::Acquire)
        {
            nia_timing::emit_counter(
                "frontend.signature_type_resolution_reuse_directory_skips",
                1,
            );
            return Ok(SignatureTypeResolutionLookup::NotFound);
        }
        let path = self.type_resolution_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureTypeResolutionLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureTypeResolutionLookup::NotFound);
            }
        };
        let Some(payload) = decode_entry(&encoded, identity) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeResolutionLookup::Corrupt);
        };
        let Some(resolution) = decode_type_resolution(
            payload,
            identity.source_version,
            identity.source_len,
            modules,
            symbols,
            node_store,
        ) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeResolutionLookup::Corrupt);
        };
        Ok(SignatureTypeResolutionLookup::Hit(Box::new(resolution)))
    }

    pub(crate) fn publish_type_resolution(
        &self,
        identity: SignatureTypeResolutionIdentity<'_>,
        resolution: &TypeResolution,
        module_paths: &HashMap<ModuleId, String>,
        symbols: &SymbolTable,
        replace: bool,
    ) -> io::Result<()> {
        if !resolution.diagnostics.is_empty() {
            return Ok(());
        }
        let path = self.type_resolution_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            self.type_resolution_directory_exists
                .store(true, Ordering::Release);
            return Ok(());
        }
        let payload =
            encode_type_resolution(resolution, identity.source_version, module_paths, symbols)?;
        let encoded = encode_entry(identity, &payload);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let publication = atomic_publish(&path, &encoded, replace);
        if publication.is_ok() {
            self.type_resolution_directory_exists
                .store(true, Ordering::Release);
        }
        publication
    }

    pub(crate) fn remove_type_resolution(&self, key: FrontendSignatureTypeResolutionCacheKey) {
        remove_cache_entry(&self.type_resolution_path(key));
    }

    pub(crate) fn load_type_lowering(
        &self,
        identity: SignatureTypeLoweringIdentity<'_>,
        modules: &HashMap<String, ModuleId>,
        symbols: &SymbolTable,
        type_store: &TypeStore,
    ) -> Result<SignatureTypeLoweringLookup, SignatureCacheLoadError> {
        if !self.type_lowering_directory_exists.load(Ordering::Acquire) {
            nia_timing::emit_counter("frontend.signature_type_lowering_reuse_directory_skips", 1);
            return Ok(SignatureTypeLoweringLookup::NotFound);
        }
        let path = self.type_lowering_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureTypeLoweringLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureTypeLoweringLookup::NotFound);
            }
        };
        let Some(payload) = decode_type_lowering_entry(&encoded, identity) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeLoweringLookup::Corrupt);
        };
        let Some(module_id) = modules
            .get(identity.module.source_identity().normalized_path())
            .copied()
        else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeLoweringLookup::Corrupt);
        };
        let Some(lowering) = decode_type_lowering(
            payload,
            identity.source_version,
            identity.source_len,
            modules,
            symbols,
            type_store,
            module_id,
        )?
        else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeLoweringLookup::Corrupt);
        };
        Ok(SignatureTypeLoweringLookup::Hit(Box::new(lowering)))
    }

    pub(crate) fn publish_type_lowering(
        &self,
        identity: SignatureTypeLoweringIdentity<'_>,
        lowering: &TypeLowering,
        module_paths: &HashMap<ModuleId, String>,
        symbols: &SymbolTable,
        type_store: &TypeStore,
        replace: bool,
    ) -> io::Result<()> {
        if !lowering.diagnostics.is_empty()
            || !lowering.const_exprs.is_empty()
            || !lowering.const_expr_summaries.is_empty()
        {
            return Ok(());
        }
        let path = self.type_lowering_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            self.type_lowering_directory_exists
                .store(true, Ordering::Release);
            return Ok(());
        }
        let payload = encode_type_lowering(
            lowering,
            identity.source_version,
            module_paths,
            symbols,
            type_store,
        )?;
        let encoded = encode_type_lowering_entry(identity, &payload);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let publication = atomic_publish(&path, &encoded, replace);
        if publication.is_ok() {
            self.type_lowering_directory_exists
                .store(true, Ordering::Release);
        }
        publication
    }

    pub(crate) fn remove_type_lowering(&self, key: FrontendSignatureTypeLoweringCacheKey) {
        remove_cache_entry(&self.type_lowering_path(key));
    }

    pub(crate) fn load_item_signatures(
        &self,
        identity: SignatureItemSignaturesIdentity<'_>,
        modules: &HashMap<String, ModuleId>,
        symbols: &SymbolTable,
        type_store: &TypeStore,
    ) -> Result<SignatureItemSignaturesLookup, SignatureCacheLoadError> {
        if !self.item_signature_directory_exists.load(Ordering::Acquire) {
            nia_timing::emit_counter(
                "frontend.signature_item_signatures_reuse_directory_skips",
                1,
            );
            return Ok(SignatureItemSignaturesLookup::NotFound);
        }
        let path = self.item_signatures_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureItemSignaturesLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureItemSignaturesLookup::NotFound);
            }
        };
        let Some(payload) = decode_item_signatures_entry(&encoded, identity) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureItemSignaturesLookup::Corrupt);
        };
        let Some(module_id) = modules
            .get(identity.module.source_identity().normalized_path())
            .copied()
        else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureItemSignaturesLookup::Corrupt);
        };
        let Some(signatures) = decode_item_signatures(
            payload,
            identity.source_len,
            modules,
            symbols,
            type_store,
            module_id,
        )?
        else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureItemSignaturesLookup::Corrupt);
        };
        Ok(SignatureItemSignaturesLookup::Hit(Box::new(signatures)))
    }

    pub(crate) fn publish_item_signatures(
        &self,
        identity: SignatureItemSignaturesIdentity<'_>,
        signatures: &ItemSignatures,
        module_paths: &HashMap<ModuleId, String>,
        symbols: &SymbolTable,
        type_store: &TypeStore,
        replace: bool,
    ) -> io::Result<()> {
        if !signatures.diagnostics.is_empty() {
            return Ok(());
        }
        let path = self.item_signatures_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            self.item_signature_directory_exists
                .store(true, Ordering::Release);
            return Ok(());
        }
        let payload = encode_item_signatures(signatures, module_paths, symbols, type_store)?;
        let encoded = encode_item_signatures_entry(identity, &payload);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        let publication = atomic_publish(&path, &encoded, replace);
        if publication.is_ok() {
            self.item_signature_directory_exists
                .store(true, Ordering::Release);
        }
        publication
    }

    pub(crate) fn remove_item_signatures(&self, key: FrontendSignatureItemSignaturesCacheKey) {
        remove_cache_entry(&self.item_signatures_path(key));
    }

    pub(crate) fn load_extension_validation_diagnostics(
        &self,
        identity: ExtensionValidationDiagnosticsIdentity<'_>,
    ) -> io::Result<ExtensionValidationDiagnosticsLookup> {
        let path = self.extension_validation_diagnostics_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(ExtensionValidationDiagnosticsLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(ExtensionValidationDiagnosticsLookup::NotFound);
            }
        };
        let Some(payload) = decode_extension_validation_diagnostics_entry(&encoded, identity)
        else {
            retire_corrupt(&path, &encoded);
            return Ok(ExtensionValidationDiagnosticsLookup::Corrupt);
        };
        let Some(diagnostics) = decode_stable_diagnostic_bundle(payload, identity.source_len)
        else {
            retire_corrupt(&path, &encoded);
            return Ok(ExtensionValidationDiagnosticsLookup::Corrupt);
        };
        Ok(ExtensionValidationDiagnosticsLookup::Hit(diagnostics))
    }

    pub(crate) fn publish_extension_validation_diagnostics(
        &self,
        identity: ExtensionValidationDiagnosticsIdentity<'_>,
        diagnostics: &[Diagnostic],
        replace: bool,
    ) -> io::Result<()> {
        let path = self.extension_validation_diagnostics_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            return Ok(());
        }
        let payload = encode_stable_diagnostic_bundle(diagnostics, identity.source_len)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let encoded = encode_extension_validation_diagnostics_entry(identity, &payload);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        atomic_publish(&path, &encoded, replace)
    }

    pub(crate) fn remove_extension_validation_diagnostics(
        &self,
        key: FrontendExtensionValidationDiagnosticsCacheKey,
    ) {
        remove_cache_entry(&self.extension_validation_diagnostics_path(key));
    }

    pub(crate) fn load_executable_value_ref_edges(
        &self,
        identity: ExecutableValueRefEdgesIdentity<'_>,
        modules: &HashMap<String, ModuleId>,
    ) -> io::Result<ExecutableValueRefEdgesLookup> {
        let path = self.executable_value_ref_edges_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(ExecutableValueRefEdgesLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(ExecutableValueRefEdgesLookup::NotFound);
            }
        };
        let Some(payload) = decode_executable_value_ref_edges_entry(&encoded, identity) else {
            retire_corrupt(&path, &encoded);
            return Ok(ExecutableValueRefEdgesLookup::Corrupt);
        };
        let Some(edges) = decode_executable_value_ref_edges(payload, modules) else {
            retire_corrupt(&path, &encoded);
            return Ok(ExecutableValueRefEdgesLookup::Corrupt);
        };
        Ok(ExecutableValueRefEdgesLookup::Hit(edges))
    }

    pub(crate) fn publish_executable_value_ref_edges(
        &self,
        identity: ExecutableValueRefEdgesIdentity<'_>,
        edges: &CachedExecutableValueRefEdges,
        module_paths: &HashMap<ModuleId, String>,
        replace: bool,
    ) -> io::Result<()> {
        let path = self.executable_value_ref_edges_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            return Ok(());
        }
        let payload = encode_executable_value_ref_edges(edges, module_paths)?;
        let encoded = encode_executable_value_ref_edges_entry(identity, &payload);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        atomic_publish(&path, &encoded, replace)
    }

    pub(crate) fn remove_executable_value_ref_edges(
        &self,
        key: FrontendExecutableValueRefEdgesCacheKey,
    ) {
        remove_cache_entry(&self.executable_value_ref_edges_path(key));
    }

    pub(crate) fn load_check_certificate(
        &self,
        identity: CheckCertificateIdentity<'_>,
    ) -> io::Result<CheckCertificateLookup> {
        let path = self.check_certificate_path(identity.key);
        let encoded = match read_signature_cache_entry(&path)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(CheckCertificateLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(CheckCertificateLookup::NotFound);
            }
        };
        let Some(certificate) = decode_check_certificate(&encoded, identity) else {
            retire_corrupt(&path, &encoded);
            return Ok(CheckCertificateLookup::Corrupt);
        };
        Ok(CheckCertificateLookup::Hit(certificate))
    }

    pub(crate) fn publish_check_certificate(
        &self,
        identity: CheckCertificateIdentity<'_>,
        certificate: CachedCheckCertificate,
        replace: bool,
    ) -> io::Result<()> {
        let path = self.check_certificate_path(identity.key);
        if !replace && open_signature_cache_file(&path).is_ok() {
            return Ok(());
        }
        let encoded = match encode_check_certificate(identity, &certificate) {
            Ok(encoded) => encoded,
            Err(error) => {
                if replace {
                    remove_cache_entry(&path);
                }
                return Err(error);
            }
        };
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
        ensure_cache_directory(&self.root, parent)?;
        atomic_publish(&path, &encoded, replace)
    }

    pub(crate) fn remove_check_certificate(&self, key: FrontendCheckCertificateCacheKey) {
        remove_cache_entry(&self.check_certificate_path(key));
    }

    pub(crate) fn type_resolution_path(
        &self,
        key: FrontendSignatureTypeResolutionCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        signature_product_directory(&self.root, "signature-type-resolutions")
            .join(format!("{first:016x}{second:016x}.str"))
    }

    pub(crate) fn type_lowering_path(&self, key: FrontendSignatureTypeLoweringCacheKey) -> PathBuf {
        let [first, second] = key.parts();
        signature_product_directory(&self.root, "signature-type-lowerings")
            .join(format!("{first:016x}{second:016x}.stl"))
    }

    pub(crate) fn item_signatures_path(
        &self,
        key: FrontendSignatureItemSignaturesCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        signature_product_directory(&self.root, "signature-item-signatures")
            .join(format!("{first:016x}{second:016x}.sis"))
    }

    pub(crate) fn extension_validation_diagnostics_path(
        &self,
        key: FrontendExtensionValidationDiagnosticsCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("extension-validation-diagnostics")
            .join(format!("{first:016x}{second:016x}.evd"))
    }

    pub(crate) fn executable_value_ref_edges_path(
        &self,
        key: FrontendExecutableValueRefEdgesCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("executable-value-ref-edges")
            .join(format!("{first:016x}{second:016x}.erv"))
    }

    pub(crate) fn check_certificate_path(&self, key: FrontendCheckCertificateCacheKey) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("check-certificates")
            .join(format!("{first:016x}{second:016x}.ccc"))
    }
}

fn atomic_publish(path: &Path, encoded: &[u8], replace: bool) -> io::Result<()> {
    validate_entry_size(encoded.len())?;
    let stage_id = STAGE_ID.fetch_add(1, Ordering::Relaxed);
    let staged = path.with_extension(format!("tmp-{}-{stage_id}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staged)?;
    // Signature products are validated, disposable cache entries. Closing the
    // staged file before installation keeps partial writes out of readers'
    // view. A crash can leave a cache miss or a record the decoder rejects.
    let written = file.write_all(encoded);
    drop(file);
    let installed = written.and_then(|()| install_staged_entry(path, &staged, replace));
    if !matches!(installed, Ok(StageInstallation::Renamed)) {
        let _ = fs::remove_file(&staged);
    }
    installed.map(|_| ())
}

enum StageInstallation {
    Renamed,
    StageRetained,
}

fn install_staged_entry(
    path: &Path,
    staged: &Path,
    replace: bool,
) -> io::Result<StageInstallation> {
    if !replace {
        match fs::hard_link(staged, path) {
            Ok(()) => return Ok(StageInstallation::StageRetained),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if open_signature_cache_file(path).is_ok() {
                    return Ok(StageInstallation::StageRetained);
                }
            }
            Err(error) if hard_links_unsupported(&error) => {}
            Err(error) => return Err(error),
        }
    }

    let _lock = SignatureCacheMutationLock::acquire(path)?;
    if !replace {
        // A file may have been retired before we acquired the lock. Retry
        // atomic insertion before using rename on a filesystem without links.
        match fs::hard_link(staged, path) {
            Ok(()) => return Ok(StageInstallation::StageRetained),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if open_signature_cache_file(path).is_ok() {
                    return Ok(StageInstallation::StageRetained);
                }
                // A vacant destination can receive a concurrent hard link
                // without the lock. Rename only over a still-occupied path.
                fs::symlink_metadata(path)?;
            }
            Err(error) if hard_links_unsupported(&error) => {
                if open_signature_cache_file(path).is_ok() {
                    return Ok(StageInstallation::StageRetained);
                }
            }
            Err(error) => return Err(error),
        }
    }
    fs::rename(staged, path)?;
    Ok(StageInstallation::Renamed)
}

fn hard_links_unsupported(error: &io::Error) -> bool {
    // Some Unix filesystems report EPERM for unsupported hard links.
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EPERM) {
        return true;
    }
    #[cfg(windows)]
    if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION as i32) {
        return true;
    }
    error.kind() == io::ErrorKind::Unsupported
}

struct SignatureCacheMutationLock {
    _file: File,
}

impl SignatureCacheMutationLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        validate_signature_cache_parent(path)?;
        let lock_path = path.with_extension("lock");
        let file = open_signature_cache_lock(&lock_path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

enum SignatureCacheEntryRead {
    NotFound,
    Oversized,
    Bytes(Vec<u8>),
}

/// Enforces the decoder's entry budget on the opened stream. The metadata
/// check avoids reading known oversized files, while `max + 1` also catches a
/// file that grows after metadata was observed without an unbounded allocation.
fn read_signature_cache_entry(path: &Path) -> io::Result<SignatureCacheEntryRead> {
    validate_signature_cache_parent(path)?;
    let file = match open_signature_cache_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(SignatureCacheEntryRead::NotFound);
        }
        Err(error) => return Err(error),
    };
    let metadata_len = file.metadata()?.len();
    let max_bytes = u64::try_from(MAX_ENTRY_BYTES).unwrap_or(u64::MAX);
    if metadata_len > max_bytes {
        return Ok(SignatureCacheEntryRead::Oversized);
    }
    let mut encoded = Vec::with_capacity(usize::try_from(metadata_len).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut encoded)?;
    if encoded.len() > MAX_ENTRY_BYTES {
        Ok(SignatureCacheEntryRead::Oversized)
    } else {
        Ok(SignatureCacheEntryRead::Bytes(encoded))
    }
}

fn validate_signature_cache_parent(path: &Path) -> io::Result<()> {
    let Some(root) = path.ancestors().nth(5) else {
        return Ok(());
    };
    match validate_cache_namespace(root, path.parent().unwrap_or(root)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn validate_entry_size(len: usize) -> io::Result<()> {
    if len > MAX_ENTRY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "signature cache entry exceeds its size limit",
        ));
    }
    Ok(())
}

/// Deletes a corrupt observation only if the same bytes are still installed
/// after waiting for the per-key mutation lock. Replacement takes the same
/// lock. Atomic insertion can only fill a vacant key, which protects a newly
/// installed entry from retirement based on a stale read of corrupt bytes.
fn retire_corrupt(path: &Path, observed: &[u8]) {
    let Ok(_lock) = SignatureCacheMutationLock::acquire(path) else {
        return;
    };
    if matches!(
        read_signature_cache_entry(path),
        Ok(SignatureCacheEntryRead::Bytes(current)) if current == observed
    ) {
        let _ = fs::remove_file(path);
    }
}

fn retire_oversized(path: &Path) {
    let Ok(_lock) = SignatureCacheMutationLock::acquire(path) else {
        return;
    };
    if matches!(
        read_signature_cache_entry(path),
        Ok(SignatureCacheEntryRead::Oversized)
    ) {
        let _ = fs::remove_file(path);
    }
}

fn remove_cache_entry(path: &Path) {
    let Ok(_lock) = SignatureCacheMutationLock::acquire(path) else {
        return;
    };
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "nia-signature-cache-{name}-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn entry_size_limit_is_shared_by_all_publishers() {
        validate_entry_size(MAX_ENTRY_BYTES).expect("limit itself is valid");
        let error = validate_entry_size(MAX_ENTRY_BYTES + 1).expect_err("oversized entry");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn signature_cache_namespace_rejects_intermediate_symlink() {
        let root = test_root("symlink-namespace");
        let outside = test_root("symlink-namespace-outside");
        fs::create_dir_all(&root).expect("create cache root");
        fs::create_dir_all(&outside).expect("create outside root");
        symlink(&outside, root.join("artifacts")).expect("create namespace symlink");

        let error = ensure_cache_directory(&root, &root.join("artifacts/frontend"))
            .expect_err("namespace symlink must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!outside.join("frontend").exists());

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }

    #[cfg(unix)]
    #[test]
    fn signature_cache_entry_open_rejects_symlink() {
        let root = test_root("symlink-entry");
        fs::create_dir_all(&root).expect("create cache root");
        let target = root.join("target");
        let link = root.join("link");
        fs::write(&target, b"cache record").expect("write cache record");
        symlink(&target, &link).expect("create cache symlink");

        assert!(open_signature_cache_file(&link).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_entry_is_rejected_from_metadata_without_full_read() {
        let path = test_root("oversized");
        {
            let file = File::create(&path).expect("create sparse cache entry");
            file.set_len((MAX_ENTRY_BYTES + 1) as u64)
                .expect("extend sparse cache entry");
        }

        assert!(matches!(
            read_signature_cache_entry(&path).expect("read bounded cache entry"),
            SignatureCacheEntryRead::Oversized
        ));

        fs::remove_file(path).expect("remove sparse cache entry");
    }

    #[test]
    fn stale_corruption_retirement_preserves_replacement() {
        let root = test_root("stale-retirement");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::write(&path, b"corrupt").expect("write corrupt entry");
        let SignatureCacheEntryRead::Bytes(observed) =
            read_signature_cache_entry(&path).expect("observe corrupt entry")
        else {
            panic!("expected observed cache bytes");
        };
        atomic_publish(&path, b"replacement", true).expect("publish replacement");

        retire_corrupt(&path, &observed);

        assert_eq!(fs::read(&path).expect("read replacement"), b"replacement");
        fs::remove_dir_all(root).expect("remove cache root");
    }

    #[test]
    fn oversized_retirement_preserves_bounded_replacement() {
        let root = test_root("oversized-retirement");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        {
            let file = File::create(&path).expect("create oversized entry");
            file.set_len((MAX_ENTRY_BYTES + 1) as u64)
                .expect("extend oversized entry");
        }
        assert!(matches!(
            read_signature_cache_entry(&path).expect("observe oversized entry"),
            SignatureCacheEntryRead::Oversized
        ));
        atomic_publish(&path, b"replacement", true).expect("publish replacement");

        retire_oversized(&path);

        assert_eq!(fs::read(&path).expect("read replacement"), b"replacement");
        fs::remove_dir_all(root).expect("remove cache root");
    }

    #[test]
    fn nonreplacing_publication_preserves_the_installed_entry() {
        let root = test_root("nonreplacing-publication");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::write(&path, b"winner").expect("write winning entry");

        atomic_publish(&path, b"loser", false).expect("publish without replacement");

        assert_eq!(fs::read(&path).expect("read winning entry"), b"winner");
        fs::remove_dir_all(root).expect("remove cache root");
    }

    #[test]
    fn concurrent_first_publications_install_one_complete_entry() {
        let root = test_root("concurrent-publication");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for encoded in [b"first".as_slice(), b"second".as_slice()] {
                let path = &path;
                let ready = &ready;
                scope.spawn(move || {
                    ready.wait();
                    atomic_publish(path, encoded, false).expect("publish without replacement");
                });
            }
        });

        assert!(matches!(
            fs::read(&path).expect("read winning entry").as_slice(),
            b"first" | b"second"
        ));
        assert!(
            fs::read_dir(&root)
                .expect("list cache directory")
                .all(|entry| !entry
                    .expect("list cache entry")
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-"))
        );
        fs::remove_dir_all(root).expect("remove cache root");
    }
}
