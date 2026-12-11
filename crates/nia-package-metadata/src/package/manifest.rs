use super::fs_util::*;
use super::lock::*;
use super::*;

/// Step names the build derives from the manifest; an artifact cannot take one.
pub(super) const RESERVED_STEP_NAMES: [&str; 4] = ["all", "main", "library", "test"];

pub(super) fn manifest_artifacts(
    executables: Vec<RawArtifact>,
    tests: Vec<RawArtifact>,
    selection: &PackageSourceSelection,
) -> io::Result<Vec<ManifestArtifact>> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut artifacts = Vec::new();
    let mut names = BTreeSet::new();
    for (kind, table, entries) in [
        (ArtifactKind::Executable, "executable", executables),
        (ArtifactKind::Test, "test", tests),
    ] {
        for raw in entries {
            let name = raw.name;
            if !is_stable_artifact_name(&name) {
                return Err(invalid(format!(
                    "[[{table}]] name `{name}` must be letters, digits, `-`, `_`, or `.`"
                )));
            }
            nia_compat::build_names::validate_public_step_name(&name).map_err(|error| {
                invalid(format!(
                    "[[{table}]] name `{name}` cannot name its public build step: {error}"
                ))
            })?;
            if RESERVED_STEP_NAMES.contains(&name.as_str()) || name.starts_with("run-") {
                return Err(invalid(format!(
                    "[[{table}]] name `{name}` is reserved for a derived step"
                )));
            }
            if !names.insert(name.clone()) {
                return Err(invalid(format!(
                    "artifact name `{name}` is declared more than once"
                )));
            }
            let path = validate_selection_path(&raw.path)
                .map_err(|error| invalid(format!("[[{table}]] `{name}` path: {error}")))?;
            if !is_source_selected(&path, selection) {
                return Err(invalid(format!(
                    "[[{table}]] `{name}` path `{path}` must be included by source roots and not excluded"
                )));
            }
            let runtime = match raw.runtime.as_deref() {
                None | Some("freestanding") => ArtifactRuntime::Freestanding,
                Some("bare") => ArtifactRuntime::Bare,
                Some(other) => {
                    return Err(invalid(format!(
                        "[[{table}]] `{name}` runtime `{other}` must be `freestanding` or `bare`"
                    )));
                }
            };
            artifacts.push(ManifestArtifact {
                kind,
                name,
                path,
                runtime,
            });
        }
    }
    Ok(artifacts)
}

// Matches the build plan's stable node names.
pub(super) fn is_stable_artifact_name(name: &str) -> bool {
    name.len() <= 128 && nia_compat::build_names::validate_stable_name(name).is_ok()
}

pub(super) fn validate_library_entry(root: &Path, library_path: &str) -> io::Result<()> {
    let mut components = Path::new(library_path)
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .peekable();
    let mut directory = open_cache_root(root, false)?;
    while let Some(name) = components.next() {
        if components.peek().is_some() {
            let name = name.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "package library path is not UTF-8",
                )
            })?;
            directory = open_cache_directory(&directory, name, false).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "package library entry `{library_path}` must use real directories: {error}"
                    ),
                )
            })?;
            continue;
        }
        if open_source_file(&directory, name)?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("package library entry `{library_path}` must be a regular file"),
            ));
        }
    }
    Ok(())
}

pub(super) fn is_source_selected(path: &str, selection: &PackageSourceSelection) -> bool {
    let within = |prefix: &str| {
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/'))
    };
    selection
        .source_roots
        .iter()
        .any(|root| root == "." || within(root))
        && !selection.excludes.iter().any(|exclude| within(exclude))
}

pub(super) fn validate_library_selection(
    library_path: &str,
    selection: &PackageSourceSelection,
) -> io::Result<()> {
    if !is_source_selected(library_path, selection) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package library path must be included by source roots and not excluded",
        ));
    }
    Ok(())
}

impl PackageManifest {
    /// Creates the implicit manifest used when no manifest file exists.
    pub fn implicit(root_name: impl Into<String>) -> Self {
        Self {
            package: PackageId {
                namespace: "local".into(),
                name: root_name.into(),
                version: PackageVersion::parse("0.0.0").expect("static package version"),
            },
            protocol_epoch: None,
            library_path: None,
            artifacts: Vec::new(),
            source: PackageSourceSelection::default(),
            dependencies: Vec::new(),
            profiles: BuildProfiles::default(),
        }
    }

    /// Reads a bounded `nia.toml` package manifest.
    pub fn read(root: &Path) -> io::Result<Self> {
        let (raw, workspace) = read_package_manifest(root)?;
        Self::from_raw(root, raw, workspace)
    }

    /// Reads a root package manifest, using implicit metadata for build-script-only packages.
    pub fn read_or_implicit(root: &Path) -> io::Result<Self> {
        if regular_file_exists(&root.join("nia.toml"), "package manifest")? {
            Self::read(root)
        } else {
            Ok(Self::implicit(
                root.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("root"),
            ))
        }
    }

    /// Parses proposed package manifest text using the current workspace defaults.
    pub fn read_with_text(root: &Path, text: &str) -> io::Result<Self> {
        let raw = parse_raw_manifest(text)?;
        let workspace = package_manifest_workspace(root, &raw)?;
        Self::from_raw(root, raw, workspace)
    }

