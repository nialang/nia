// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_loader_contract::FrontendModuleMapFingerprint;

const PLAN_RECORD_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.frontend.provider-demand-plan-record");
const PLAN_SLOTS: usize = 8;

// All slots share the same mutation stripe. Selection, replacement and
// conditional retirement must use that same lock, including corrupt reads.
fn slot_path(directory: &Path, slot: usize) -> PathBuf {
    directory.join(format!("0-plan-{slot}.fpd"))
}

fn plan_record_fingerprint(encoded: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(PLAN_RECORD_DOMAIN);
    builder.write_bytes(encoded);
    builder.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlanRecord {
    slot: usize,
    fingerprint: QueryFingerprint,
}

/// A verified snapshot. Its slot may have been reused by the time
/// semantic verification finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedProviderDemandPlan {
    pub(crate) demands: HashSet<ProviderDemand>,
    pub(crate) record: PlanRecord,
}

impl PersistentFrontendCache {
    pub(crate) fn load_provider_demand_plan(
        &self,
        identity: ProviderDemandPlanIdentity<'_>,
        source_roots: &[SourcePath],
        sources: &SourceDatabase,
        symbols: &SymbolTable,
    ) -> io::Result<ProviderDemandPlanCacheLookup> {
        let directory = self.provider_demand_plan_directory(identity.key);
        match validate_cache_namespace(&self.root, &directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ProviderDemandPlanCacheLookup::NotFound);
            }
            Err(error) => return Err(error),
        }
        let mut miss = ProviderDemandPlanCacheLookup::NotFound;
        for slot in 0..PLAN_SLOTS {
            match self.load_provider_demand_plan_record(
                slot,
                identity,
                source_roots,
                sources,
                symbols,
            ) {
                Ok(hit @ ProviderDemandPlanCacheLookup::Hit(_)) => return Ok(hit),
                Ok(ProviderDemandPlanCacheLookup::NotFound) | Err(_) => {}
                Ok(other) => miss = other,
            }
        }
        Ok(miss)
    }

    fn load_provider_demand_plan_record(
        &self,
        slot: usize,
        identity: ProviderDemandPlanIdentity<'_>,
        source_roots: &[SourcePath],
        sources: &SourceDatabase,
        symbols: &SymbolTable,
    ) -> io::Result<ProviderDemandPlanCacheLookup> {
        let path = &slot_path(&self.provider_demand_plan_directory(identity.key), slot);
        let encoded = match read_cache_entry(path)? {
            Some(encoded) if encoded.len() <= MAX_CACHE_ENTRY_BYTES => encoded,
            Some(_) => {
                retire_oversized(path);
                return Ok(ProviderDemandPlanCacheLookup::Corrupt);
            }
            None => return Ok(ProviderDemandPlanCacheLookup::NotFound),
        };
        let Some(decoded) = decode_provider_demand_plan(&encoded) else {
            retire_corrupt(path, &encoded);
            return Ok(ProviderDemandPlanCacheLookup::Corrupt);
        };
        if !identity.matches(&decoded) || !provider_demand_plan_paths_are_closed(&decoded) {
            retire_corrupt(path, &encoded);
            return Ok(ProviderDemandPlanCacheLookup::Corrupt);
        }
        // Logical paths deliberately survive relocation and are shared by
        // independent packages. A source mismatch is not corruption: this
        // record may still be valid for another tree using the shared cache.
        for source in &decoded.sources {
            let Some(source_path) =
                resolve_cached_source_path(&source.path.identity(), source_roots)
            else {
                return Ok(ProviderDemandPlanCacheLookup::Invalidated);
            };
            let Ok(file) = sources.read_source(&source_path) else {
                return Ok(ProviderDemandPlanCacheLookup::Invalidated);
            };
            if file.text.len() != source.len
                || source_content_fingerprint(&file.text) != source.fingerprint
            {
                return Ok(ProviderDemandPlanCacheLookup::Invalidated);
            }
        }
        if install_symbol_dictionary(&decoded.symbols, decoded.demand_symbols, symbols).is_none() {
            retire_corrupt(path, &encoded);
            return Ok(ProviderDemandPlanCacheLookup::Corrupt);
        }
        let Some(demands) = remap_provider_demands(decoded.demands, source_roots) else {
            return Ok(ProviderDemandPlanCacheLookup::Invalidated);
        };
        let record = PlanRecord {
            slot,
            fingerprint: plan_record_fingerprint(&encoded),
        };
        Ok(ProviderDemandPlanCacheLookup::Hit(
            CachedProviderDemandPlan { demands, record },
        ))
    }

    pub(crate) fn publish_provider_demand_plan(
        &self,
        identity: ProviderDemandPlanIdentity<'_>,
        source_paths: &[SourcePath],
        demands: &HashSet<ProviderDemand>,
        sources: &SourceDatabase,
        symbols: &SymbolTable,
    ) -> io::Result<()> {
        let encoded =
            encode_provider_demand_plan(identity, source_paths, demands, sources, symbols)?;
        validate_cache_entry_size(encoded.len())?;
        let directory = self.provider_demand_plan_directory(identity.key);
        ensure_cache_directory(&self.root, &directory)?;
        let _lock = lock_frontend_entry(&slot_path(&directory, 0))?;
        let mut vacant = None;
        let mut oldest = None;
        for slot in 0..PLAN_SLOTS {
            let path = slot_path(&directory, slot);
            let file = match open_cache_file(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    vacant.get_or_insert(path);
                    continue;
                }
                Err(_) => continue,
            };
            let metadata = file.metadata()?;
            if metadata.len() == encoded.len() as u64 {
                let mut current = Vec::new();
                file.take(encoded.len() as u64 + 1)
                    .read_to_end(&mut current)?;
                if current == encoded {
                    return Ok(());
                }
            }
            let modified = metadata.modified()?;
            if oldest.as_ref().is_none_or(|(time, _)| modified < *time) {
                oldest = Some((modified, path));
            }
        }
        let destination = vacant
            .or_else(|| oldest.map(|(_, path)| path))
            .ok_or_else(|| io::Error::other("no usable provider plan slot"))?;
        let mut staged = nia_compat::TemporaryFile::create_in(&directory, "nia-plan", "tmp")?;
        staged.write_all(&encoded)?;
        staged.close()?;
        fs::rename(staged.path(), destination)?;
        staged.persist();
        Ok(())
    }

    pub(crate) fn remove_provider_demand_plan_record(
        &self,
        key: FrontendProviderDemandPlanCacheKey,
        record: PlanRecord,
    ) {
        let directory = self.provider_demand_plan_directory(key);
        let path = slot_path(&directory, record.slot);
        if validate_cache_namespace(&self.root, &directory).is_ok()
            && let Ok(_lock) = lock_frontend_entry(&path)
            && let Ok(Some(bytes)) = read_cache_entry(&path)
            && plan_record_fingerprint(&bytes) == record.fingerprint
        {
            let _ = fs::remove_file(path);
        }
    }

    pub(crate) fn provider_demand_plan_directory(
        &self,
        key: FrontendProviderDemandPlanCacheKey,
    ) -> PathBuf {
        let [first, second] = key.parts();
        self.root
            .join("artifacts")
            .join("frontend")
            .join(FRONTEND_CACHE.path_component)
            .join("provider-demand-plans")
            .join(format!("{first:016x}{second:016x}"))
    }
}

