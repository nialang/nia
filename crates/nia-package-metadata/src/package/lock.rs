use super::fs_util::*;
use super::manifest::*;
use super::*;

/// Current on-disk lockfile schema.
pub const LOCKFILE_VERSION: u32 = 2;
pub(super) const MAX_LOCKFILE_BYTES: usize = 4 * 1024 * 1024;

/// Reproducible package source selections recorded in `nia.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageLock {
    pub version: u32,
    #[serde(default, rename = "packages")]
    pub package: Vec<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LockedSource {
    Path {
        owner: String,
        path: String,
        namespace: String,
        package: String,
        version: String,
        source_fingerprint: String,
    },
    Git {
        url: String,
        selector: String,
        revision: String,
        source_fingerprint: String,
    },
    Registry {
        registry: String,
        namespace: String,
        package: String,
        version: String,
        archive_digest: String,
        source_fingerprint: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedPackage {
    pub name: String,
    pub source: LockedSource,
}

impl LockedSource {
    fn reachability_identity(&self) -> Option<String> {
        match self {
            Self::Path { owner, path, .. } => Some(format!("path\0{owner}\0{path}")),
            Self::Git { url, selector, .. } => Some(format!("git\0{url}\0{selector}")),
            Self::Registry {
                registry,
                namespace,
                package,
                ..
            } => Some(format!("registry\0{registry}\0{namespace}\0{package}")),
        }
    }

    fn git_identity(&self) -> Option<(&str, &str)> {
        match self {
            Self::Git { url, selector, .. } => Some((url, selector)),
            Self::Path { .. } | Self::Registry { .. } => None,
        }
    }

    fn update_kind(&self) -> Option<LockUpdateKind> {
        match self {
            Self::Git { .. } => Some(LockUpdateKind::Git),
            Self::Registry { .. } => Some(LockUpdateKind::Registry),
            Self::Path { .. } => None,
        }
    }

    fn update_value(&self) -> Option<&str> {
        match self {
            Self::Git { revision, .. } => Some(revision),
            Self::Registry { version, .. } => Some(version),
            Self::Path { .. } => None,
        }
    }

    fn update_selector(&self) -> Option<String> {
        match self {
            Self::Git { selector, .. } => Some(selector.clone()),
            Self::Registry {
                registry,
                namespace,
                package,
                ..
            } => Some(format!("registry:{registry}/{namespace}/{package}")),
            Self::Path { .. } => None,
        }
    }

    fn source_fingerprint(&self) -> Option<&str> {
        match self {
            Self::Git {
                source_fingerprint, ..
            }
            | Self::Registry {
                source_fingerprint, ..
            }
            | Self::Path {
                source_fingerprint, ..
            } => Some(source_fingerprint),
        }
    }
}

pub(super) fn same_locked_selector(left: &LockedPackage, right: &LockedPackage) -> bool {
    if left.name != right.name
        && !(matches!(left.source, LockedSource::Registry { .. })
            && matches!(right.source, LockedSource::Registry { .. }))
    {
        return false;
    }
    match (&left.source, &right.source) {
        (
            LockedSource::Git {
                url: left_url,
                selector: left_selector,
                ..
            },
            LockedSource::Git {
                url: right_url,
                selector: right_selector,
                ..
            },
        ) => left_url == right_url && left_selector == right_selector,
        (
            LockedSource::Registry {
                registry: left_registry,
                namespace: left_namespace,
                package: left_package,
                ..
            },
            LockedSource::Registry {
                registry: right_registry,
                namespace: right_namespace,
                package: right_package,
                ..
            },
        ) => {
            left_registry == right_registry
                && left_namespace == right_namespace
                && left_package == right_package
        }
        (
            LockedSource::Path {
                owner: left_owner,
                path: left_path,
                ..
            },
            LockedSource::Path {
                owner: right_owner,
                path: right_path,
                ..
            },
        ) => left_owner == right_owner && left_path == right_path,
        _ => false,
    }
}

impl Default for PackageLock {
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            package: Vec::new(),
        }
    }
}