    /// Reads a package manifest that belongs to no workspace.
    ///
    /// Toolchain packages are shipped beside the compiler, so a workspace that
    /// happens to contain the installation must not claim them.
    pub fn read_standalone(root: &Path) -> io::Result<Self> {
        let raw = read_raw_manifest(root)?;
        if raw.workspace.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a standalone package manifest cannot declare `[workspace]`",
            ));
        }
        Self::from_raw(root, raw, None)
    }

    pub(super) fn from_raw(
        root: &Path,
        raw: RawPackageManifest,
        workspace: Option<WorkspaceManifest>,
    ) -> io::Result<Self> {
        let raw_package = raw.package.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace root does not declare a package",
            )
        })?;
        let mut manifest = Self::implicit(
            root.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("root")
                .to_ascii_lowercase(),
        );
        let version = resolve_inheritable(
            raw_package.version,
            workspace.as_ref().and_then(|ws| ws.package.version.clone()),
            "package.version",
        )?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "package.version must be declared or explicitly inherited from workspace.package",
            )
        })?;
        manifest.package = PackageId {
            namespace: resolve_inheritable(
                raw_package.namespace,
                workspace
                    .as_ref()
                    .and_then(|ws| ws.package.namespace.clone()),
                "package.namespace",
            )?
            .unwrap_or_else(|| "local".into()),
            name: raw_package.name,
            version: PackageVersion::parse(&version).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("package.version must be a valid SemVer 2.0.0 version: {error}"),
                )
            })?,
        };
        manifest.protocol_epoch = resolve_inheritable(
            raw_package.protocol_epoch,
            workspace.as_ref().and_then(|ws| ws.package.protocol_epoch),
            "package.protocol-epoch",
        )?;
        manifest.library_path = raw
            .library
            .path
            .map(|path| validate_selection_path(&path))
            .transpose()
            .map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid package library path: {error}"),
                )
            })?;
        manifest.source = PackageSourceSelection {
            source_roots: if raw.source.roots.is_empty() {
                vec![".".into()]
            } else {
                raw.source.roots
            },
            excludes: raw.source.exclude,
        };
        if let Some(library_path) = &manifest.library_path {
            validate_library_selection(library_path, &manifest.source)?;
        }
        manifest.artifacts = manifest_artifacts(raw.executables, raw.tests, &manifest.source)?;
        let mut dependencies = Vec::new();
        for (scope, declarations) in [
            (DependencyScope::Build, raw.build_dependencies),
            (DependencyScope::Runtime, raw.dependencies),
            (DependencyScope::Development, raw.dev_dependencies),
            (DependencyScope::Optional, raw.optional_dependencies),
            (DependencyScope::Lazy, raw.lazy_dependencies),
        ] {
            for (name, declaration) in declarations {
                let source = match declaration.workspace {
                    Some(true) => {
                        declaration.validate_workspace_reference(&name)?;
                        let source = workspace
                            .as_ref()
                            .and_then(|ws| ws.dependencies.get(&name))
                            .cloned()
                            .ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    format!(
                                        "dependency `{name}` inherits from `workspace.dependencies`, but that entry is not defined"
                                    ),
                                )
                            })?;
                        rebase_workspace_dependency(source, root, workspace.as_ref().unwrap())?
                    }
                    Some(false) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "dependency `workspace` must be true when specified",
                        ));
                    }
                    None => declaration.into_source(&name)?,
                };
                validate_dependency_name(&name)?;
                dependencies.push(PackageDependency {
                    name,
                    source,
                    scope,
                });
            }
        }
        if manifest.source.source_roots.len() > MAX_MANIFEST_ENTRIES
            || manifest.source.excludes.len() > MAX_MANIFEST_ENTRIES
            || dependencies.len() > MAX_MANIFEST_ENTRIES
            || manifest.artifacts.len() > MAX_MANIFEST_ENTRIES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "package manifest has too many declarations",
            ));
        }
        dependencies.sort_by(|left, right| left.name.cmp(&right.name));
        let mut names = BTreeSet::new();
        for dependency in &dependencies {
            if !names.insert(&dependency.name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "dependency names must be unique across dependency scopes",
                ));
            }
        }
        manifest.dependencies = dependencies;
        validate_package_id(&manifest.package)?;
        manifest.profiles = match &workspace {
            Some(workspace) => workspace.profiles,
            None => build_profiles(&raw.profile)?,
        };
        Ok(manifest)
    }

    /// Checks the manifest's exact compiler protocol epoch.
    pub fn validate_protocol_epoch(&self) -> io::Result<()> {
        if let Some(required) = self.protocol_epoch
            && required != PROTOCOL_EPOCH
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "package requires protocol epoch {required}, current compiler is protocol epoch {PROTOCOL_EPOCH}"
                ),
            ));
        }
        Ok(())
    }
}

impl WorkspaceManifest {
    /// Reads and validates a workspace manifest at its root directory.
    pub fn read(root: &Path) -> io::Result<Self> {
        let raw = read_raw_manifest(root)?;
        Self::from_manifest(root, raw, None)
    }

    /// Lists the workspace declared at this root, leaving the contents of
    /// member manifests to the caller that loads each package.
    pub fn declared_at(root: &Path) -> io::Result<Option<Self>> {
        let raw = read_raw_manifest(root)?;
        if raw.workspace.is_none() {
            return Ok(None);
        }
        Self::from_manifest(root, raw, Some(root)).map(Some)
    }