#[derive(Debug)]
pub(super) struct ProviderDemandPlanSource {
    pub(super) path: SourcePath,
    pub(super) fingerprint: SourceContentFingerprint,
    pub(super) len: usize,
}

#[derive(Debug)]
pub(super) struct DecodedProviderDemandPlan {
    pub(super) key: [u64; 2],
    pub(super) namespace: [u64; 2],
    pub(super) entry: String,
    pub(super) module_map: [u64; 2],
    pub(super) package_root_used_paths: bool,
    pub(super) sources: Vec<ProviderDemandPlanSource>,
    pub(super) symbols: Vec<(SymbolId, String)>,
    pub(super) demand_symbols: BTreeSet<SymbolId>,
    pub(super) demands: HashSet<ProviderDemand>,
}

/// Identity header every persisted provider demand plan is validated against.
///
/// A plan is reusable only for the same cache key, namespace, entry source,
/// module map, and package-root processing policy.
#[derive(Clone, Copy)]
pub(crate) struct ProviderDemandPlanIdentity<'a> {
    pub(crate) key: FrontendProviderDemandPlanCacheKey,
    pub(crate) namespace: FrontendCacheNamespace,
    pub(crate) entry: &'a SourceIdentity,
    pub(crate) module_map: FrontendModuleMapFingerprint,
    pub(crate) package_root_used_paths: bool,
}