impl PackageLock {
    pub(super) fn validate(&self, error_kind: io::ErrorKind) -> io::Result<()> {
        if self.version != LOCKFILE_VERSION {
            return Err(io::Error::new(
                error_kind,
                format!("unsupported nia.lock version {}", self.version),
            ));
        }
        let mut identities = BTreeSet::new();
        let mut registry_versions = BTreeMap::<(&str, &str, &str), &str>::new();
        let mut registry_bindings = BTreeMap::<(&str, &str, &str), (&str, &str, &str)>::new();
        let mut registry_sources = BTreeMap::<(&str, &str), &str>::new();
        for package in &self.package {
            validate_dependency_name(&package.name).map_err(|error| {
                io::Error::new(
                    error_kind,
                    format!("invalid lockfile package name: {error}"),
                )
            })?;
            let identity = match &package.source {
                LockedSource::Git {
                    url,
                    selector,
                    revision,
                    source_fingerprint,
                } => {
                    if url.is_empty() || url.contains(['\r', '\n']) {
                        return Err(io::Error::new(error_kind, "lockfile Git URL is invalid"));
                    }
                    let canonical_url = canonical_git_source(url).map_err(|error| {
                        io::Error::new(error_kind, format!("lockfile Git URL is invalid: {error}"))
                    })?;
                    if canonical_url != *url {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile Git URL is not canonical",
                        ));
                    }
                    if selector.is_empty() || selector.contains(['\r', '\n']) {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile Git selector is invalid",
                        ));
                    }
                    if revision.len() != 40
                        || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
                    {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile Git revision must be a full hexadecimal commit",
                        ));
                    }
                    validate_blake3_text(source_fingerprint, "source fingerprint", error_kind)?;
                    format!("git\0{url}\0{selector}")
                }
                LockedSource::Registry {
                    registry,
                    namespace,
                    package,
                    version,
                    archive_digest,
                    source_fingerprint,
                } => {
                    validate_registry_package_segment(namespace, "lockfile")
                        .map_err(|error| io::Error::new(error_kind, error))?;
                    validate_registry_package_segment(package, "lockfile")
                        .map_err(|error| io::Error::new(error_kind, error))?;
                    if registry.is_empty()
                        || registry.len() > 64
                        || !registry.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                        })
                    {
                        return Err(io::Error::new(error_kind, "lockfile registry is invalid"));
                    }
                    PackageVersion::parse(version).map_err(|error| {
                        io::Error::new(
                            error_kind,
                            format!("lockfile package version is invalid: {error}"),
                        )
                    })?;
                    validate_blake3_text(archive_digest, "archive digest", error_kind)?;
                    validate_blake3_text(source_fingerprint, "source fingerprint", error_kind)?;
                    if registry_sources
                        .insert((namespace, package), registry)
                        .is_some_and(|previous| previous != registry)
                    {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile selects one registry package from multiple registries",
                        ));
                    }
                    if registry_versions
                        .insert((registry, namespace, package), version)
                        .is_some_and(|previous| previous != version)
                    {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile selects multiple versions of one registry package",
                        ));
                    }
                    if registry_bindings
                        .insert(
                            (registry, namespace, package),
                            (version, archive_digest, source_fingerprint),
                        )
                        .is_some_and(|previous| {
                            previous != (version, archive_digest, source_fingerprint)
                        })
                    {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile binds one registry package to multiple archive or source fingerprints",
                        ));
                    }
                    format!("registry\0{registry}\0{namespace}\0{package}")
                }
                LockedSource::Path {
                    owner,
                    path,
                    namespace,
                    package,
                    version,
                    source_fingerprint,
                } => {
                    if owner.is_empty()
                        || owner.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
                        || path.is_empty()
                        || path.contains(['\r', '\n', '\0'])
                        || Path::new(path).is_absolute()
                        || path.starts_with('/')
                        || path.starts_with('\\')
                        || path.as_bytes().get(1).is_some_and(|byte| *byte == b':')
                    {
                        return Err(io::Error::new(
                            error_kind,
                            "lockfile path source is invalid",
                        ));
                    }
                    let version = PackageVersion::parse(version).map_err(|error| {
                        io::Error::new(
                            error_kind,
                            format!("lockfile package version is invalid: {error}"),
                        )
                    })?;
                    validate_package_id(&PackageId {
                        namespace: namespace.clone(),
                        name: package.clone(),
                        version,
                    })
                    .map_err(|error| io::Error::new(error_kind, error))?;
                    validate_blake3_text(source_fingerprint, "source fingerprint", error_kind)?;
                    format!("path\0{owner}\0{path}")
                }
            };
            if !identities.insert((package.name.as_str(), identity)) {
                return Err(io::Error::new(
                    error_kind,
                    "lockfile contains duplicate package source identities",
                ));
            }
        }
        Ok(())
    }

    /// Read a bounded, strict TOML lockfile. A missing lockfile is empty.
    pub fn read(path: &Path) -> io::Result<Self> {
        Self::read_snapshot(path).map(|(lock, _)| lock)
    }

    /// Retains validated original bytes for transaction rollback.
    pub(super) fn read_snapshot(path: &Path) -> io::Result<(Self, Option<Vec<u8>>)> {
        let mut bytes = Vec::new();
        match open_regular_file(path, "package lockfile") {
            Ok(file) => file
                .take((MAX_LOCKFILE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((Self::default(), None));
            }
            Err(error) => return Err(error),
        };
        if bytes.len() > MAX_LOCKFILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "package lockfile is too large",
            ));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let lock: Self = toml::from_str(text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        lock.validate(io::ErrorKind::InvalidData)?;
        Ok((lock, Some(bytes)))
    }

    /// Atomically replace a lockfile, creating its parent directory as needed.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        self.validate(io::ErrorKind::InvalidInput)?;
        let text = toml::to_string_pretty(self)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        write_atomic_path(path, text.as_bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// How resolution may change `nia.lock` and the package cache.
///
/// The policy never changes which packages are selected, so it is not part of
/// the graph fingerprint.
pub struct LockPolicy {
    /// Fail instead of adding, changing, or removing a `nia.lock` entry.
    pub locked: bool,
    /// Fail instead of fetching a Git dependency that is not cached.
    pub offline: bool,
}

/// Resolves supported Git dependencies into an immutable, project-local cache.
pub(super) struct PackageFetcher {
    pub(super) cache_root: PathBuf,
    pub(super) lock_path: PathBuf,
    pub(super) lock: PackageLock,
    /// Entries as read from disk, for `--locked` and for skipping no-op writes.
    original: Vec<LockedPackage>,
    policy: LockPolicy,
    dirty: bool,
    pub(super) state_lock: Option<File>,
    pub(super) transaction_lock: Option<PathBuf>,
    pub(super) registries: BTreeMap<String, RegistryEndpoint>,
    pub(super) registry_overrides: BTreeMap<RegistryPackageName, PackageId>,
    registry_selected: BTreeMap<RegistryPackageName, (String, PackageId)>,
    registry_sources: BTreeMap<RegistryPackageName, String>,
    registry_constraints: BTreeMap<RegistryPackageName, Vec<RegistryVersionConstraint>>,
    registry_candidates: BTreeMap<RegistryPackageName, Vec<PackageId>>,
    registry_aliases: BTreeMap<RegistryPackageName, String>,
    pub(super) registry_restart: Option<(RegistryPackageName, PackageId)>,
    pub(super) refresh_names: Option<BTreeSet<String>>,
    registry_fetch: Option<RegistryFetch>,
}

pub(super) struct RegistryResolution<'a> {
    pub(super) registries: BTreeMap<String, RegistryEndpoint>,
    pub(super) overrides: BTreeMap<RegistryPackageName, PackageId>,
    pub(super) refresh_names: Option<BTreeSet<String>>,
    pub(super) fetch: Option<RegistryFetch>,
    pub(super) transaction_lock: Option<PathBuf>,
    pub(super) attempt: usize,
    pub(super) manifest_edits: Option<&'a BTreeMap<PathBuf, String>>,
}