    fn from_manifest(
        root: &Path,
        raw: RawPackageManifest,
        member_root: Option<&Path>,
    ) -> io::Result<Self> {
        let workspace = raw.workspace.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "manifest does not declare a `[workspace]` table",
            )
        })?;
        if workspace.members.len() > MAX_MANIFEST_ENTRIES
            || workspace.exclude.len() > MAX_MANIFEST_ENTRIES
            || workspace.dependencies.len() > MAX_MANIFEST_ENTRIES
            || workspace
                .default_members
                .as_ref()
                .is_some_and(|members| members.len() > MAX_MANIFEST_ENTRIES)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace manifest has too many declarations",
            ));
        }
        let canonical_root = canonical_real_directory(root)?;
        let exclude = workspace
            .exclude
            .iter()
            .map(|path| {
                let path = normalize_workspace_path(path, "workspace exclusion")?;
                glob::Pattern::new(&path)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                Ok(path)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut members =
            expand_workspace_paths(&canonical_root, &workspace.members, "workspace member")?;
        members.retain(|member| !workspace_path_excluded(member, &exclude));
        if members.is_empty() && raw.package.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "virtual workspace must declare at least one member",
            ));
        }
        if raw.package.is_some() && workspace_path_excluded(".", &exclude) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace root package cannot be excluded",
            ));
        }
        if raw.package.is_some() && !members.iter().any(|member| member == ".") {
            members.push(".".to_owned());
            members.sort();
        }
        let mut physical_members = BTreeSet::new();
        for member in &members {
            let member_path = if member == "." {
                canonical_root.clone()
            } else {
                canonical_root.join(member)
            };
            open_cache_root(&member_path, false).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("workspace member `{member}` is not a real directory: {error}"),
                )
            })?;
            if !regular_file_exists(&member_path.join("nia.toml"), "package manifest")? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("workspace member `{member}` does not contain nia.toml"),
                ));
            }
            let physical_root = canonical_real_directory(&member_path)?;
            if !physical_root.starts_with(&canonical_root) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("workspace member `{member}` resolves outside the workspace root"),
                ));
            }
            if !physical_members.insert(physical_root.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("workspace member `{member}` aliases another member"),
                ));
            }
            if member != "." && member_root.is_none_or(|selected| selected == physical_root) {
                let mut cursor = Some(member_path.as_path());
                while let Some(directory) = cursor.filter(|path| *path != canonical_root) {
                    if regular_file_exists(&directory.join("nia.toml"), "package manifest")?
                        && read_raw_manifest(directory)?.workspace.is_some()
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("workspace member `{member}` belongs to a nested workspace"),
                        ));
                    }
                    cursor = directory.parent();
                }
            }
        }
        let default_members = workspace
            .default_members
            .map(|paths| {
                expand_workspace_paths(&canonical_root, &paths, "workspace default member")
            })
            .transpose()?;
        if let Some(defaults) = &default_members {
            if defaults.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "workspace.default-members must select at least one member",
                ));
            }
            for member in defaults {
                if !members.contains(member) && !(member == "." && raw.package.is_some()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("default workspace member `{member}` is not a member"),
                    ));
                }
            }
        }
        let package = workspace
            .package
            .map_or_else(WorkspacePackageFields::default, |package| {
                WorkspacePackageFields {
                    namespace: package.namespace,
                    version: package.version,
                    protocol_epoch: package.protocol_epoch,
                }
            });
        let mut dependencies = BTreeMap::new();
        for (name, dependency) in workspace.dependencies {
            validate_dependency_name(&name)?;
            if dependency.workspace.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("workspace dependency `{name}` cannot inherit another dependency"),
                ));
            }
            dependencies.insert(name.clone(), dependency.into_source(&name)?);
        }
        Ok(Self {
            root: canonical_root,
            members,
            default_members,
            exclude,
            package,
            dependencies,
            profiles: build_profiles(&raw.profile)?,
        })
    }

    /// Reports whether a normalized workspace-relative path is excluded by
    /// this workspace. Exclusions apply to the path and its descendants.
    pub fn is_excluded_path(&self, relative_path: &str) -> bool {
        workspace_path_excluded(relative_path, &self.exclude)
    }

    /// Reports whether a workspace-relative path is covered by a declared
    /// member pattern, even when the package has not been created yet.
    pub fn member_pattern_matches_path(&self, relative_path: &str) -> io::Result<bool> {
        let raw = read_raw_manifest(&self.root)?;
        let workspace = raw.workspace.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "manifest does not declare a `[workspace]` table",
            )
        })?;
        let relative = normalize_workspace_path(relative_path, "workspace member")?;
        workspace
            .members
            .into_iter()
            .try_fold(false, |matched, member| {
                if matched {
                    return Ok(true);
                }
                let pattern = normalize_workspace_path(&member, "workspace member")?;
                let pattern = glob::Pattern::new(&pattern)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                Ok(pattern.matches_path_with(
                    Path::new(&relative),
                    glob::MatchOptions {
                        require_literal_separator: true,
                        ..glob::MatchOptions::new()
                    },
                ))
            })
    }

    /// Finds the nearest workspace containing `package_root` as a declared member.
    pub fn discover_for_package(package_root: &Path) -> io::Result<Option<Self>> {
        let package_root = canonical_real_directory(package_root)?;
        let mut cursor = package_root.parent();
        while let Some(root) = cursor {
            let manifest_path = root.join("nia.toml");
            if regular_file_exists(&manifest_path, "package manifest")? {
                let raw = read_raw_manifest(root)?;
                if raw.workspace.is_some() {
                    let workspace = Self::from_manifest(root, raw, Some(&package_root))?;
                    let relative = package_root.strip_prefix(&workspace.root).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid workspace member path")
                    })?;
                    let relative = relative.to_string_lossy().replace('\\', "/");
                    let relative = if relative.is_empty() { "." } else { &relative };
                    if is_workspace_state_path(relative)
                        || workspace_path_excluded(relative, &workspace.exclude)
                    {
                        return Ok(None);
                    }
                    if workspace.members.iter().any(|member| member == relative) {
                        return Ok(Some(workspace));
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "package `{relative}` is under a workspace but is not listed in `workspace.members`"
                        ),
                    ));
                }
            }
            cursor = root.parent();
        }
        Ok(None)
    }

    /// Finds the nearest workspace at or above a directory.
    pub fn discover(start: &Path) -> io::Result<Option<Self>> {
        let start = if canonical_real_directory(start).is_ok() {
            start.to_path_buf()
        } else {
            let parent = start.parent().unwrap_or_else(|| Path::new("."));
            open_cache_root(parent, false)?;
            open_regular_file(start, "workspace discovery input")?;
            parent.to_path_buf()
        };
        let start = canonical_real_directory(&start)?;
        let mut cursor = Some(start.as_path());
        let mut package_root = None;
        while let Some(root) = cursor {
            let manifest = root.join("nia.toml");
            let has_manifest = regular_file_exists(&manifest, "package manifest")?;
            if has_manifest && read_raw_manifest(root)?.workspace.is_some() {
                if let Some(package_root) = package_root {
                    return Self::discover_for_package(package_root);
                }
                return Self::read(root).map(Some);
            }
            if package_root.is_none()
                && (has_manifest || regular_file_exists(&root.join("build.nia"), "build script")?)
            {
                package_root = Some(root);
            }
            cursor = root.parent();
        }
        Ok(None)
    }

    /// Loads all declared member packages and rejects ambiguous package names.
    pub fn member_packages(&self) -> io::Result<Vec<WorkspaceMember>> {
        let mut members = Vec::with_capacity(self.members.len());
        let mut names = BTreeSet::new();
        for member in &self.members {
            let root = if member == "." {
                self.root.clone()
            } else {
                self.root.join(member)
            };
            let manifest = PackageManifest::read(&root)?;
            if !names.insert(manifest.package.name.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "workspace contains more than one package named `{}`",
                        manifest.package.name
                    ),
                ));
            }
            members.push(WorkspaceMember {
                name: manifest.package.name,
                root: canonical_real_directory(&root)?,
            });
        }
        Ok(members)
    }
}