impl ProviderDemandPlanIdentity<'_> {
    pub(super) fn matches(&self, decoded: &DecodedProviderDemandPlan) -> bool {
        decoded.key == self.key.parts()
            && decoded.namespace == self.namespace.parts()
            && decoded.entry == self.entry.normalized_path()
            && decoded.module_map == self.module_map.parts()
            && decoded.package_root_used_paths == self.package_root_used_paths
    }

    fn write(&self, payload: &mut Vec<u8>) {
        write_parts(payload, self.key.parts());
        write_parts(payload, self.namespace.parts());
        write_string(payload, self.entry.normalized_path());
        write_parts(payload, self.module_map.parts());
        payload.push(u8::from(self.package_root_used_paths));
    }
}

pub(super) fn encode_provider_demand_plan(
    identity: ProviderDemandPlanIdentity<'_>,
    source_paths: &[SourcePath],
    demands: &HashSet<ProviderDemand>,
    sources: &SourceDatabase,
    symbols: &SymbolTable,
) -> io::Result<Vec<u8>> {
    let mut source_paths = source_paths.to_vec();
    source_paths.sort_unstable_by(|left, right| {
        left.identity()
            .normalized_path()
            .cmp(right.identity().normalized_path())
    });
    source_paths.dedup_by(|left, right| left.identity() == right.identity());

    let mut payload = Vec::new();
    identity.write(&mut payload);
    payload.extend_from_slice(&(source_paths.len() as u64).to_le_bytes());
    for path in source_paths {
        let file = sources.read_source(&path)?;
        write_string(&mut payload, path.identity().normalized_path());
        write_parts(&mut payload, source_content_fingerprint(&file.text).parts());
        payload.extend_from_slice(&(file.text.len() as u64).to_le_bytes());
    }

    let mut demand_symbols = BTreeSet::new();
    for demand in demands {
        match demand.request {
            ProviderRequest::Method {
                target_type_name,
                target_package,
                ref target_module_segments,
                method_name,
            } => {
                demand_symbols.extend(target_type_name);
                demand_symbols.insert(target_package);
                demand_symbols.extend(target_module_segments.iter().copied());
                demand_symbols.extend(method_name);
            }
            ProviderRequest::TraitImpl {
                target_type_name,
                target_package,
                ref target_module_segments,
                trait_name,
                trait_package,
                ref trait_type_arguments,
            } => {
                demand_symbols.extend(target_type_name);
                demand_symbols.extend(target_package);
                demand_symbols.extend(target_module_segments.iter().copied());
                demand_symbols.insert(trait_name);
                demand_symbols.extend(trait_package);
                for argument in trait_type_arguments {
                    demand_symbols.extend(argument.name);
                    demand_symbols.extend(argument.package);
                }
            }
            ProviderRequest::ModuleSemantic { .. } | ProviderRequest::ModuleBody { .. } => {}
        }
    }
    write_symbol_dictionary(&mut payload, demand_symbols, symbols)?;

    let mut demands = demands.iter().collect::<Vec<_>>();
    demands.sort_unstable_by(|left, right| compare_provider_demands(left, right));
    payload.extend_from_slice(&(demands.len() as u64).to_le_bytes());
    for demand in demands {
        write_string(
            &mut payload,
            demand.source_path.identity().normalized_path(),
        );
        match &demand.request {
            ProviderRequest::Method {
                target_type_name,
                target_package,
                target_module_segments,
                method_name,
            } => {
                payload.push(0);
                write_optional_symbol(&mut payload, *target_type_name);
                payload.extend_from_slice(&target_package.raw().to_le_bytes());
                payload.extend_from_slice(&(target_module_segments.len() as u64).to_le_bytes());
                for segment in target_module_segments {
                    payload.extend_from_slice(&segment.raw().to_le_bytes());
                }
                write_optional_symbol(&mut payload, *method_name);
            }
            ProviderRequest::TraitImpl {
                target_type_name,
                target_package,
                target_module_segments,
                trait_name,
                trait_package,
                trait_type_arguments,
            } => {
                payload.push(1);
                write_optional_symbol(&mut payload, *target_type_name);
                write_optional_symbol(&mut payload, *target_package);
                payload.extend_from_slice(&(target_module_segments.len() as u64).to_le_bytes());
                for segment in target_module_segments {
                    payload.extend_from_slice(&segment.raw().to_le_bytes());
                }
                payload.extend_from_slice(&trait_name.raw().to_le_bytes());
                write_optional_symbol(&mut payload, *trait_package);
                payload.extend_from_slice(&(trait_type_arguments.len() as u64).to_le_bytes());
                for argument in trait_type_arguments {
                    write_optional_symbol(&mut payload, argument.name);
                    write_optional_symbol(&mut payload, argument.package);
                }
            }
            ProviderRequest::ModuleSemantic { module_path } => {
                payload.push(2);
                write_string(&mut payload, module_path.identity().normalized_path());
            }
            ProviderRequest::ModuleBody { module_path } => {
                payload.push(3);
                write_string(&mut payload, module_path.identity().normalized_path());
            }
        }
    }

    let mut encoded = Vec::with_capacity(48 + payload.len());
    encoded.extend_from_slice(FRONTEND_PROVIDER_DEMAND_PLAN.magic);
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    write_parts(
        &mut encoded,
        provider_demand_plan_checksum(&payload).parts(),
    );
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

pub(super) fn decode_provider_demand_plan(encoded: &[u8]) -> Option<DecodedProviderDemandPlan> {
    let mut cursor = Cursor::new(encoded);
    let mut magic = [0; 8];
    cursor.read_exact(&mut magic).ok()?;
    (magic == *FRONTEND_PROVIDER_DEMAND_PLAN.magic).then_some(())?;
    let payload_len = read_len(&mut cursor, MAX_CACHE_PAYLOAD_BYTES)?;
    let checksum = QueryFingerprint::from_parts(read_parts(&mut cursor)?);
    let mut payload = vec![0; payload_len];
    cursor.read_exact(&mut payload).ok()?;
    (usize::try_from(cursor.position()).ok()? == encoded.len()).then_some(())?;
    (provider_demand_plan_checksum(&payload) == checksum).then_some(())?;

    let mut cursor = Cursor::new(payload.as_slice());
    let key = read_parts(&mut cursor)?;
    let namespace = read_parts(&mut cursor)?;
    let entry = read_canonical_source_path(&mut cursor, payload_len)?;
    let module_map = read_parts(&mut cursor)?;
    let package_root_used_paths = read_bool(&mut cursor)?;
    let source_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut manifest_sources = Vec::with_capacity(source_len);
    for _ in 0..source_len {
        let path = SourcePath::from_normalized_unchecked(read_canonical_source_path(
            &mut cursor,
            payload_len,
        )?);
        let fingerprint = SourceContentFingerprint::from_parts(read_parts(&mut cursor)?);
        let len = usize::try_from(read_u64(&mut cursor)?).ok()?;
        manifest_sources.push(ProviderDemandPlanSource {
            path,
            fingerprint,
            len,
        });
    }
    manifest_sources
        .windows(2)
        .all(|pair| pair[0].path.as_str() < pair[1].path.as_str())
        .then_some(())?;

    let symbols = read_symbol_dictionary(&mut cursor, payload_len)?;
    let demand_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
    let mut demands = Vec::with_capacity(demand_len);
    let mut demand_symbols = BTreeSet::new();
    for _ in 0..demand_len {
        let source_path = SourcePath::from_normalized_unchecked(read_canonical_source_path(
            &mut cursor,
            payload_len,
        )?);
        let request = match read_u8(&mut cursor)? {
            0 => {
                let target_type_name = read_optional_symbol(&mut cursor)?;
                let target_package = read_symbol(&mut cursor)?;
                let target_module_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
                let mut target_module_segments = Vec::with_capacity(target_module_len);
                for _ in 0..target_module_len {
                    target_module_segments.push(read_symbol(&mut cursor)?);
                }
                let method_name = read_optional_symbol(&mut cursor)?;
                demand_symbols.extend(target_type_name);
                demand_symbols.insert(target_package);
                demand_symbols.extend(target_module_segments.iter().copied());
                demand_symbols.extend(method_name);
                ProviderRequest::Method {
                    target_type_name,
                    target_package,
                    target_module_segments,
                    method_name,
                }
            }
            1 => {
                let target_type_name = read_optional_symbol(&mut cursor)?;
                let target_package = read_optional_symbol(&mut cursor)?;
                let target_module_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
                let mut target_module_segments = Vec::with_capacity(target_module_len);
                for _ in 0..target_module_len {
                    target_module_segments.push(read_symbol(&mut cursor)?);
                }
                let trait_name = read_symbol(&mut cursor)?;
                let trait_package = read_optional_symbol(&mut cursor)?;
                let argument_len = read_len(&mut cursor, MAX_CACHE_SEQUENCE_LEN)?;
                let mut trait_type_arguments = Vec::with_capacity(argument_len);
                for _ in 0..argument_len {
                    trait_type_arguments.push(ProviderTypeArgument {
                        name: read_optional_symbol(&mut cursor)?,
                        package: read_optional_symbol(&mut cursor)?,
                    });
                }
                demand_symbols.extend(target_type_name);
                demand_symbols.extend(target_package);
                demand_symbols.extend(target_module_segments.iter().copied());
                demand_symbols.insert(trait_name);
                demand_symbols.extend(trait_package);
                for argument in &trait_type_arguments {
                    demand_symbols.extend(argument.name);
                    demand_symbols.extend(argument.package);
                }
                ProviderRequest::TraitImpl {
                    target_type_name,
                    target_package,
                    target_module_segments,
                    trait_name,
                    trait_package,
                    trait_type_arguments,
                }
            }
            2 => ProviderRequest::ModuleSemantic {
                module_path: SourcePath::from_normalized_unchecked(read_canonical_source_path(
                    &mut cursor,
                    payload_len,
                )?),
            },
            3 => ProviderRequest::ModuleBody {
                module_path: SourcePath::from_normalized_unchecked(read_canonical_source_path(
                    &mut cursor,
                    payload_len,
                )?),
            },
            _ => return None,
        };
        demands.push(ProviderDemand {
            source_path,
            request,
        });
    }
    demands
        .windows(2)
        .all(|pair| compare_provider_demands(&pair[0], &pair[1]).is_lt())
        .then_some(())?;
    (usize::try_from(cursor.position()).ok()? == payload_len).then_some(())?;
    Some(DecodedProviderDemandPlan {
        key,
        namespace,
        entry,
        module_map,
        package_root_used_paths,
        sources: manifest_sources,
        symbols,
        demand_symbols,
        demands: demands.into_iter().collect(),
    })
}

pub(super) fn provider_demand_plan_paths_are_closed(plan: &DecodedProviderDemandPlan) -> bool {
    let manifest = plan
        .sources
        .iter()
        .map(|source| source.path.as_str())
        .collect::<HashSet<_>>();
    // Every path carried by a demand must be covered by the fingerprinted
    // source manifest; otherwise a cache hit could depend on unchecked input.
    manifest.contains(plan.entry.as_str())
        && plan.demands.iter().all(|demand| {
            manifest.contains(demand.source_path.as_str())
                && match &demand.request {
                    ProviderRequest::Method { .. } | ProviderRequest::TraitImpl { .. } => true,
                    ProviderRequest::ModuleSemantic { module_path }
                    | ProviderRequest::ModuleBody { module_path } => {
                        manifest.contains(module_path.as_str())
                    }
                }
        })
}

pub(super) fn remap_provider_demands(
    demands: HashSet<ProviderDemand>,
    source_roots: &[SourcePath],
) -> Option<HashSet<ProviderDemand>> {
    demands
        .into_iter()
        .map(|demand| {
            let source_path =
                resolve_cached_source_path(&demand.source_path.identity(), source_roots)?;
            let request = match demand.request {
                request @ ProviderRequest::Method { .. } => request,
                request @ ProviderRequest::TraitImpl { .. } => request,
                ProviderRequest::ModuleSemantic { module_path } => {
                    ProviderRequest::ModuleSemantic {
                        module_path: resolve_cached_source_path(
                            &module_path.identity(),
                            source_roots,
                        )?,
                    }
                }
                ProviderRequest::ModuleBody { module_path } => ProviderRequest::ModuleBody {
                    module_path: resolve_cached_source_path(&module_path.identity(), source_roots)?,
                },
            };
            Some(ProviderDemand {
                source_path,
                request,
            })
        })
        .collect()
}

pub(super) fn resolve_cached_source_path(
    identity: &SourceIdentity,
    source_roots: &[SourcePath],
) -> Option<SourcePath> {
    let logical = identity.normalized_path();
    if let Some(root) = source_roots
        .iter()
        .find(|root| root.identity().normalized_path() == logical)
    {
        return Some(root.clone());
    }

    // Cache identities are logical and stable, while source roots may move.
    // A tree root's modules live in the root file's directory, so rebuild a
    // physical path below the longest matching root directory.
    let remapped = source_roots
        .iter()
        .filter_map(|root| {
            let root_identity = root.identity();
            let logical_root = root_identity
                .normalized_path()
                .rsplit_once('/')
                .map_or("", |(directory, _)| directory);
            let physical_root = root
                .as_str()
                .rsplit_once('/')
                .map_or("", |(directory, _)| directory);
            let display_root = root
                .display_path()
                .rsplit_once('/')
                .map_or("", |(directory, _)| directory);
            let suffix = if logical_root.is_empty() {
                logical
            } else {
                logical.strip_prefix(logical_root)?.strip_prefix('/')?
            };
            let below = |directory: &str| {
                if directory.is_empty() {
                    suffix.to_owned()
                } else {
                    format!("{directory}/{suffix}")
                }
            };
            // The module keeps the place under its root that people see, as
            // when the root's modules were first loaded.
            Some((
                logical_root.len(),
                SourcePath::with_identity_and_display_path(
                    below(physical_root),
                    logical,
                    below(display_root),
                ),
            ))
        })
        .max_by_key(|(prefix_len, _)| *prefix_len)
        .map(|(_, path)| path);
    if remapped.is_some() {
        return remapped;
    }

    (!logical.contains(":/")).then(|| SourcePath::new(logical))
}

fn read_canonical_source_path(cursor: &mut Cursor<&[u8]>, limit: usize) -> Option<String> {
    let path = read_string(cursor, limit)?;
    (SourcePath::new(&path).as_str() == path).then_some(path)
}

fn compare_provider_demands(left: &ProviderDemand, right: &ProviderDemand) -> std::cmp::Ordering {
    left.source_path
        .identity()
        .normalized_path()
        .cmp(right.source_path.identity().normalized_path())
        .then_with(|| compare_provider_requests(&left.request, &right.request))
}

fn compare_provider_requests(
    left: &ProviderRequest,
    right: &ProviderRequest,
) -> std::cmp::Ordering {
    let tag = |request: &ProviderRequest| match request {
        ProviderRequest::Method { .. } => 0_u8,
        ProviderRequest::TraitImpl { .. } => 1,
        ProviderRequest::ModuleSemantic { .. } => 2,
        ProviderRequest::ModuleBody { .. } => 3,
    };
    tag(left)
        .cmp(&tag(right))
        .then_with(|| match (left, right) {
            (
                ProviderRequest::Method {
                    target_type_name: left_target,
                    target_package: left_package,
                    target_module_segments: left_segments,
                    method_name: left_method,
                },
                ProviderRequest::Method {
                    target_type_name: right_target,
                    target_package: right_package,
                    target_module_segments: right_segments,
                    method_name: right_method,
                },
            ) => left_target
                .map(SymbolId::raw)
                .cmp(&right_target.map(SymbolId::raw))
                .then_with(|| left_package.raw().cmp(&right_package.raw()))
                .then_with(|| {
                    left_segments
                        .iter()
                        .map(|symbol| symbol.raw())
                        .cmp(right_segments.iter().map(|symbol| symbol.raw()))
                })
                .then_with(|| left_method.cmp(right_method)),
            (
                ProviderRequest::TraitImpl {
                    target_type_name: left_target,
                    target_package: left_target_package,
                    target_module_segments: left_module_segments,
                    trait_name: left_trait,
                    trait_package: left_trait_package,
                    trait_type_arguments: left_arguments,
                    ..
                },
                ProviderRequest::TraitImpl {
                    target_type_name: right_target,
                    target_package: right_target_package,
                    target_module_segments: right_module_segments,
                    trait_name: right_trait,
                    trait_package: right_trait_package,
                    trait_type_arguments: right_arguments,
                    ..
                },
            ) => left_target
                .map(SymbolId::raw)
                .cmp(&right_target.map(SymbolId::raw))
                .then_with(|| {
                    left_target_package
                        .map(SymbolId::raw)
                        .cmp(&right_target_package.map(SymbolId::raw))
                })
                .then_with(|| {
                    left_module_segments
                        .iter()
                        .map(|symbol| symbol.raw())
                        .cmp(right_module_segments.iter().map(|symbol| symbol.raw()))
                })
                .then_with(|| left_trait.raw().cmp(&right_trait.raw()))
                .then_with(|| {
                    left_trait_package
                        .map(SymbolId::raw)
                        .cmp(&right_trait_package.map(SymbolId::raw))
                })
                .then_with(|| {
                    left_arguments
                        .iter()
                        .map(|argument| {
                            (
                                argument.name.map(SymbolId::raw),
                                argument.package.map(SymbolId::raw),
                            )
                        })
                        .cmp(right_arguments.iter().map(|argument| {
                            (
                                argument.name.map(SymbolId::raw),
                                argument.package.map(SymbolId::raw),
                            )
                        }))
                }),
            (
                ProviderRequest::ModuleSemantic {
                    module_path: left_path,
                },
                ProviderRequest::ModuleSemantic {
                    module_path: right_path,
                },
            )
            | (
                ProviderRequest::ModuleBody {
                    module_path: left_path,
                },
                ProviderRequest::ModuleBody {
                    module_path: right_path,
                },
            ) => left_path
                .identity()
                .normalized_path()
                .cmp(right_path.identity().normalized_path()),
            _ => std::cmp::Ordering::Equal,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A module found again through a cached plan is shown where it was when
    /// first loaded, below its root's displayed directory, so what a build
    /// emits, such as the file named in a trap report, does not depend on
    /// whether a cache answered.
    #[test]
    fn cached_paths_keep_the_display_path_of_their_root() {
        let roots = [SourcePath::with_identity_and_display_path(
            "/moved/app/lib/root.nia",
            "build-package:root:/lib/root.nia",
            "lib/root.nia",
        )];
        let path = resolve_cached_source_path(
            &SourceIdentity::new("build-package:root:/lib/parse/deep.nia"),
            &roots,
        )
        .expect("a module below the root");
        assert_eq!(path.as_str(), "/moved/app/lib/parse/deep.nia");
        assert_eq!(
            path.identity_ref().normalized_path(),
            "build-package:root:/lib/parse/deep.nia"
        );
        assert_eq!(path.display_path(), "lib/parse/deep.nia");

        let root = resolve_cached_source_path(&roots[0].identity(), &roots).expect("the root");
        assert_eq!(root.display_path(), "lib/root.nia");
    }
}