impl fmt::Debug for PackageFetcher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PackageFetcher")
            .field("cache_root", &self.cache_root)
            .field("lock_path", &self.lock_path)
            .field("policy", &self.policy)
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl PackageFetcher {
    #[cfg(test)]
    pub(super) fn for_root(root: &Path, policy: LockPolicy) -> io::Result<Self> {
        Self::for_root_with_registries(
            root,
            policy,
            BTreeMap::new(),
            BTreeMap::new(),
            None,
            None,
            None,
        )
    }

    pub(super) fn for_root_with_registries(
        root: &Path,
        policy: LockPolicy,
        registries: BTreeMap<String, RegistryEndpoint>,
        registry_overrides: BTreeMap<RegistryPackageName, PackageId>,
        refresh_names: Option<BTreeSet<String>>,
        registry_fetch: Option<RegistryFetch>,
        transaction_lock: Option<PathBuf>,
    ) -> io::Result<Self> {
        let state_root = workspace_state_root(root)?;
        let lock_path = state_root.join("nia.lock");
        let lock = PackageLock::read(&lock_path)?;
        Ok(Self {
            cache_root: state_layout(&state_root).packages_dir(),
            original: lock.package.clone(),
            lock,
            lock_path,
            policy,
            dirty: false,
            state_lock: None,
            transaction_lock,
            registries,
            registry_overrides,
            registry_selected: BTreeMap::new(),
            registry_sources: BTreeMap::new(),
            registry_constraints: BTreeMap::new(),
            registry_candidates: BTreeMap::new(),
            registry_aliases: BTreeMap::new(),
            registry_restart: None,
            refresh_names,
            registry_fetch,
        })
    }

    pub(super) fn package_cache(&self, create: bool) -> io::Result<Option<Dir>> {
        match open_cache_root(&self.cache_root, create) {
            Ok(directory) => Ok(Some(directory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn cached_package(&self, cache: &Dir, name: &str) -> io::Result<Option<PathBuf>> {
        match open_cache_directory(cache, name, false) {
            Ok(_) => Ok(Some(self.cache_root.join(name))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn resolve(
        &mut self,
        owner_root: &Path,
        owner: &PackageId,
        dependency: &PackageDependency,
        dependency_chain: &[String],
    ) -> io::Result<PathBuf> {
        match &dependency.source {
            DependencySource::Path(path) => {
                let unresolved = owner_root.join(path);
                match open_cache_root(&unresolved, false) {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Ok(unresolved);
                    }
                    Err(error) => return Err(error),
                };
                let destination = canonical_real_directory(&unresolved)?;
                if !regular_file_exists(&destination.join("nia.toml"), "package manifest")? {
                    return Ok(destination);
                }
                self.lock_state()?;
                let manifest = PackageManifest::read(&destination)?;
                let identity = package_source_identity_with_selection(
                    &destination,
                    manifest.package.clone(),
                    &manifest.source,
                )?;
                let source_fingerprint =
                    format!("blake3:{}", hex_digest(&identity.source_fingerprint));
                let owner_identity = owner.canonical_text();
                let expected = LockedPackage {
                    name: dependency.name.clone(),
                    source: LockedSource::Path {
                        owner: owner_identity,
                        path: path.clone(),
                        namespace: manifest.package.namespace.clone(),
                        package: manifest.package.name.clone(),
                        version: manifest.package.version.as_str().to_owned(),
                        source_fingerprint: source_fingerprint.clone(),
                    },
                };
                if let Some(entry) = self
                    .lock
                    .package
                    .iter()
                    .find(|entry| same_locked_selector(entry, &expected))
                {
                    if entry != &expected {
                        if self.policy.locked {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!(
                                    "path dependency {} changed, and locked mode forbids updating nia.lock",
                                    dependency.name
                                ),
                            ));
                        }
                        self.lock
                            .package
                            .retain(|entry| !same_locked_selector(entry, &expected));
                        self.lock.package.push(expected);
                        self.lock.package.sort();
                        self.dirty = true;
                    }
                } else if self.policy.locked {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "path dependency {} is not recorded in nia.lock, and locked mode forbids adding it",
                            dependency.name
                        ),
                    ));
                } else {
                    self.lock
                        .package
                        .retain(|entry| !same_locked_selector(entry, &expected));
                    self.lock.package.push(expected);
                    self.lock.package.sort();
                    self.dirty = true;
                }
                Ok(destination)
            }
            DependencySource::Registry {
                registry,
                package,
                requirement,
            } => self.resolve_registry(
                owner,
                dependency,
                dependency_chain,
                registry,
                package,
                requirement,
            ),
            DependencySource::Git {
                url,
                rev,
                tag,
                branch,
            } => {
                self.lock_state()?;
                let source = canonical_git_source(url)?;
                let requested = rev
                    .clone()
                    .or_else(|| tag.clone())
                    .or_else(|| branch.clone());
                let selector = git_lock_selector(rev, tag, branch);
                let refresh = self
                    .refresh_names
                    .as_ref()
                    .is_some_and(|names| names.is_empty() || names.contains(&dependency.name));
                let mut cache_directory = self.package_cache(false)?;
                if let Some(entry) = self.lock.package.iter().find(|entry| {
                    entry.name == dependency.name
                        && matches!(
                            &entry.source,
                            LockedSource::Git { url, selector: locked_selector, .. }
                                if url == &source && locked_selector == &selector
                        )
                }) && !refresh
                {
                    let LockedSource::Git {
                        source_fingerprint, ..
                    } = &entry.source
                    else {
                        unreachable!()
                    };
                    let destination = cache_directory
                        .as_ref()
                        .map(|cache| self.cached_package(cache, &source_fingerprint[7..]))
                        .transpose()?
                        .flatten();
                    if let Some(destination) = destination {
                        let manifest = PackageManifest::read(&destination)?;
                        let identity = package_source_identity_with_selection(
                            &destination,
                            manifest.package.clone(),
                            &manifest.source,
                        )?;
                        if format!("blake3:{}", hex_digest(&identity.source_fingerprint))
                            == *source_fingerprint
                        {
                            return Ok(destination);
                        }
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "cached Git dependency `{}` at `{}` does not match the content hash in nia.lock; delete that directory to fetch the locked commit again",
                                dependency.name,
                                display_path(&destination)
                            ),
                        ));
                    }
                }
                let locked_rev = (!refresh)
                    .then(|| {
                        self.lock
                            .package
                            .iter()
                            .find(|entry| {
                                entry.name == dependency.name
                                    && matches!(
                                        &entry.source,
                                        LockedSource::Git { url, selector: locked_selector, .. }
                                            if url == &source && locked_selector == &selector
                                    )
                            })
                            .and_then(|entry| match &entry.source {
                                LockedSource::Git { revision, .. } => Some(revision.clone()),
                                LockedSource::Path { .. } | LockedSource::Registry { .. } => None,
                            })
                    })
                    .flatten();
                let fetch_rev = rev.clone().or(locked_rev);
                let key = blake3::hash(
                    format!(
                        "{source}\0{}",
                        fetch_rev
                            .as_deref()
                            .or(requested.as_deref())
                            .unwrap_or("HEAD")
                    )
                    .as_bytes(),
                );
                let destination = self.cache_root.join(key.to_hex().as_str());
                let cached_destination = cache_directory
                    .as_ref()
                    .map(|cache| self.cached_package(cache, key.to_hex().as_str()))
                    .transpose()?
                    .flatten();
                if cached_destination.is_none() {
                    if self.policy.locked {
                        let message = if fetch_rev.is_some() {
                            format!(
                                "locked Git dependency `{}` is not in the package cache, and `--locked` forbids fetching it",
                                dependency.name
                            )
                        } else {
                            format!(
                                "Git dependency `{}` ({selector}) is not recorded in nia.lock, and `--locked` forbids adding it",
                                dependency.name
                            )
                        };
                        return Err(io::Error::new(
                            if fetch_rev.is_some() {
                                io::ErrorKind::NotFound
                            } else {
                                io::ErrorKind::InvalidInput
                            },
                            message,
                        ));
                    }
                    if self.policy.offline {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "Git dependency `{}` is not in the package cache, and `--offline` forbids fetching it",
                                dependency.name
                            ),
                        ));
                    }
                    let cache = match cache_directory.take() {
                        Some(cache) => cache,
                        None => open_cache_root(&self.cache_root, true)?,
                    };
                    let staging_name = allocate_package_staging(&cache)?;
                    let staging_directory = open_cache_directory(&cache, &staging_name, false)?;
                    let checkout = checkout_source(
                        &source,
                        fetch_rev
                            .as_deref()
                            .or(requested.as_deref())
                            .unwrap_or("HEAD"),
                        &staging_directory,
                    );
                    drop(staging_directory);
                    let fetched_revision = match checkout {
                        Ok(revision) => revision,
                        Err(error) => {
                            let _ = cache.remove_dir_all(&staging_name);
                            return Err(error);
                        }
                    };
                    let destination_name = key.to_hex().to_string();
                    if let Err(error) = cache.rename(&staging_name, &cache, &destination_name) {
                        let _ = cache.remove_dir_all(&staging_name);
                        if self.cached_package(&cache, &destination_name)?.is_none() {
                            return Err(error);
                        }
                    }
                    cache_directory = Some(cache);
                    self.lock.package.retain(|entry| {
                        !(entry.name == dependency.name
                            && matches!(
                                &entry.source,
                                LockedSource::Git { url, selector: locked_selector, .. }
                                    if url == &source && locked_selector == &selector
                            ))
                    });
                    self.lock.package.push(LockedPackage {
                        name: dependency.name.clone(),
                        source: LockedSource::Git {
                            url: source.clone(),
                            selector: selector.clone(),
                            revision: fetched_revision,
                            source_fingerprint: String::new(),
                        },
                    });
                }
                let destination = cached_destination.unwrap_or(destination);
                let manifest = PackageManifest::read(&destination)?;
                let identity = package_source_identity_with_selection(
                    &destination,
                    manifest.package.clone(),
                    &manifest.source,
                )?;
                let rev = self
                    .lock
                    .package
                    .iter()
                    .find(|entry| {
                        entry.name == dependency.name
                            && matches!(
                                &entry.source,
                                LockedSource::Git { url, selector: locked_selector, .. }
                                    if url == &source && locked_selector == &selector
                            )
                    })
                    .and_then(|entry| match &entry.source {
                        LockedSource::Git { revision, .. } => Some(revision.clone()),
                        LockedSource::Path { .. } | LockedSource::Registry { .. } => None,
                    })
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "Git revision was not recorded")
                    })?;
                let source_fingerprint =
                    format!("blake3:{}", hex_digest(&identity.source_fingerprint));
                let final_destination = self.cache_root.join(&source_fingerprint[7..]);
                if final_destination != destination {
                    let cache = cache_directory
                        .as_ref()
                        .expect("package cache directory was opened");
                    if self
                        .cached_package(cache, &source_fingerprint[7..])?
                        .is_some()
                    {
                        let destination_name = destination
                            .file_name()
                            .expect("package cache path has a final component");
                        let _ = cache.remove_dir_all(destination_name);
                    } else {
                        let source_name = destination
                            .file_name()
                            .expect("package cache path has a final component");
                        cache.rename(source_name, cache, &source_fingerprint[7..])?;
                    }
                }
                self.lock.package.retain(|entry| {
                    !(entry.name == dependency.name
                        && matches!(
                            &entry.source,
                            LockedSource::Git { url, selector: locked_selector, .. }
                                if url == &source && locked_selector == &selector
                        ))
                });
                self.lock.package.push(LockedPackage {
                    name: dependency.name.clone(),
                    source: LockedSource::Git {
                        url: source,
                        selector,
                        revision: rev,
                        source_fingerprint,
                    },
                });
                self.lock.package.sort_by(|left, right| {
                    (&left.name, &left.source).cmp(&(&right.name, &right.source))
                });
                self.dirty = true;
                Ok(final_destination)
            }
        }
    }

    fn resolve_registry(
        &mut self,
        owner: &PackageId,
        dependency: &PackageDependency,
        dependency_chain: &[String],
        registry: &str,
        package: &RegistryPackageName,
        requirement: &PackageVersionRequirement,
    ) -> io::Result<PathBuf> {
        self.lock_state()?;
        record_registry_source(&mut self.registry_sources, package, registry)?;
        self.registry_constraints
            .entry(package.clone())
            .or_default()
            .push(RegistryVersionConstraint {
                package: package.clone(),
                requirement: requirement.clone(),
                requiring_package: owner.clone(),
                dependency_chain: dependency_chain.to_vec(),
            });
        let refresh = self
            .refresh_names
            .as_ref()
            .is_some_and(|names| names.is_empty() || names.contains(&dependency.name));
        let state_root = self
            .lock_path
            .parent()
            .ok_or_else(|| io::Error::other("registry state directory is unavailable"))?;
        let cache = RegistryCache::new(state_layout(state_root).registry_dir());
        let locked = self.lock.package.iter().find_map(|entry| {
            let LockedSource::Registry {
                registry: locked_registry,
                namespace,
                package: locked_package,
                version,
                archive_digest,
                source_fingerprint,
            } = &entry.source
            else {
                return None;
            };
            (locked_registry == registry
                && namespace == &package.namespace
                && locked_package == &package.name)
                .then(|| {
                    (
                        PackageId {
                            namespace: namespace.clone(),
                            name: locked_package.clone(),
                            version: PackageVersion::parse(version)
                                .expect("validated lock version"),
                        },
                        parse_blake3_lock_digest(archive_digest).expect("validated lock digest"),
                        source_fingerprint.clone(),
                    )
                })
        });
        let locked_cache_hit = !refresh
            && locked
                .as_ref()
                .is_some_and(|(_, digest, _)| cache.read_archive(digest).is_ok());
        let (selected, archive_digest, locked_fingerprint, archive) = if self.policy.locked
            || (locked_cache_hit
                && locked.as_ref().is_some_and(|(selected, ..)| {
                    self.registry_constraints[package]
                        .iter()
                        .all(|constraint| constraint.requirement.matches(&selected.version))
                        && self
                            .registry_overrides
                            .get(package)
                            .is_none_or(|version| version == selected)
                })) {
            let (selected, digest, source_fingerprint) = locked.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "registry dependency `{}` is not recorded in nia.lock",
                        dependency.name
                    ),
                )
            })?;
            if !requirement.matches(&selected.version) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "locked registry version {} does not satisfy dependency `{}` requirement {}",
                        selected.version, dependency.name, requirement
                    ),
                ));
            }
            let archive = cache.read_archive(&digest)?;
            (selected, digest, Some(source_fingerprint), archive)
        } else {
            let endpoint = self.registries.get(registry).cloned().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("registry `{registry}` is not configured"),
                )
            })?;
            let client = match &self.registry_fetch {
                Some(fetch) => {
                    let fetch = fetch.clone();
                    RegistryClient::with_fetcher(endpoint, cache.clone(), move |url| fetch(url))
                }
                None => RegistryClient::new(endpoint, cache.clone()),
            };
            let index = client.index(self.policy.offline)?;
            let candidates = index
                .packages
                .iter()
                .filter(|record| {
                    record.package.namespace == package.namespace
                        && record.package.name == package.name
                })
                .map(|record| record.package.clone())
                .collect::<Vec<_>>();
            if candidates.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "registry `{registry}` has no release for {}/{}",
                        package.namespace, package.name
                    ),
                ));
            }
            self.registry_candidates
                .entry(package.clone())
                .or_insert_with(|| candidates.clone());
            let solved = solve_registry_versions(
                self.registry_constraints
                    .get(package)
                    .expect("constraint inserted"),
                self.registry_candidates
                    .get(package)
                    .expect("candidates inserted"),
            )?
            .remove(package)
            .expect("constraint has a selected package");
            let selected = self
                .registry_overrides
                .get(package)
                .filter(|version| {
                    candidates.iter().any(|candidate| candidate == *version)
                        && self
                            .registry_constraints
                            .get(package)
                            .is_some_and(|constraints| {
                                constraints.iter().all(|constraint| {
                                    constraint.requirement.matches(&version.version)
                                })
                            })
                })
                .cloned()
                .or_else(|| {
                    locked
                        .as_ref()
                        .map(|(version, ..)| version)
                        .filter(|version| {
                            candidates.iter().any(|candidate| candidate == *version)
                                && self.registry_constraints.get(package).is_some_and(
                                    |constraints| {
                                        constraints.iter().all(|constraint| {
                                            constraint.requirement.matches(&version.version)
                                        })
                                    },
                                )
                        })
                        .cloned()
                })
                .unwrap_or(solved);
            let record = index
                .packages
                .iter()
                .find(|record| record.package == selected)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "selected registry release is missing from the index",
                    )
                })?;
            let archive = client.archive(record, self.policy.offline)?;
            (selected, record.archive_digest, None, archive)
        };
        if let Some((previous_registry, previous)) = self.registry_selected.get(package)
            && (previous_registry != registry || previous != &selected)
        {
            self.registry_restart = Some((package.clone(), selected.clone()));
        }
        self.registry_selected
            .insert(package.clone(), (registry.to_owned(), selected.clone()));
        let cache = open_cache_root(&self.cache_root, true)?;
        let staging_name = allocate_package_staging(&cache)?;
        let staging = self.cache_root.join(&staging_name);
        let staging_directory = open_cache_directory(&cache, &staging_name, false)?;
        let temporary = staging.join("package");
        let result = (|| {
            extract_registry_archive(&archive, &archive_digest, &temporary)?;
            let manifest = PackageManifest::read(&temporary)?;
            if manifest.package != selected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "registry archive identity {} does not match index release {}",
                        manifest.package.canonical_text(),
                        selected.canonical_text()
                    ),
                ));
            }
            let identity = package_source_identity_with_selection(
                &temporary,
                manifest.package.clone(),
                &manifest.source,
            )?;
            let source_fingerprint = format!("blake3:{}", hex_digest(&identity.source_fingerprint));
            if let Some(expected) = locked_fingerprint.as_deref()
                && expected != source_fingerprint
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "registry archive for `{}` does not match its locked source fingerprint",
                        dependency.name
                    ),
                ));
            }
            let destination = self.cache_root.join(&source_fingerprint[7..]);
            match cache.symlink_metadata(&source_fingerprint[7..]) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    staging_directory.rename("package", &cache, &source_fingerprint[7..])?;
                }
                Err(error) => return Err(error),
                Ok(_) => {
                    open_cache_directory(&cache, &source_fingerprint[7..], false)?;
                    let cached_manifest = PackageManifest::read(&destination)?;
                    let cached_identity = package_source_identity_with_selection(
                        &destination,
                        cached_manifest.package.clone(),
                        &cached_manifest.source,
                    )?;
                    let cached_fingerprint =
                        format!("blake3:{}", hex_digest(&cached_identity.source_fingerprint));
                    if cached_manifest.package != selected
                        || cached_fingerprint != source_fingerprint
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "cached registry dependency `{}` does not match its content address; delete `{}` to fetch it again",
                                dependency.name,
                                display_path(&destination)
                            ),
                        ));
                    }
                    staging_directory.remove_dir_all("package")?;
                }
            }
            self.record_registry_lock(
                dependency,
                registry,
                &selected,
                &archive_digest,
                &source_fingerprint,
            )?;
            Ok(destination)
        })();
        drop(staging_directory);
        let _ = cache.remove_dir_all(&staging_name);
        result
    }

    fn record_registry_lock(
        &mut self,
        dependency: &PackageDependency,
        registry: &str,
        package: &PackageId,
        archive_digest: &[u8; 32],
        source_fingerprint: &str,
    ) -> io::Result<()> {
        let alias = self
            .registry_aliases
            .entry(RegistryPackageName {
                namespace: package.namespace.clone(),
                name: package.name.clone(),
            })
            .and_modify(|alias| {
                if dependency.name < *alias {
                    *alias = dependency.name.clone();
                }
            })
            .or_insert_with(|| dependency.name.clone())
            .clone();
        let expected = LockedPackage {
            name: alias,
            source: LockedSource::Registry {
                registry: registry.to_owned(),
                namespace: package.namespace.clone(),
                package: package.name.clone(),
                version: package.version.as_str().to_owned(),
                archive_digest: format!("blake3:{}", hex_digest(archive_digest)),
                source_fingerprint: source_fingerprint.to_owned(),
            },
        };
        if let Some(entry) = self
            .lock
            .package
            .iter()
            .find(|entry| same_locked_selector(entry, &expected))
        {
            if entry.source == expected.source && entry.name == expected.name {
                return Ok(());
            }
            if entry.source == expected.source && self.policy.locked {
                return Ok(());
            }
            if entry.source != expected.source
                && matches!(
                    &entry.source,
                    LockedSource::Registry { version, .. }
                        if version == package.version.as_str()
                )
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "registry dependency `{}` does not match its nia.lock source record",
                        dependency.name
                    ),
                ));
            }
        }
        if self.policy.locked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "registry dependency `{}` is not recorded in nia.lock",
                    dependency.name
                ),
            ));
        }
        self.lock
            .package
            .retain(|entry| !same_locked_selector(entry, &expected));
        self.lock.package.push(expected);
        self.lock.package.sort();
        self.dirty = true;
        Ok(())
    }

    fn lock_state(&mut self) -> io::Result<()> {
        if self.state_lock.is_none() {
            let state_lock_path = self.transaction_lock.clone().unwrap_or_else(|| {
                state_layout(self.lock_path.parent().expect("nia.lock has a state root"))
                    .state_lock()
            });
            let lock = open_package_state_lock(&state_lock_path)?;
            if self.transaction_lock.is_none() {
                lock.lock()?;
            }
            self.lock = PackageLock::read(&self.lock_path)?;
            self.original = self.lock.package.clone();
            self.state_lock = Some(lock);
        }
        Ok(())
    }

    /// Drops lock entries that no manifest under the state root can reach.
    ///
    /// The walk covers every workspace member and every dependency scope and
    /// follows Git dependencies through their cached checkouts, so building
    /// one member or a non-test build never drops another member's or a
    /// development dependency's entry. When any part of that graph cannot be
    /// read offline, the lock is left unchanged.
    pub(super) fn prune_unreachable(&mut self) -> io::Result<()> {
        if self.lock.package.is_empty() {
            return Ok(());
        }
        let Some(state_root) = self.lock_path.parent().map(Path::to_path_buf) else {
            return Ok(());
        };
        self.lock_state()?;
        let Some(reachable) = self.reachable_lock_keys(&state_root) else {
            return Ok(());
        };
        let before = self.lock.package.len();
        self.lock
            .package
            .retain(|entry| match entry.source.git_identity() {
                Some((source, selector)) => {
                    reachable.contains(&(entry.name.clone(), format!("git\0{source}\0{selector}")))
                }
                None => entry
                    .source
                    .reachability_identity()
                    .is_none_or(|identity| reachable.contains(&(entry.name.clone(), identity))),
            });
        if self.lock.package.len() != before {
            self.dirty = true;
        }
        Ok(())
    }

    fn reachable_lock_keys(&self, state_root: &Path) -> Option<BTreeSet<(String, String)>> {
        let mut reachable = BTreeSet::new();
        if !regular_file_exists(&state_root.join("nia.toml"), "package manifest").ok()? {
            // A root package without a manifest declares no dependencies.
            return Some(reachable);
        }
        let mut pending = Vec::new();
        let raw = read_raw_manifest(state_root).ok()?;
        if raw.workspace.is_some() {
            let workspace = WorkspaceManifest::read(state_root).ok()?;
            pending.extend(
                workspace
                    .member_packages()
                    .ok()?
                    .into_iter()
                    .map(|member| (member.root, true)),
            );
            if raw.package.is_some() {
                pending.push((state_root.to_path_buf(), true));
            }
        } else {
            pending.push((state_root.to_path_buf(), true));
        }
        let mut seen = BTreeSet::new();
        while let Some((root, is_root)) = pending.pop() {
            let root = canonical_real_directory(&root).ok()?;
            // A workspace member can also be another member's dependency;
            // visit it once in each role.
            if !seen.insert((root.clone(), is_root)) {
                continue;
            }
            if seen.len() > 1024
                || !regular_file_exists(&root.join("nia.toml"), "package manifest").ok()?
            {
                return None;
            }
            let manifest = PackageManifest::read(&root).ok()?;
            for dependency in &manifest.dependencies {
                // The resolver locks only root development dependencies.
                if dependency.scope == DependencyScope::Development && !is_root {
                    continue;
                }
                match &dependency.source {
                    DependencySource::Path(path) => {
                        let owner = manifest.package.canonical_text();
                        let entry = self.lock.package.iter().find(|entry| {
                            matches!(
                                &entry.source,
                                LockedSource::Path {
                                    owner: locked_owner,
                                    path: locked_path,
                                    ..
                                } if locked_owner == &owner && locked_path == path
                            )
                        })?;
                        pending.push((root.join(path), false));
                        reachable
                            .insert((entry.name.clone(), entry.source.reachability_identity()?));
                    }
                    DependencySource::Git {
                        url,
                        rev,
                        tag,
                        branch,
                    } => {
                        let source = canonical_git_source(url).ok()?;
                        let selector = git_lock_selector(rev, tag, branch);
                        let entry = self.lock.package.iter().find(|entry| {
                            entry.name == dependency.name
                                && entry.source.git_identity().is_some_and(
                                    |(url, locked_selector)| {
                                        url == source && locked_selector == selector
                                    },
                                )
                        })?;
                        pending.push((
                            self.cache_root
                                .join(entry.source.source_fingerprint()?.get(7..)?),
                            false,
                        ));
                        reachable.insert((
                            dependency.name.clone(),
                            format!("git\0{source}\0{selector}"),
                        ));
                    }
                    DependencySource::Registry {
                        registry, package, ..
                    } => {
                        let entry = self.lock.package.iter().find(|entry| {
                            matches!(
                                            &entry.source,
                                            LockedSource::Registry {
                                                registry: locked_registry,
                                                namespace,
                                                package: locked_package,
                                                ..
                                            } if locked_registry == registry
                            && namespace == &package.namespace
                                                && locked_package == &package.name
                                        )
                        })?;
                        pending.push((
                            self.cache_root
                                .join(entry.source.source_fingerprint()?.get(7..)?),
                            false,
                        ));
                        reachable
                            .insert((entry.name.clone(), entry.source.reachability_identity()?));
                    }
                }
            }
        }
        Some(reachable)
    }

    pub(super) fn finish(self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let mut before = self.original.clone();
        let mut after = self.lock.package.clone();
        before.sort();
        after.sort();
        if before == after {
            return Ok(());
        }
        if self.policy.locked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "nia.lock needs to be updated, but `--locked` forbids changing it",
            ));
        }
        self.lock.write_atomic(&self.lock_path)
    }
}