/// Every path a package's build state occupies.
///
/// All state lives under `<state root>/build/`, where the state root is the
/// workspace root for a workspace member and the package root otherwise. This
/// type is the only place those paths are spelled; `nia.lock` stays beside the
/// root `nia.toml` because it is committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildLayout {
    state_root: PathBuf,
    package_root: PathBuf,
}

/// Read-only access to path dependencies and installed, locked package sources.
pub struct InstalledDependencies {
    packages: PathBuf,
    lock: PackageLock,
}

impl InstalledDependencies {
    /// Reads the lockfile shared by this package and its workspace, if present.
    pub fn read(layout: &BuildLayout) -> io::Result<Self> {
        Ok(Self {
            packages: layout.packages_dir(),
            lock: PackageLock::read(&layout.state_root().join("nia.lock"))?,
        })
    }

    /// Finds a materialized dependency without changing package state.
    pub fn source_root(
        &self,
        owner: &Path,
        dependency: &PackageDependency,
    ) -> io::Result<Option<PathBuf>> {
        let fingerprint = match &dependency.source {
            DependencySource::Path(path) => {
                return match canonical_real_directory(&owner.join(path)) {
                    Ok(root) => Ok(Some(root)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error),
                };
            }
            DependencySource::Git {
                url,
                rev,
                tag,
                branch,
            } => {
                let url = canonical_git_source(url)?;
                let selector = git_lock_selector(rev, tag, branch);
                self.lock
                    .package
                    .iter()
                    .find_map(|entry| match &entry.source {
                        LockedSource::Git {
                            url: locked_url,
                            selector: locked_selector,
                            source_fingerprint,
                            ..
                        } if entry.name == dependency.name
                            && *locked_url == url
                            && *locked_selector == selector =>
                        {
                            Some(source_fingerprint)
                        }
                        _ => None,
                    })
            }
            DependencySource::Registry {
                registry,
                package,
                requirement,
            } => self
                .lock
                .package
                .iter()
                .find_map(|entry| match &entry.source {
                    LockedSource::Registry {
                        registry: locked_registry,
                        namespace,
                        package: name,
                        version,
                        source_fingerprint,
                        ..
                    } if locked_registry == registry
                        && namespace == &package.namespace
                        && name == &package.name
                        && PackageVersion::parse(version)
                            .is_ok_and(|version| requirement.matches(&version)) =>
                    {
                        Some(source_fingerprint)
                    }
                    _ => None,
                }),
        };
        let Some(fingerprint) = fingerprint else {
            return Ok(None);
        };
        let root = self.packages.join(&fingerprint[7..]);
        match canonical_real_directory(&root) {
            Ok(root) => Ok(Some(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl BuildLayout {
    /// Identifies the workspace member owning a generated path. Nested members
    /// have nested output directories, so the longest matching root owns it.
    pub fn for_workspace_output(workspace: &WorkspaceManifest, path: &Path) -> Option<Self> {
        workspace
            .members
            .iter()
            .map(|member| Self {
                state_root: workspace.root.clone(),
                package_root: if member == "." {
                    workspace.root.clone()
                } else {
                    workspace.root.join(member)
                },
            })
            .filter(|layout| path.starts_with(layout.out_dir()))
            .max_by_key(|layout| layout.package_root.components().count())
    }

    /// Finds the nearest package at or above `start`: the first directory with
    /// a `nia.toml` or a `build.nia`.
    pub fn discover(start: &Path) -> io::Result<Self> {
        let start = canonical_real_directory(start)?;
        for directory in start.ancestors() {
            if is_package_root(directory)? {
                return Self::for_package(directory);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "no nia.toml or build.nia found at or above `{}`",
                display_path(&start)
            ),
        ))
    }

    /// Resolves the layout of the package rooted at `package_root`, which must
    /// hold a `nia.toml` or a `build.nia`.
    pub fn for_package(package_root: &Path) -> io::Result<Self> {
        let package_root = canonical_real_directory(package_root)?;
        if !is_package_root(&package_root)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no nia.toml or build.nia in `{}`",
                    display_path(&package_root)
                ),
            ));
        }
        Ok(Self {
            state_root: workspace_state_root(&package_root)?,
            package_root,
        })
    }

