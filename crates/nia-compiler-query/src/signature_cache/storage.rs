// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub(super) fn signature_product_directory(root: &Path, product: &str) -> PathBuf {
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
    ) -> Result<Option<function_facts::Record>, SignatureCacheLoadError> {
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

    fn publish_history(
        &self,
        id: HistoryKey<'_>,
        payload: &[u8],
        replace: bool,
        exists: &AtomicBool,
    ) -> io::Result<()> {
        let path = id.path(&self.root);
        ensure_cache_directory(&self.root, path.parent().expect("signature directory"))?;
        let _lock = lock_signature_entry(&path)?;
        let previous = read_history(&path, HistoryRead::Merge)?;
        let previous = match &previous {
            SignatureCacheEntryRead::Bytes(bytes) => history_storage::unpack(bytes),
            _ => None,
        };
        let mut history = previous
            .as_deref()
            .and_then(|bytes| id.decode(bytes))
            .unwrap_or_default();
        if replace || history.get(id).is_none() {
            history.insert(id, payload);
            write_history(&path, &history.encode(id)?)?;
        }
        exists.store(true, Ordering::Release);
        Ok(())
    }

    fn remove_history_version(
        &self,
        id: HistoryKey<'_>,
        observed: Option<&[u8]>,
    ) -> io::Result<()> {
        let path = id.path(&self.root);
        let _lock = lock_signature_entry(&path)?;
        let SignatureCacheEntryRead::Bytes(current) = read_history(&path, HistoryRead::Merge)?
        else {
            return Ok(());
        };
        let current = history_storage::unpack(&current);
        let Some(mut history) = current.as_deref().and_then(|bytes| id.decode(bytes)) else {
            return Ok(());
        };
        let Some(payload) = history.get(id) else {
            return Ok(());
        };
        if observed.is_some_and(|bytes| bytes != payload) {
            return Ok(());
        }
        history.remove(id);
        if history.is_empty() {
            fs::remove_file(path)
        } else {
            write_history(&path, &history.encode(id)?)
        }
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
        let id = HistoryKey::from(identity);
        let path = id.path(&self.root);
        let encoded = match read_history(&path, HistoryRead::Lookup)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureTypeResolutionLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureTypeResolutionLookup::NotFound);
            }
        };
        let unpacked = history_storage::unpack(&encoded);
        let Some(history) = unpacked.as_deref().and_then(|bytes| id.decode(bytes)) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeResolutionLookup::Corrupt);
        };
        let Some(payload) = history.get(id) else {
            return Ok(SignatureTypeResolutionLookup::NotFound);
        };
        let Some(resolution) = decode_type_resolution(
            payload,
            identity.source_version,
            identity.source_len,
            modules,
            symbols,
            node_store,
        ) else {
            let _ = self.remove_history_version(id, Some(payload));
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
        let payload =
            encode_type_resolution(resolution, identity.source_version, module_paths, symbols)?;
        self.publish_history(
            identity.into(),
            &payload,
            replace,
            &self.type_resolution_directory_exists,
        )
    }

    pub(crate) fn remove_type_resolution(&self, identity: SignatureTypeResolutionIdentity<'_>) {
        let _ = self.remove_history_version(identity.into(), None);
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
        let id = HistoryKey::from(identity);
        let path = id.path(&self.root);
        let encoded = match read_history(&path, HistoryRead::Lookup)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureTypeLoweringLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureTypeLoweringLookup::NotFound);
            }
        };
        let unpacked = history_storage::unpack(&encoded);
        let Some(history) = unpacked.as_deref().and_then(|bytes| id.decode(bytes)) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureTypeLoweringLookup::Corrupt);
        };
        let Some(payload) = history.get(id) else {
            return Ok(SignatureTypeLoweringLookup::NotFound);
        };
        let Some(module_id) = modules
            .get(identity.module.source_identity().normalized_path())
            .copied()
        else {
            let _ = self.remove_history_version(id, Some(payload));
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
            let _ = self.remove_history_version(id, Some(payload));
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
        let payload = encode_type_lowering(
            lowering,
            identity.source_version,
            module_paths,
            symbols,
            type_store,
        )?;
        self.publish_history(
            identity.into(),
            &payload,
            replace,
            &self.type_lowering_directory_exists,
        )
    }

    pub(crate) fn remove_type_lowering(&self, identity: SignatureTypeLoweringIdentity<'_>) {
        let _ = self.remove_history_version(identity.into(), None);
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
        let id = HistoryKey::from(identity);
        let path = id.path(&self.root);
        let encoded = match read_history(&path, HistoryRead::Lookup)? {
            SignatureCacheEntryRead::Bytes(encoded) => encoded,
            SignatureCacheEntryRead::Oversized => {
                retire_oversized(&path);
                return Ok(SignatureItemSignaturesLookup::Corrupt);
            }
            SignatureCacheEntryRead::NotFound => {
                return Ok(SignatureItemSignaturesLookup::NotFound);
            }
        };
        let unpacked = history_storage::unpack(&encoded);
        let Some(history) = unpacked.as_deref().and_then(|bytes| id.decode(bytes)) else {
            retire_corrupt(&path, &encoded);
            return Ok(SignatureItemSignaturesLookup::Corrupt);
        };
        let Some(payload) = history.get(id) else {
            return Ok(SignatureItemSignaturesLookup::NotFound);
        };
        let Some(module_id) = modules
            .get(identity.module.source_identity().normalized_path())
            .copied()
        else {
            let _ = self.remove_history_version(id, Some(payload));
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
            let _ = self.remove_history_version(id, Some(payload));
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
        let payload = encode_item_signatures(signatures, module_paths, symbols, type_store)?;
        self.publish_history(
            identity.into(),
            &payload,
            replace,
            &self.item_signature_directory_exists,
        )
    }

    pub(crate) fn remove_item_signatures(&self, identity: SignatureItemSignaturesIdentity<'_>) {
        let _ = self.remove_history_version(identity.into(), None);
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
        if !replace && open_cache_file(&path).is_ok() {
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
        if !replace && open_cache_file(&path).is_ok() {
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
        if !replace && open_cache_file(&path).is_ok() {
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

enum HistoryRead {
    Lookup,
    Merge,
}

fn read_history(path: &Path, reason: HistoryRead) -> io::Result<SignatureCacheEntryRead> {
    let result = read_signature_cache_entry(path)?;
    if let SignatureCacheEntryRead::Bytes(bytes) = &result {
        let name = match reason {
            HistoryRead::Lookup => "frontend.signature_history_lookup_bytes",
            HistoryRead::Merge => "frontend.signature_history_merge_bytes",
        };
        nia_timing::emit_counter(name, bytes.len() as u64);
    }
    Ok(result)
}

// Caller holds the mutation stripe across read, merge and replacement.
fn write_history(path: &Path, encoded: &[u8]) -> io::Result<()> {
    let encoded = history_storage::pack(encoded)?;
    let staged = stage_entry(path, &encoded)?;
    fs::rename(staged.path(), path)?;
    nia_timing::emit_counter(
        "frontend.signature_history_written_bytes",
        encoded.len() as u64,
    );
    Ok(())
}

fn atomic_publish(path: &Path, encoded: &[u8], replace: bool) -> io::Result<()> {
    let staged = stage_entry(path, encoded)?;
    install_staged_entry(path, staged.path(), replace)
}

fn stage_entry(path: &Path, encoded: &[u8]) -> io::Result<nia_compat::TemporaryFile> {
    validate_entry_size(encoded.len())?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid signature cache path"))?;
    let mut staged = nia_compat::TemporaryFile::create_in(parent, "nia-signature-cache", "tmp")?;
    // Signature products are validated, disposable cache entries. Closing the
    // staged file before installation keeps partial writes out of readers'
    // view. A crash can leave a cache miss or a record the decoder rejects.
    staged.write_all(encoded)?;
    staged.close()?;
    Ok(staged)
}

fn install_staged_entry(path: &Path, staged: &Path, replace: bool) -> io::Result<()> {
    if !replace {
        match fs::hard_link(staged, path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if open_cache_file(path).is_ok() {
                    return Ok(());
                }
            }
            Err(error) if hard_links_unsupported(&error) => {}
            Err(error) => return Err(error),
        }
    }

    let _lock = lock_signature_entry(path)?;
    if !replace {
        // A file may have been retired before we acquired the lock. Retry
        // atomic insertion before using rename on a filesystem without links.
        match fs::hard_link(staged, path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if open_cache_file(path).is_ok() {
                    return Ok(());
                }
                // A vacant destination can receive a concurrent hard link
                // without the lock. Rename only over a still-occupied path.
                fs::symlink_metadata(path)?;
            }
            Err(error) if hard_links_unsupported(&error) => {
                if open_cache_file(path).is_ok() {
                    return Ok(());
                }
            }
            Err(error) => return Err(error),
        }
    }
    fs::rename(staged, path)?;
    Ok(())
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

fn lock_signature_entry(path: &Path) -> io::Result<fs::File> {
    validate_signature_cache_parent(path)?;
    lock_frontend_entry(path)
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
    let file = match open_cache_file(path) {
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
/// after waiting for the mutation stripe lock. Replacement takes the same
/// lock. Atomic insertion can only fill a vacant key, which protects a newly
/// installed entry from retirement based on a stale read of corrupt bytes.
fn retire_corrupt(path: &Path, observed: &[u8]) {
    let Ok(_lock) = lock_signature_entry(path) else {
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
    let Ok(_lock) = lock_signature_entry(path) else {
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
    let Ok(_lock) = lock_signature_entry(path) else {
        return;
    };
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    fn test_root(name: &str) -> nia_test_support::TestDir {
        nia_test_support::test_dir(&format!("signature-cache-storage-{name}"))
    }

    #[test]
    fn large_repetitive_histories_use_less_storage_and_preserve_exact_bytes() {
        let root = test_root("compact-history");
        let path = root.join("history.sis");
        let bytes = vec![42; 32 * 1024];
        write_history(&path, &bytes).unwrap();
        assert!(path.metadata().unwrap().len() < 4096);
        let SignatureCacheEntryRead::Bytes(decoded) =
            read_history(&path, HistoryRead::Lookup).unwrap()
        else {
            panic!("expected history");
        };
        assert_eq!(history_storage::unpack(&decoded).unwrap().as_ref(), bytes);
        retire_corrupt(&path, &decoded);
        assert!(!path.exists());
    }

    #[test]
    fn racing_history_updates_keep_distinct_versions_and_ignore_stale_retirement() {
        let root = test_root("concurrent-history");
        let cache = PersistentSignatureCache::new(root.to_path_buf());
        let module =
            StableModuleKey::from_source_identity(nia_source::SourceIdentity::new("main.nia"));
        let id = |n| {
            HistoryKey::from(SignatureItemSignaturesIdentity {
                key: FrontendSignatureItemSignaturesCacheKey::from_parts([n, 0]),
                namespace: FrontendCacheNamespace::from_parts([1, 2]),
                module: &module,
                set: SignatureItemSet::Types,
                program_sources: FrontendProgramSourceFingerprint::from_parts([n, 1]),
                source_len: 12,
            })
        };
        let exists = &cache.item_signature_directory_exists;
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for n in 0..4 {
                let (cache, barrier) = (&cache, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    cache
                        .publish_history(id(n), &[n as u8], false, exists)
                        .unwrap();
                });
            }
        });
        cache.publish_history(id(1), b"new", true, exists).unwrap();
        cache.remove_history_version(id(1), Some(&[1])).unwrap();
        let bytes = fs::read(id(0).path(&root)).unwrap();
        let history = id(0).decode(&bytes).unwrap();
        assert_eq!(history.get(id(1)), Some(b"new".as_slice()));
        for n in [0, 2, 3] {
            assert_eq!(history.get(id(n)), Some([n as u8].as_slice()));
        }
    }

    fn assert_no_staging_files(root: &Path) {
        assert!(
            fs::read_dir(root)
                .expect("list cache directory")
                .all(|entry| {
                    let name = entry
                        .expect("list cache entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned();
                    !name.starts_with("nia-signature-cache-") && !name.contains(".tmp-")
                })
        );
    }

    #[test]
    fn mutation_locks_are_bounded_per_product_directory() {
        let root = test_root("bounded-locks");
        for index in 0..64 {
            let path = root.join(format!("{index:02x}000000000000000000000000000000.bin"));
            atomic_publish(&path, b"record", true).unwrap();
            retire_corrupt(&path, b"record");
            assert!(!path.exists());
        }
        let count = fs::read_dir(&root).unwrap().count();
        assert!((1..=16).contains(&count), "left {count} coordination files");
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

        assert!(open_cache_file(&link).is_err());
    }

    #[test]
    fn oversized_entry_is_rejected_from_metadata_without_full_read() {
        let root = test_root("oversized");
        let path = root.join("entry.bin");
        {
            let file = fs::File::create(&path).expect("create sparse cache entry");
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
    }

    #[test]
    fn oversized_retirement_preserves_bounded_replacement() {
        let root = test_root("oversized-retirement");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        {
            let file = fs::File::create(&path).expect("create oversized entry");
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
    }

    #[test]
    fn nonreplacing_publication_preserves_the_installed_entry() {
        let root = test_root("nonreplacing-publication");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::write(&path, b"winner").expect("write winning entry");

        atomic_publish(&path, b"loser", false).expect("publish without replacement");

        assert_eq!(fs::read(&path).expect("read winning entry"), b"winner");
        assert_no_staging_files(&root);
    }

    #[test]
    fn failed_publication_reclaims_its_staging_file() {
        let root = test_root("failed-publication");
        fs::create_dir_all(&root).expect("create cache root");
        let path = root.join("entry.bin");
        fs::create_dir(&path).expect("block file publication with a directory");

        assert!(atomic_publish(&path, b"cache record", true).is_err());

        assert!(path.is_dir(), "the existing destination directory survives");
        assert_no_staging_files(&root);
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
        assert_no_staging_files(&root);
    }
}