pub(super) fn record_registry_source(
    sources: &mut BTreeMap<RegistryPackageName, String>,
    package: &RegistryPackageName,
    registry: &str,
) -> io::Result<()> {
    if let Some(previous) = sources.get(package) {
        if previous != registry {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "registry package {}/{} is requested from both `{previous}` and `{registry}`",
                    package.namespace, package.name
                ),
            ));
        }
    } else {
        sources.insert(package.clone(), registry.to_owned());
    }
    Ok(())
}

/// One `nia.lock` entry changed by [`update_lock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockUpdate {
    pub name: String,
    pub selector: String,
    pub kind: LockUpdateKind,
    /// Selected revision or version; `None` when the entry was added.
    pub old_value: Option<String>,
    /// Selected revision or version; `None` when the entry was removed.
    pub new_value: Option<String>,
}

/// Source family reported by [`LockUpdate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockUpdateKind {
    Git,
    Registry,
}

/// Fetches the named Git and registry dependencies again, or every locked
/// dependency when `names` is empty, and rewrites `nia.lock`.
///
/// `start` is any directory inside a package or workspace. Every package that
/// shares the lock file is resolved with all dependency scopes, so updating
/// from one member refreshes entries for the whole workspace.
pub fn update_lock(start: &Path, names: &[String]) -> io::Result<Vec<LockUpdate>> {
    update_lock_inner(start, names, None)
}