    /// Root of the package itself.
    pub fn package_root(&self) -> &Path {
        &self.package_root
    }

    /// Root that owns `nia.lock` and `build/`.
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// `build/` at the state root.
    pub fn root(&self) -> PathBuf {
        self.state_root.join(BUILD_DIR)
    }

    /// This package's outputs: `build/out/`, or `build/out/<member path>/`
    /// for a workspace member.
    pub fn out_dir(&self) -> PathBuf {
        let out = self.outputs_root();
        match self.package_root.strip_prefix(&self.state_root) {
            Ok(member) if !member.as_os_str().is_empty() => out.join(member),
            _ => out,
        }
    }

    fn outputs_root(&self) -> PathBuf {
        self.root().join("out")
    }

    /// Directories managed by the build system, shared across workspace members.
    pub fn managed_directories(&self) -> [PathBuf; 5] {
        [
            self.outputs_root(),
            self.cache_dir(),
            self.tmp_dir(),
            self.packages_dir(),
            self.registry_dir(),
        ]
    }

    /// Persistent build caches, shared by every package under the state root.
    pub fn cache_dir(&self) -> PathBuf {
        self.root().join("cache")
    }

    /// Transient files of running invocations.
    pub fn tmp_dir(&self) -> PathBuf {
        self.root().join("tmp")
    }

    /// Fetched dependency package trees.
    pub fn packages_dir(&self) -> PathBuf {
        self.root().join("packages")
    }

    /// Downloaded registry indexes and archives.
    pub fn registry_dir(&self) -> PathBuf {
        self.root().join("registry")
    }

    /// Lock serializing every reader and writer of the package state.
    pub fn state_lock(&self) -> PathBuf {
        self.root().join("packages.lock")
    }

    /// Locks the package state for the lifetime of the returned guard.
    pub fn lock_state(&self) -> io::Result<PackageStateLock> {
        let file = open_package_state_lock(&self.state_lock())?;
        file.lock()?;
        Ok(PackageStateLock { _file: file })
    }
}

pub(super) fn is_package_root(directory: &Path) -> io::Result<bool> {
    Ok(
        regular_file_exists(&directory.join("nia.toml"), "package manifest")?
            || regular_file_exists(&directory.join("build.nia"), "build script")?,
    )
}

/// Layout of an already resolved state root, for state the root owns as a whole.
pub(super) fn state_layout(state_root: &Path) -> BuildLayout {
    BuildLayout {
        state_root: state_root.to_path_buf(),
        package_root: state_root.to_path_buf(),
    }
}

/// Exclusive hold on a state root's package state; released on drop.
#[derive(Debug)]
pub struct PackageStateLock {
    _file: File,
}

pub(super) fn workspace_state_root(package_root: &Path) -> io::Result<PathBuf> {
    let package_root = canonical_real_directory(package_root)?;
    if !regular_file_exists(&package_root.join("nia.toml"), "package manifest")? {
        return Ok(package_root);
    }
    let raw = read_raw_manifest(&package_root)?;
    if raw.workspace.is_some() {
        return Ok(package_root);
    }
    Ok(WorkspaceManifest::discover_for_package(&package_root)?
        .map(|workspace| workspace.root)
        .unwrap_or(package_root))
}

pub(super) fn read_package_manifest(
    root: &Path,
) -> io::Result<(RawPackageManifest, Option<WorkspaceManifest>)> {
    let raw = read_raw_manifest(root)?;
    let workspace = package_manifest_workspace(root, &raw)?;
    Ok((raw, workspace))
}

