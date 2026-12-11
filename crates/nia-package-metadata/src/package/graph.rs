use super::fs_util::*;
use super::lock::*;
use super::manifest::*;
use super::*;

impl PackageGraph {
    /// Discovers the root package and its dependency graph.
    pub fn resolve(root: &Path) -> io::Result<Self> {
        Self::resolve_with_policy(root, LockPolicy::default())
    }

    /// Discovers a package graph, changing `nia.lock` only as `policy` allows.
    pub fn resolve_with_policy(root: &Path, policy: LockPolicy) -> io::Result<Self> {
        let registries = read_registry_endpoints(root)?;
        Self::resolve_with_policy_and_registries(root, policy, registries)
    }

    /// Resolves a package graph with explicit registry endpoint configuration.
    pub fn resolve_with_policy_and_registries(
        root: &Path,
        policy: LockPolicy,
        registries: BTreeMap<String, RegistryEndpoint>,
    ) -> io::Result<Self> {
        Self::resolve_with_registry_overrides(
            root,
            policy,
            RegistryResolution {
                registries,
                overrides: BTreeMap::new(),
                refresh_names: None,
                fetch: None,
                transaction_lock: None,
                attempt: 0,
                manifest_edits: None,
            },
        )
    }

    /// Checks proposed dependency edits against the installed package graph.
    ///
    /// Keys are package directories. Workspace membership and inherited
    /// defaults come from the current workspace. This operation only reads
    /// installed dependencies and never publishes package state.
    pub fn verify_installed_manifest_edits(
        root: &Path,
        edits: &BTreeMap<PathBuf, String>,
    ) -> io::Result<()> {
        let edits = edits
            .iter()
            .map(|(root, text)| Ok((canonical_real_directory(root)?, text.clone())))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        Self::resolve_with_registry_overrides(
            root,
            LockPolicy::default(),
            RegistryResolution {
                registries: BTreeMap::new(),
                overrides: BTreeMap::new(),
                refresh_names: None,
                fetch: None,
                transaction_lock: None,
                attempt: 0,
                manifest_edits: Some(&edits),
            },
        )
        .map(drop)
    }