#[cfg(test)]
pub(super) fn update_lock_with_registry_fetcher(
    start: &Path,
    names: &[String],
    fetch: RegistryFetch,
) -> io::Result<Vec<LockUpdate>> {
    update_lock_inner(start, names, Some(fetch))
}

pub(super) fn update_lock_inner(
    start: &Path,
    names: &[String],
    registry_fetch: Option<RegistryFetch>,
) -> io::Result<Vec<LockUpdate>> {
    let start = canonical_real_directory(start)?;
    let mut manifest_root = None;
    for directory in start.ancestors() {
        if regular_file_exists(&directory.join("nia.toml"), "package manifest")? {
            manifest_root = Some(directory);
            break;
        }
    }
    let manifest_root = manifest_root.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no nia.toml found at or above `{}`", display_path(&start)),
        )
    })?;
    let state_root = workspace_state_root(manifest_root)?;
    let layout = state_layout(&state_root);
    let transaction_lock_path = layout.state_lock();
    let transaction_lock = layout.lock_state()?;
    let lock_path = state_root.join("nia.lock");
    let (original_lock, original_bytes) = PackageLock::read_snapshot(&lock_path)?;
    let before = original_lock.package.clone();
    let updates = with_lockfile_rollback(&lock_path, original_bytes.as_deref(), || {
        let raw = read_raw_manifest(&state_root)?;
        let mut roots = Vec::new();
        if raw.workspace.is_some() {
            let workspace = WorkspaceManifest::read(&state_root)?;
            roots.extend(
                workspace
                    .member_packages()?
                    .into_iter()
                    .map(|member| (member.root, member.name)),
            );
            if raw.package.is_some() && !roots.iter().any(|(root, _)| root == &state_root) {
                roots.push((state_root.clone(), String::new()));
            }
        } else {
            roots.push((state_root.clone(), String::new()));
        }
        let registries = read_registry_endpoints(&state_root)?;
        let refresh_names = names.iter().cloned().collect::<BTreeSet<_>>();
        let graph = PackageGraph::resolve_for_update(
            roots,
            registries,
            refresh_names,
            registry_fetch.clone(),
            transaction_lock_path.clone(),
        )?;
        for name in names {
            let registry_alias = graph.dependencies.iter().any(|report| {
                report.dependency.name == *name
                    && matches!(
                        &report.dependency.source,
                        DependencySource::Registry { registry, package, .. }
                            if before.iter().any(|entry| matches!(
                                &entry.source,
                                LockedSource::Registry {
                                    registry: locked_registry,
                                    namespace,
                                    package: locked_package,
                                    ..
                                } if locked_registry == registry
                                    && namespace == &package.namespace
                                    && locked_package == &package.name
                            ))
                    )
            });
            if !before
                .iter()
                .any(|entry| &entry.name == name && entry.source.update_kind().is_some())
                && !registry_alias
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("`{name}` is not a locked Git or registry dependency"),
                ));
            }
        }
        let after = PackageLock::read(&lock_path)?.package;
        let mut updates = collect_lock_updates(&before, &after);
        if !names.is_empty() {
            let mut requested_registry_aliases = BTreeMap::new();
            for name in names {
                if let Some(dependency) = graph
                    .dependencies
                    .iter()
                    .map(|report| &report.dependency)
                    .find(|dependency| dependency.name == *name)
                    && let DependencySource::Registry {
                        registry, package, ..
                    } = &dependency.source
                {
                    requested_registry_aliases.insert(
                        format!("registry:{registry}/{}/{}", package.namespace, package.name),
                        name.clone(),
                    );
                }
            }
            for update in &mut updates {
                if update.kind == LockUpdateKind::Registry
                    && let Some(alias) = requested_registry_aliases.get(&update.selector)
                {
                    update.name = alias.clone();
                }
            }
        }
        Ok(updates)
    })?;
    drop(transaction_lock);
    Ok(updates)
}