pub(super) fn package_manifest_workspace(
    root: &Path,
    raw: &RawPackageManifest,
) -> io::Result<Option<WorkspaceManifest>> {
    let workspace = if raw.workspace.is_some() {
        WorkspaceManifest::declared_at(root)?
    } else {
        WorkspaceManifest::discover_for_package(root)?
    };
    if let Some(workspace) = &workspace {
        let relative = canonical_real_directory(root)?
            .strip_prefix(&workspace.root)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "package is outside its workspace",
                )
            })?
            .to_string_lossy()
            .replace('\\', "/");
        let relative = if relative.is_empty() { "." } else { &relative };
        if relative != "."
            && (!workspace.members.iter().any(|member| member == relative)
                || workspace_path_excluded(relative, &workspace.exclude))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("package `{relative}` is not a member of workspace"),
            ));
        }
        // Registry endpoints are read only from the root that owns `nia.lock`;
        // a member table would otherwise be silently ignored.
        if relative != "." && !raw.registries.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "workspace member `{relative}` declares `[registries]`; configure registries in the workspace root nia.toml"
                ),
            ));
        }
        // Every member builds under the workspace root's profiles.
        if relative != "." && !raw.profile.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "workspace member `{relative}` declares `[profile]`; configure profiles in the workspace root nia.toml"
                ),
            ));
        }
    }
    Ok(workspace)
}

pub(super) fn read_raw_manifest(root: &Path) -> io::Result<RawPackageManifest> {
    let path = root.join("nia.toml");
    let mut contents = Vec::new();
    open_regular_file(&path, "package manifest")?
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut contents)?;
    if contents.len() > MAX_MANIFEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package manifest is too large",
        ));
    }
    let text = std::str::from_utf8(&contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    parse_raw_manifest(text)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", display_path(&path))))
}

pub(super) fn parse_raw_manifest(text: &str) -> io::Result<RawPackageManifest> {
    if text.len() > MAX_MANIFEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package manifest is too large",
        ));
    }
    toml::from_str(text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(super) fn read_registry_endpoints(
    root: &Path,
) -> io::Result<BTreeMap<String, RegistryEndpoint>> {
    let state_root = workspace_state_root(root)?;
    let raw = match read_raw_manifest(&state_root) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    raw.registries
        .into_iter()
        .map(|(name, url)| {
            RegistryEndpoint::new(name.clone(), url).map(|endpoint| (name, endpoint))
        })
        .collect()
}

pub(super) fn resolve_inheritable<T>(
    value: Option<Inheritable<T>>,
    inherited: Option<T>,
    field: &str,
) -> io::Result<Option<T>> {
    match value {
        Some(Inheritable::Value(value)) => Ok(Some(value)),
        Some(Inheritable::Workspace { workspace: true }) => inherited.map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("`{field}` inherits from workspace.package, but that field is not defined"),
            )
        }),
        Some(Inheritable::Workspace { workspace: false }) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("`{field}.workspace` must be true when specified"),
        )),
        None => Ok(None),
    }
}

pub(super) fn rebase_workspace_dependency(
    source: DependencySource,
    package_root: &Path,
    workspace: &WorkspaceManifest,
) -> io::Result<DependencySource> {
    let DependencySource::Path(path) = source else {
        return Ok(source);
    };
    let target = normalize_path(&workspace.root.join(path));
    let package_root = canonical_real_directory(package_root)?;
    let from = package_root.components().collect::<Vec<_>>();
    let to = target.components().collect::<Vec<_>>();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    let relative = relative.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "workspace dependency path is not UTF-8",
        )
    })?;
    Ok(DependencySource::Path(relative.replace('\\', "/")))
}

pub(super) fn normalize_path(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !output.pop() {
                    output.push(component.as_os_str());
                }
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

pub(super) fn normalize_workspace_path(path: &str, role: &str) -> io::Result<String> {
    let path = path.replace('\\', "/");
    let value = Path::new(&path);
    if path.is_empty()
        || value.is_absolute()
        || value.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
        || path.starts_with('\\')
        || path.as_bytes().get(1).is_some_and(|byte| *byte == b':')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid {role} path `{path}`"),
        ));
    }
    let normalized = value
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(segment) => segment.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    Ok(if normalized.is_empty() {
        ".".to_owned()
    } else {
        normalized
    })
}

pub(super) fn expand_workspace_paths(
    root: &Path,
    patterns: &[String],
    role: &str,
) -> io::Result<Vec<String>> {
    let mut matches = BTreeSet::new();
    for pattern in patterns {
        let pattern = normalize_workspace_path(pattern, role)?;
        let has_wildcard = pattern
            .bytes()
            .any(|byte| matches!(byte, b'*' | b'?' | b'['));
        let paths = if has_wildcard {
            let root_text = root.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{role} pattern is not UTF-8"),
                )
            })?;
            let root_text = if let Some(unc) = root_text.strip_prefix(r"\\?\UNC\") {
                format!("//{unc}")
            } else {
                root_text
                    .strip_prefix(r"\\?\")
                    .unwrap_or(root_text)
                    .to_owned()
            };
            let full_pattern = format!(
                "{}/{}",
                glob::Pattern::escape(&root_text.replace('\\', "/")),
                pattern
            );
            glob::glob(&full_pattern)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
                .take(MAX_MANIFEST_ENTRIES + 1)
                .map(|path| path.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)))
                .collect::<io::Result<Vec<_>>>()?
        } else if pattern == "." {
            vec![root.to_path_buf()]
        } else {
            vec![root.join(&pattern)]
        };
        if paths.len() > MAX_MANIFEST_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace pattern expands to too many paths",
            ));
        }
        let mut found = false;
        for path in paths {
            match open_cache_root(&path, false) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("{role} `{pattern}` is not a real directory: {error}"),
                    ));
                }
            }
            if !regular_file_exists(&path.join("nia.toml"), "package manifest")? {
                continue;
            }
            let canonical = canonical_real_directory(&path)?;
            let relative = canonical.strip_prefix(root).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{role} `{pattern}` resolves outside the workspace root"),
                )
            })?;
            let relative = relative.to_string_lossy().replace('\\', "/");
            let relative = if relative.is_empty() {
                ".".to_owned()
            } else {
                relative
            };
            matches.insert(relative);
            if matches.len() > MAX_MANIFEST_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "workspace has too many members",
                ));
            }
            found = true;
        }
        if !found {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{role} pattern `{pattern}` does not match a package manifest"),
            ));
        }
    }
    Ok(matches.into_iter().collect())
}