    /// Resolves one graph containing every selected workspace member.
    ///
    /// This intersects registry constraints across member roots before a
    /// caller starts work for any individual member.
    pub fn resolve_members_with_policy(
        members: &[WorkspaceMember],
        policy: LockPolicy,
    ) -> io::Result<Self> {
        let Some(first) = members.first() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "package graph requires at least one workspace member",
            ));
        };
        let roots = members
            .iter()
            .map(|member| (member.root.clone(), member.name.clone()))
            .collect();
        let state_root = workspace_state_root(&first.root)?;
        for member in members.iter().skip(1) {
            if workspace_state_root(&member.root)? != state_root {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workspace members do not share a package state root",
                ));
            }
        }
        let declared_members = WorkspaceManifest::read(&state_root)?.member_packages()?;
        for member in members {
            let root = canonical_real_directory(&member.root)?;
            if !declared_members
                .iter()
                .any(|declared| declared.name == member.name && declared.root == root)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "package `{}` is not a member of this workspace",
                        member.name
                    ),
                ));
            }
        }
        let registries = read_registry_endpoints(&first.root)?;
        Self::resolve_roots_with_registry_overrides(
            roots,
            policy,
            RegistryResolution {
                registries,
                overrides: BTreeMap::new(),
                refresh_names: None,
                fetch: None,
                transaction_lock: None,
                attempt: 0,
                manifest_edits: None,
            },
        )
    }

    pub(super) fn resolve_for_update(
        roots: Vec<(PathBuf, String)>,
        registries: BTreeMap<String, RegistryEndpoint>,
        refresh_names: BTreeSet<String>,
        registry_fetch: Option<RegistryFetch>,
        transaction_lock: PathBuf,
    ) -> io::Result<Self> {
        Self::resolve_roots_with_registry_overrides(
            roots,
            LockPolicy::default(),
            RegistryResolution {
                registries,
                overrides: BTreeMap::new(),
                refresh_names: Some(refresh_names),
                fetch: registry_fetch,
                transaction_lock: Some(transaction_lock),
                attempt: 0,
                manifest_edits: None,
            },
        )
    }

    fn resolve_with_registry_overrides(
        root: &Path,
        policy: LockPolicy,
        resolution: RegistryResolution<'_>,
    ) -> io::Result<Self> {
        Self::resolve_roots_with_registry_overrides(
            vec![(root.to_path_buf(), String::new())],
            policy,
            resolution,
        )
    }

    fn resolve_roots_with_registry_overrides(
        roots: Vec<(PathBuf, String)>,
        policy: LockPolicy,
        resolution: RegistryResolution<'_>,
    ) -> io::Result<Self> {
        let root = roots
            .first()
            .map(|(root, _)| root.as_path())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "package graph requires at least one root",
                )
            })?;
        let manifest_edits = resolution.manifest_edits;
        let installed = manifest_edits
            .map(|_| InstalledDependencies::read(&BuildLayout::for_package(root)?))
            .transpose()?;
        let mut fetcher = if installed.is_none() {
            Some(PackageFetcher::for_root_with_registries(
                root,
                policy,
                resolution.registries.clone(),
                resolution.overrides,
                resolution.refresh_names.clone(),
                resolution.fetch.clone(),
                resolution.transaction_lock.clone(),
            )?)
        } else {
            None
        };
        let mut nodes = Vec::new();
        let mut pending = roots
            .iter()
            .map(|(root, logical_root)| {
                (
                    root.clone(),
                    logical_root.clone(),
                    true,
                    Vec::new(),
                    Vec::new(),
                )
            })
            .collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        let mut edges = Vec::new();
        while let Some((current, logical_root, is_root, ancestors, chain)) = pending.pop() {
            open_cache_root(&current, false)
                .map_err(|error| dependency_context(&logical_root, error))?;
            let canonical = canonical_real_directory(&current)?;
            if ancestors.iter().any(|ancestor| ancestor == &canonical) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("package dependency cycle at `{}`", display_path(&canonical)),
                ));
            }
            if !seen.insert((canonical.clone(), logical_root.clone())) {
                continue;
            }
            if !is_root && !regular_file_exists(&canonical.join("nia.toml"), "package manifest")? {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "dependency `{logical_root}` at `{}` does not contain nia.toml",
                        display_path(&canonical)
                    ),
                ));
            }
            let in_node = |error| dependency_context(&logical_root, error);
            let manifest = match manifest_edits.and_then(|edits| edits.get(&canonical)) {
                Some(text) => PackageManifest::read_with_text(&canonical, text),
                None if is_root => PackageManifest::read_or_implicit(&canonical),
                None => PackageManifest::read(&canonical),
            }
            .map_err(in_node)?;
            manifest.validate_protocol_epoch().map_err(in_node)?;
            if let Some(library_path) = &manifest.library_path {
                validate_library_entry(&canonical, library_path).map_err(in_node)?;
            }
            if is_root {
                for artifact in &manifest.artifacts {
                    validate_library_entry(&canonical, &artifact.path).map_err(in_node)?;
                }
            }
            let source_fingerprint = if installed.is_some() {
                [0; 32]
            } else {
                package_source_identity_with_selection(
                    &canonical,
                    manifest.package.clone(),
                    &manifest.source,
                )
                .map_err(in_node)?
                .source_fingerprint
            };
            let package_chain = if chain.is_empty() {
                vec![manifest.package.canonical_text()]
            } else {
                chain
            };
            for dependency in &manifest.dependencies {
                let child_root = if logical_root.is_empty() {
                    dependency.name.clone()
                } else {
                    format!("{logical_root}/{}", dependency.name)
                };
                // Development dependencies serve a package's own tests, and only
                // a root package's tests are ever built.
                if dependency.scope == DependencyScope::Development && !is_root {
                    let source_root = match &dependency.source {
                        DependencySource::Path(path) => {
                            canonical_real_directory(&canonical.join(path)).ok()
                        }
                        DependencySource::Git { .. } | DependencySource::Registry { .. } => None,
                    };
                    edges.push((
                        logical_root.clone(),
                        dependency.clone(),
                        child_root,
                        None,
                        source_root,
                    ));
                    continue;
                }
                let mut dependency_chain = package_chain.clone();
                dependency_chain.push(dependency.name.clone());
                let path = match (&installed, &mut fetcher) {
                    (Some(installed), _) => {
                        installed
                            .source_root(&canonical, dependency)
                            .and_then(|source| {
                                source.ok_or_else(|| {
                                    io::Error::new(
                                        io::ErrorKind::NotFound,
                                        "dependency is not installed",
                                    )
                                })
                            })
                    }
                    (_, Some(fetcher)) => fetcher.resolve(
                        &canonical,
                        &manifest.package,
                        dependency,
                        &dependency_chain,
                    ),
                    _ => unreachable!("one package source resolver is required"),
                }
                .and_then(|path| {
                    canonical_real_directory(&path).map_err(|error| {
                        io::Error::new(error.kind(), format!("`{}`: {error}", display_path(&path)))
                    })
                })
                .map_err(|error| dependency_context(&child_root, error))?;
                edges.push((
                    logical_root.clone(),
                    dependency.clone(),
                    child_root.clone(),
                    Some(path.clone()),
                    Some(path.clone()),
                ));
                let mut next_ancestors = ancestors.clone();
                next_ancestors.push(canonical.clone());
                pending.push((path, child_root, false, next_ancestors, dependency_chain));
            }
            nodes.push(PackageGraphNode {
                manifest,
                root: logical_root,
                source_fingerprint,
            });
            if nodes.len() > 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "package graph is too large",
                ));
            }
        }
        nodes.sort_by(|left, right| left.root.cmp(&right.root));
        let mut dependencies = edges
            .into_iter()
            .map(
                |(owner_root, dependency, target_root, target, source_root)| {
                    PackageDependencyReport {
                        owner_root,
                        dependency,
                        resolved_root: target.map(|_| target_root),
                        source_root,
                    }
                },
            )
            .collect::<Vec<_>>();
        dependencies.sort_by(|left, right| {
            (&left.owner_root, &left.dependency.name)
                .cmp(&(&right.owner_root, &right.dependency.name))
        });
        if let Some(mut fetcher) = fetcher {
            if let Some((package, selected)) = fetcher.registry_restart.take() {
                if resolution.attempt >= 64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "registry dependency resolution did not converge for {}/{}",
                            package.namespace, package.name
                        ),
                    ));
                }
                let mut next_fetcher = fetcher;
                next_fetcher.state_lock.take();
                let mut overrides = std::mem::take(&mut next_fetcher.registry_overrides);
                overrides.insert(package, selected);
                drop(next_fetcher);
                return Self::resolve_roots_with_registry_overrides(
                    roots,
                    policy,
                    RegistryResolution {
                        overrides,
                        attempt: resolution.attempt + 1,
                        ..resolution
                    },
                );
            }
            fetcher.prune_unreachable()?;
            fetcher.finish()?;
        }
        Ok(Self {
            nodes,
            dependencies,
        })
    }

    /// Returns the canonical identity of the resolved nodes and selection policy.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut encoded = Vec::new();
        encoded.extend_from_slice(PACKAGE_GRAPH_DOMAIN.as_str().as_bytes());
        encoded.extend_from_slice(b"\0\x01");
        for node in &self.nodes {
            write_fingerprint_field(&mut encoded, node.root.as_bytes());
            write_fingerprint_field(
                &mut encoded,
                node.manifest.package.canonical_text().as_bytes(),
            );
            match node.manifest.protocol_epoch {
                Some(epoch) => {
                    encoded.push(1);
                    encoded.extend_from_slice(&epoch.to_le_bytes());
                }
                None => encoded.push(0),
            }
            match &node.manifest.library_path {
                Some(path) => {
                    encoded.push(1);
                    write_fingerprint_field(&mut encoded, path.as_bytes());
                }
                None => encoded.push(0),
            }
            encoded
                .extend_from_slice(&(node.manifest.source.source_roots.len() as u64).to_le_bytes());
            for root in &node.manifest.source.source_roots {
                write_fingerprint_field(&mut encoded, root.as_bytes());
            }
            encoded.extend_from_slice(&(node.manifest.source.excludes.len() as u64).to_le_bytes());
            for exclude in &node.manifest.source.excludes {
                write_fingerprint_field(&mut encoded, exclude.as_bytes());
            }
            encoded.extend_from_slice(&node.source_fingerprint);
            encoded.extend_from_slice(&(node.manifest.dependencies.len() as u64).to_le_bytes());
            for dependency in &node.manifest.dependencies {
                write_fingerprint_field(&mut encoded, dependency.name.as_bytes());
                match &dependency.source {
                    DependencySource::Path(path) => {
                        encoded.push(0);
                        write_fingerprint_field(&mut encoded, path.as_bytes());
                    }
                    DependencySource::Git {
                        url,
                        rev,
                        tag,
                        branch,
                    } => {
                        encoded.push(1);
                        write_fingerprint_field(&mut encoded, url.as_bytes());
                        for reference in [rev, tag, branch] {
                            if let Some(reference) = reference {
                                encoded.push(1);
                                write_fingerprint_field(&mut encoded, reference.as_bytes());
                            } else {
                                encoded.push(0);
                            }
                        }
                    }
                    DependencySource::Registry {
                        registry,
                        package,
                        requirement,
                    } => {
                        encoded.push(2);
                        write_fingerprint_field(&mut encoded, registry.as_bytes());
                        write_fingerprint_field(&mut encoded, package.namespace.as_bytes());
                        write_fingerprint_field(&mut encoded, package.name.as_bytes());
                        write_fingerprint_field(&mut encoded, requirement.to_string().as_bytes());
                    }
                }
                encoded.push(match dependency.scope {
                    DependencyScope::Build => 0,
                    DependencyScope::Runtime => 1,
                    DependencyScope::Development => 2,
                    DependencyScope::Optional => 3,
                    DependencyScope::Lazy => 4,
                });
            }
        }
        *blake3::hash(&encoded).as_bytes()
    }

    /// Returns the resolver's actual dependency selection decisions.
    pub fn report(&self) -> PackageGraphReport {
        PackageGraphReport {
            resolved: self.nodes.clone(),
            declared: self.dependencies.clone(),
        }
    }
}

pub(super) fn write_fingerprint_field(encoded: &mut Vec<u8>, value: &[u8]) {
    encoded.extend_from_slice(&(value.len() as u64).to_le_bytes());
    encoded.extend_from_slice(value);
}