pub(super) fn with_lockfile_rollback<T>(
    path: &Path,
    original_bytes: Option<&[u8]>,
    update: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    match update() {
        Ok(result) => Ok(result),
        Err(error) => {
            restore_lockfile_snapshot(path, original_bytes).map_err(|restore_error| {
                io::Error::new(
                    restore_error.kind(),
                    format!("{error}; additionally failed to restore nia.lock: {restore_error}"),
                )
            })?;
            Err(error)
        }
    }
}

pub(super) fn restore_lockfile_snapshot(
    path: &Path,
    original_bytes: Option<&[u8]>,
) -> io::Result<()> {
    if let Some(bytes) = original_bytes {
        return write_atomic_path(path, bytes);
    }
    let parent = open_cache_root(path.parent().unwrap_or_else(|| Path::new(".")), false)?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "package lockfile path has no name",
        )
    })?;
    match parent.remove_file(name) {
        Ok(()) => sync_open_directory(&parent),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn collect_lock_updates(
    before: &[LockedPackage],
    after: &[LockedPackage],
) -> Vec<LockUpdate> {
    let mut updates = Vec::new();
    for old in before {
        let (Some(kind), Some(selector), Some(old_value)) = (
            old.source.update_kind(),
            old.source.update_selector(),
            old.source.update_value(),
        ) else {
            continue;
        };
        let new = after.iter().find(|entry| same_locked_selector(entry, old));
        let new_value = new.and_then(|entry| entry.source.update_value());
        if new_value != Some(old_value) {
            updates.push(LockUpdate {
                name: old.name.clone(),
                selector,
                kind,
                old_value: Some(old_value.to_owned()),
                new_value: new_value.map(str::to_owned),
            });
        }
    }
    for new in after {
        let (Some(kind), Some(selector), Some(new_value)) = (
            new.source.update_kind(),
            new.source.update_selector(),
            new.source.update_value(),
        ) else {
            continue;
        };
        if !before.iter().any(|entry| same_locked_selector(entry, new)) {
            updates.push(LockUpdate {
                name: new.name.clone(),
                selector,
                kind,
                old_value: None,
                new_value: Some(new_value.to_owned()),
            });
        }
    }
    updates
        .sort_by(|left, right| (&left.name, &left.selector).cmp(&(&right.name, &right.selector)));
    updates
}

/// The `nia.lock` selector recorded for a Git dependency.
pub(super) fn git_lock_selector(
    rev: &Option<String>,
    tag: &Option<String>,
    branch: &Option<String>,
) -> String {
    if let Some(rev) = rev {
        format!("rev:{rev}")
    } else if let Some(tag) = tag {
        format!("tag:{tag}")
    } else if let Some(branch) = branch {
        format!("branch:{branch}")
    } else {
        "head".to_string()
    }
}

pub(super) fn allocate_package_staging(cache_root: &Dir) -> io::Result<String> {
    static NEXT_STAGING_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..32 {
        let sequence = NEXT_STAGING_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(".fetch-{}-{sequence}.tmp", std::process::id());
        match cache_root.create_dir(&name) {
            Ok(()) => return Ok(name),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate package staging directory",
    ))
}

pub(super) fn canonical_git_source(url: &str) -> io::Result<String> {
    let mut canonical = url.trim_end_matches('/').to_string();
    if matches!(
        canonical.split_once("://").map(|(scheme, _)| scheme),
        Some("http" | "https" | "git")
    ) && canonical
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next())
        .is_some_and(|authority| authority.contains('@'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Git credentials are not allowed in dependency URLs",
        ));
    }
    if let Some((scheme, rest)) = canonical.split_once("://") {
        canonical = format!("{}://{}", scheme.to_ascii_lowercase(), rest);
    }
    Ok(canonical)
}

pub(super) fn hex_digest(bytes: &[u8; 32]) -> String {
    let mut result = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(result, "{byte:02x}");
    }
    result
}