pub(super) fn workspace_path_excluded(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        glob::Pattern::new(pattern).is_ok_and(|pattern| {
            Path::new(path).ancestors().any(|ancestor| {
                pattern.matches_path_with(
                    ancestor,
                    glob::MatchOptions {
                        require_literal_separator: true,
                        ..glob::MatchOptions::new()
                    },
                )
            })
        })
    })
}

pub(super) fn is_workspace_state_path(path: &str) -> bool {
    let path = Path::new(path);
    path.starts_with(BUILD_DIR)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPackageManifest {
    #[serde(default)]
    pub(super) package: Option<RawPackageIdentity>,
    #[serde(default)]
    pub(super) workspace: Option<RawWorkspace>,
    #[serde(default)]
    source: RawPackageSource,
    #[serde(default)]
    library: RawPackageLibrary,
    #[serde(default)]
    registries: BTreeMap<String, String>,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "dev-dependencies")]
    dev_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "optional-dependencies")]
    optional_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "lazy-dependencies")]
    lazy_dependencies: BTreeMap<String, RawDependency>,
    #[serde(default, rename = "executable")]
    executables: Vec<RawArtifact>,
    #[serde(default, rename = "test")]
    tests: Vec<RawArtifact>,
    #[serde(default)]
    profile: BTreeMap<String, RawProfile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawProfile {
    #[serde(default)]
    cpu: Option<String>,
}

/// Validates the `[profile.*]` tables of one manifest.
pub(super) fn build_profiles(raw: &BTreeMap<String, RawProfile>) -> io::Result<BuildProfiles> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut profiles = BuildProfiles::default();
    for (name, profile) in raw {
        let settings = match name.as_str() {
            "debug" => &mut profiles.debug,
            "release" => &mut profiles.release,
            _ => {
                return Err(invalid(format!(
                    "unknown build profile `{name}`; profiles are `debug` and `release`"
                )));
            }
        };
        if let Some(cpu) = &profile.cpu {
            let level = nia_target::CpuLevel::parse(cpu)
                .map_err(|error| invalid(format!("profile.{name}.cpu: {error}")))?;
            // A committed manifest cannot describe the machine that happens
            // to build it.
            if level == nia_target::CpuLevel::Native {
                return Err(invalid(format!(
                    "profile.{name}.cpu: `native` describes the machine running a build, \
                     which a manifest cannot name; select it with `nia build --cpu native`"
                )));
            }
            settings.cpu = Some(level);
        }
    }
    Ok(profiles)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawArtifact {
    name: String,
    path: String,
    #[serde(default)]
    runtime: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPackageIdentity {
    name: String,
    #[serde(default)]
    namespace: Option<Inheritable<String>>,
    #[serde(default)]
    version: Option<Inheritable<String>>,
    #[serde(default, rename = "protocol-epoch")]
    protocol_epoch: Option<Inheritable<u32>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWorkspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default, rename = "default-members")]
    default_members: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    package: Option<RawWorkspacePackage>,
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWorkspacePackage {
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default, rename = "protocol-epoch")]
    protocol_epoch: Option<u32>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Inheritable<T> {
    Value(T),
    Workspace { workspace: bool },
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPackageSource {
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPackageLibrary {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDependency {
    #[serde(default)]
    workspace: Option<bool>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    git: Option<String>,
    #[serde(default)]
    registry: Option<String>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    rev: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

impl RawDependency {
    fn validate_workspace_reference(&self, name: &str) -> io::Result<()> {
        if self.path.is_some()
            || self.git.is_some()
            || self.registry.is_some()
            || self.package.is_some()
            || self.version.is_some()
            || self.rev.is_some()
            || self.tag.is_some()
            || self.branch.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "dependency `{name}` cannot combine workspace inheritance with source fields"
                ),
            ));
        }
        Ok(())
    }

    fn into_source(self, name: &str) -> io::Result<DependencySource> {
        if let Some(registry) = self.registry {
            if self.path.is_some()
                || self.git.is_some()
                || self.rev.is_some()
                || self.tag.is_some()
                || self.branch.is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("registry dependency `{name}` cannot combine sources or Git selectors"),
                ));
            }
            let package = self.package.as_deref().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("registry dependency `{name}` must declare a `namespace/name` package"),
                )
            })?;
            let (namespace, package_name) = package.split_once('/').ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("registry package for dependency `{name}` must use `namespace/name`"),
                )
            })?;
            validate_registry_package_segment(namespace, name)?;
            validate_registry_package_segment(package_name, name)?;
            if package_name.contains('/') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("registry package for dependency `{name}` must use `namespace/name`"),
                ));
            }
            let package = RegistryPackageName {
                namespace: namespace.to_owned(),
                name: package_name.to_owned(),
            };
            if registry.is_empty()
                || registry.len() > 64
                || !registry
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid registry name for dependency `{name}`"),
                ));
            }
            let requirement = self
                .version
                .as_deref()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("registry dependency `{name}` must declare a version requirement"),
                    )
                })?
                .parse::<PackageVersionRequirement>()
                .map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid version requirement for dependency `{name}`: {error}"),
                    )
                })?;
            return Ok(DependencySource::Registry {
                registry,
                package,
                requirement,
            });
        }
        if self.version.is_some() || self.package.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "dependency `{name}` may only specify `package` and `version` with `registry`"
                ),
            ));
        }
        match (self.path, self.git) {
            (Some(path), None)
                if self.rev.is_none() && self.tag.is_none() && self.branch.is_none() =>
            {
                if path.is_empty()
                    || Path::new(&path).is_absolute()
                    || path.starts_with('/')
                    || path.starts_with('\\')
                    || path.as_bytes().get(1).is_some_and(|byte| *byte == b':')
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid path source for dependency `{name}`"),
                    ));
                }
                Ok(DependencySource::Path(path))
            }
            (None, Some(url)) => {
                let selector_count = [
                    self.rev.is_some(),
                    self.tag.is_some(),
                    self.branch.is_some(),
                ]
                .into_iter()
                .filter(|selected| *selected)
                .count();
                let scp_style = url.starts_with("git@")
                    && url
                        .split_once(':')
                        .is_some_and(|(_, path)| !path.is_empty() && !path.starts_with('/'));
                if (!scp_style
                    && !matches!(
                        url.split_once(":").map(|(scheme, _)| scheme),
                        Some("https" | "http" | "ssh" | "git" | "file")
                    ))
                    || selector_count > 1
                    || (!scp_style
                        && matches!(
                            url.split_once("://").map(|(scheme, _)| scheme),
                            Some("http" | "https" | "git")
                        )
                        && url
                            .split_once("://")
                            .and_then(|(_, rest)| rest.split('/').next())
                            .is_some_and(|authority| authority.contains('@')))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid Git source for dependency `{name}`"),
                    ));
                }
                if let Some(rev) = self.rev.as_deref() {
                    validate_git_revision(rev, name)?;
                }
                if let Some(tag) = self.tag.as_deref() {
                    validate_git_ref(tag, "tag", name)?;
                }
                if let Some(branch) = self.branch.as_deref() {
                    validate_git_ref(branch, "branch", name)?;
                }
                Ok(DependencySource::Git {
                    url: if scp_style {
                        let (host, path) = url.split_once(':').expect("scp-style URL has a colon");
                        format!("ssh://{host}/{path}")
                    } else {
                        url
                    },
                    rev: self.rev,
                    tag: self.tag,
                    branch: self.branch,
                })
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("dependency `{name}` must specify exactly one of `path` or `git`"),
            )),
        }
    }
}

pub(super) fn validate_registry_package_segment(segment: &str, dependency: &str) -> io::Result<()> {
    if segment.is_empty()
        || segment.len() > 128
        || !segment
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid registry package identity for dependency `{dependency}`"),
        ));
    }
    Ok(())
}

pub(super) fn validate_git_revision(revision: &str, name: &str) -> io::Result<()> {
    if revision.len() != 40 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Git revision for dependency `{name}` must be a full hexadecimal commit"),
        ));
    }
    Ok(())
}

pub(super) fn validate_git_ref(value: &str, kind: &str, name: &str) -> io::Result<()> {
    if value.is_empty()
        || value.len() > 1024
        || value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        || value.contains(['\\', ':', '?', '*', '[', '^'])
        || value.contains("..")
        || value.contains("@{")
        || value.starts_with('/')
        || value.ends_with('/')
        || value.ends_with('.')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid Git {kind} selector for dependency `{name}`"),
        ));
    }
    Ok(())
}

pub(super) fn validate_dependency_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid dependency name",
        ));
    }
    Ok(())
}

/// Names the dependency chain (`json/regex`) that a package graph error came
/// from. The root package is reported by its caller, so its errors pass through.
pub(super) fn dependency_context(logical_root: &str, error: io::Error) -> io::Error {
    if logical_root.is_empty() {
        return error;
    }
    io::Error::new(
        error.kind(),
        format!("dependency `{logical_root}`: {error}"),
    )
}

/// Formats a canonical path for diagnostics without the Windows verbatim
/// prefix that `canonicalize` adds.
pub(super) fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}

pub(super) fn validate_package_id(package: &PackageId) -> io::Result<()> {
    if package.namespace.is_empty()
        || package.name.is_empty()
        || package.namespace.len() > 128
        || package.name.len() > 128
        || package.namespace.contains('/')
        || package.name.contains('/')
        || package.version.as_str().len() > 128
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid package identity: version {:?} must be a valid SemVer 2.0.0 version",
                package.version
            ),
        ));
    }
    Ok(())
}
