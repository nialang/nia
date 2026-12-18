// SPDX-License-Identifier: GPL-3.0-or-later
//! Native library publication and source-free bindings.
use nia_compat::TemporaryDirectory;
use nia_driver::{CheckRequest, Driver, SourcePath};
use nia_linker::{
    ArchiveOptions, ExecutableForm, ExecutableLinker, Interpreter, LinkOptions,
    StaticArchiveLinkInput,
};
use nia_package_metadata::library::{
    ArtifactPaths, Import, Library, Linkage, NativeDependency, NativeLinkInput,
    library_binding_module_name,
};
use nia_target::{Os, TargetConfig};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

mod bindings;

use bindings::{bindings, provider};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Linked,
    Plugin,
}

struct Dependency {
    module_name: String,
    path: SourcePath,
    index_path: PathBuf,
    import: Import,
    binding: Binding,
    declared: bool,
    native_required: bool,
}

pub struct Imports(Vec<Dependency>);

impl Imports {
    pub fn resolve(
        map: &mut nia_driver::ModuleMap,
        plugins: Vec<(String, SourcePath)>,
        target: TargetConfig,
    ) -> Result<Self, String> {
        let mut imports = Vec::new();
        let mut aliases = BTreeMap::<String, String>::new();
        let mut identities = BTreeMap::<String, ([u8; 32], String)>::new();
        let mut identity_bindings = BTreeMap::<String, Binding>::new();
        let mut direct_identities = BTreeMap::<String, String>::new();
        let mut roots = Vec::new();

        for (name, path) in map.root_bindings_mut() {
            let index_path = PathBuf::from(path.as_str());
            if index_path.extension().is_none_or(|ext| ext != "nialib") {
                continue;
            }
            let import = Library::open(&index_path, target)
                .map_err(|error| format!("{}: {error}", index_path.display()))?;
            let identity = import.library.identity();
            if let Some(previous_module) = direct_identities.get(&identity) {
                return Err(format!(
                    "duplicate native library {identity} mapped by modules `{previous_module}` and `{name}`"
                ));
            }
            register_identity(
                &identity,
                &import,
                name,
                Binding::Linked,
                &mut identities,
                &mut identity_bindings,
            )?;
            direct_identities.insert(identity.clone(), name.to_owned());
            aliases.insert(name.to_owned(), identity.clone());
            let binding_path = SourcePath::with_identity(
                index_path.to_string_lossy(),
                format!("@nialib/{identity}/bindings.nia"),
            );
            *path = binding_path.clone();
            imports.push(Dependency {
                module_name: name.to_owned(),
                path: binding_path,
                index_path: index_path.clone(),
                import: import.clone(),
                binding: Binding::Linked,
                declared: true,
                native_required: true,
            });
            roots.push((name.to_owned(), index_path, import));
        }

        for (_, index_path, import) in &roots {
            let identity = import.library.identity();
            let binding_path = SourcePath::with_identity(
                index_path.to_string_lossy(),
                format!("@nialib/{identity}/bindings.nia"),
            );
            insert_library_binding_alias(map, &mut aliases, &identity, binding_path)?;
        }

        let expanded = direct_identities.keys().cloned().collect::<BTreeSet<_>>();
        let mut resolver = DependencyResolver {
            target,
            map,
            aliases: &mut aliases,
            identities: &mut identities,
            identity_bindings: &mut identity_bindings,
            expanded,
            imports: &mut imports,
        };
        for (root_alias, index_path, import) in roots {
            for edge in import.dependencies() {
                let child_index = bundled_dependency_index(
                    index_path
                        .parent()
                        .ok_or("library index has no package root")?,
                    &edge.index_path,
                )?;
                let child = Library::open(&child_index, target).map_err(|error| {
                    format!(
                        "dependency `{}` at {}: {error}",
                        edge.alias,
                        child_index.display()
                    )
                })?;
                validate_dependency_edge(edge, &child.library)?;
                resolver.resolve(
                    edge.alias.clone(),
                    child_index,
                    child,
                    format!("{root_alias} -> {}", edge.alias),
                    edge.requirements.is_some(),
                )?;
            }
        }

        for (name, path) in plugins {
            if map.get(&name).is_some() || aliases.contains_key(&name) {
                return Err(format!("duplicate plugin module `{name}`"));
            }
            let index_path = PathBuf::from(path.as_str());
            if index_path.extension().is_none_or(|ext| ext != "nialib") {
                return Err("--plugin requires a .nialib index".into());
            }
            let import = Library::open(&index_path, target)
                .map_err(|error| format!("{}: {error}", index_path.display()))?;
            if import.library.linkage() != Linkage::Shared {
                return Err(format!(
                    "--plugin requires a shared library: {}",
                    index_path.display()
                ));
            }
            let identity = import.library.identity();
            if let Some(previous_module) = direct_identities.get(&identity) {
                return Err(format!(
                    "duplicate native library {identity} mapped by modules `{previous_module}` and `{name}`"
                ));
            }
            register_identity(
                &identity,
                &import,
                &name,
                Binding::Plugin,
                &mut identities,
                &mut identity_bindings,
            )?;
            direct_identities.insert(identity.clone(), name.clone());
            aliases.insert(name.clone(), identity.clone());
            let binding_path = SourcePath::with_identity(
                index_path.to_string_lossy(),
                format!("@nialib/{identity}/bindings.nia"),
            );
            map.try_insert(name.clone(), binding_path.clone())?;
            insert_library_binding_alias(map, &mut aliases, &identity, binding_path.clone())?;
            imports.push(Dependency {
                module_name: name,
                path: binding_path,
                index_path,
                import,
                binding: Binding::Plugin,
                declared: true,
                native_required: true,
            });
        }

        let imports = Self(imports);
        imports.link_order()?;
        Ok(imports)
    }

    pub fn install(&self, driver: &Driver) -> Result<(), String> {
        let mut installed = BTreeSet::new();
        for dep in &self.0 {
            if !installed.insert(dep.import.library.identity()) {
                continue;
            }
            driver
                .set_source_path(
                    dep.path.clone(),
                    bindings(&dep.import.library, dep.binding)?,
                )
                .map_err(|e| format!("cannot install library bindings: {e:?}"))?;
        }
        Ok(())
    }

    /// Only installed library bindings can contribute native call roots.
    /// Discovering roots prepares codegen, so skip it for source-only programs.
    pub fn call_roots(
        &self,
        driver: &Driver,
        request: &CheckRequest,
    ) -> Result<BTreeMap<String, Vec<String>>, nia_driver::DriverError> {
        if self.0.is_empty() {
            return Ok(BTreeMap::new());
        }
        driver.imported_library_call_roots(request).result
    }

    pub fn link(
        &self,
        options: &mut LinkOptions,
        roots: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        let mut linked = BTreeSet::new();
        let mut required = self
            .0
            .iter()
            .filter(|dependency| dependency.native_required)
            .map(|dependency| dependency.import.library.identity())
            .collect::<BTreeSet<_>>();
        required.extend(
            roots
                .iter()
                .filter(|(_, exports)| !exports.is_empty())
                .map(|(identity, _)| identity.clone()),
        );
        for Dependency {
            path,
            import,
            binding,
            native_required,
            ..
        } in self.link_order()?
        {
            if *binding == Binding::Plugin {
                if import.library.target.os() == Os::Linux {
                    require_dynamic_executable(options)?;
                    for name in ["dl", "c"] {
                        let library = nia_linker::NativeLibrary::dynamic(name);
                        if !options.libraries.contains(&library) {
                            options.libraries.push(library);
                        }
                    }
                }
                continue;
            }
            if !native_required && !required.contains(&import.library.identity()) {
                continue;
            }
            if !linked.insert(import.library.identity()) {
                continue;
            }
            let root = Path::new(path.as_str())
                .parent()
                .ok_or("missing library root")?;
            let input = match import.verified_link_input(root)? {
                NativeLinkInput::Interface => continue,
                NativeLinkInput::Archive(path) => {
                    options
                        .static_archives
                        .push(archive_link_input(&import.library, path)?);
                    continue;
                }
                NativeLinkInput::Shared(path) => path,
            };
            options.raw_args.push(input.to_string_lossy().into_owned());
            match import.library.target.os() {
                Os::Linux => {
                    require_dynamic_executable(options)?;
                    if !options.rpaths.iter().any(|p| p == "$ORIGIN") {
                        options.rpaths.push("$ORIGIN".into());
                    }
                }
                Os::Macos => {
                    if !options.rpaths.iter().any(|p| p == "@loader_path") {
                        options.rpaths.push("@loader_path".into());
                    }
                }
                Os::Windows => {}
            }
        }
        Ok(())
    }

    fn link_order(&self) -> Result<Vec<&Dependency>, String> {
        let mut nodes = BTreeMap::<String, &Dependency>::new();
        for dependency in &self.0 {
            let identity = dependency.import.library.identity();
            match nodes.get(&identity) {
                Some(previous) if previous.native_required || !dependency.native_required => {}
                _ => {
                    nodes.insert(identity, dependency);
                }
            }
        }
        let mut children = BTreeMap::<String, BTreeSet<String>>::new();
        let mut parents = BTreeMap::<String, usize>::new();
        for (identity, dependency) in &nodes {
            parents.entry(identity.clone()).or_insert(0);
            if dependency.binding == Binding::Plugin {
                continue;
            }
            let edges = dependency
                .import
                .dependencies()
                .iter()
                .map(|edge| edge.identity.clone())
                .filter(|child| nodes.contains_key(child))
                .collect::<BTreeSet<_>>();
            for child in &edges {
                *parents.entry(child.clone()).or_default() += 1;
            }
            children.insert(identity.clone(), edges);
        }
        let mut ready = parents
            .iter()
            .filter_map(|(identity, count)| (*count == 0).then_some(identity.clone()))
            .collect::<BTreeSet<_>>();
        let mut ordered = Vec::with_capacity(nodes.len());
        while let Some(identity) = ready.pop_first() {
            if let Some(dependency) = nodes.get(&identity) {
                ordered.push(*dependency);
            }
            if let Some(dependencies) = children.get(&identity) {
                for child in dependencies {
                    let count = parents
                        .get_mut(child)
                        .ok_or("missing native dependency graph node")?;
                    *count -= 1;
                    if *count == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
        if ordered.len() != nodes.len() {
            return Err("cyclic native library dependency closure".into());
        }
        Ok(ordered)
    }

    /// Check persisted client contracts against the exports this source
    /// actually resolves before selecting native link inputs.
    pub fn validate_client_requirements(&self, output: &Path) -> Result<(), String> {
        for dependency in &self.0 {
            let path = requirements_path(output, &dependency.module_name);
            if !path.exists() {
                continue;
            }
            let requirements = nia_package_metadata::library::ClientRequirements::read(
                &path,
                dependency.import.library.target,
            )?;
            dependency
                .import
                .library
                .check_requirements(&requirements)
                .map_err(|error| {
                    format!(
                        "library `{}` is incompatible with the existing client requirements: {}",
                        dependency.module_name,
                        compatibility_error(&error)
                    )
                })?;
        }
        Ok(())
    }

    /// Persist the contracts used by the successfully emitted client.
    pub fn persist_client_requirements(
        &self,
        output: &Path,
        roots: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        for dependency in &self.0 {
            let identity = dependency.import.library.identity();
            let path = requirements_path(output, &dependency.module_name);
            let exports = roots
                .get(&identity)
                .into_iter()
                .flatten()
                .filter(|name| {
                    dependency
                        .import
                        .library
                        .interface
                        .exports
                        .iter()
                        .any(|export| export.name.as_str() == name.as_str())
                })
                .cloned()
                .collect::<BTreeSet<_>>();
            if exports.is_empty() {
                if path.exists() {
                    nia_package_metadata::library::ClientRequirements::remove(&path)?;
                }
                continue;
            }
            fs::create_dir_all(path.parent().ok_or("requirements path has no parent")?)
                .map_err(|error| format!("cannot create client requirements directory: {error}"))?;
            let roots = exports.iter().map(String::as_str).collect::<Vec<_>>();
            dependency
                .import
                .library
                .requirements(&roots)?
                .write(&path)?;
        }
        Ok(())
    }

    /// Copy declared source-free library inputs into a package and record the
    /// exact native roots used by the publishing compilation.
    fn bundle_declared_dependencies(
        &self,
        output: &Path,
        roots: &BTreeMap<String, Vec<String>>,
        interface: &nia_package_metadata::library::Interface,
    ) -> Result<Vec<NativeDependency>, String> {
        let template_calls = interface.template_native_library_calls();
        let mut dependencies = Vec::new();
        for dependency in self.0.iter().filter(|dependency| dependency.declared) {
            if dependency.binding == Binding::Plugin {
                return Err(format!(
                    "cannot publish a library with explicit plugin dependency `{}`",
                    dependency.module_name
                ));
            }
            let identity = dependency.import.library.identity();
            let mut required_exports = roots
                .get(&identity)
                .into_iter()
                .flatten()
                .filter(|name| {
                    dependency
                        .import
                        .library
                        .interface
                        .exports
                        .iter()
                        .any(|export| export.name == **name)
                })
                .cloned()
                .collect::<BTreeSet<_>>();
            required_exports.extend(
                template_calls
                    .iter()
                    .filter(|(called_identity, _)| called_identity == &identity)
                    .map(|(_, name)| name.clone()),
            );
            let requirements = if required_exports.is_empty() {
                None
            } else {
                let exports = required_exports
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                Some(
                    dependency
                        .import
                        .library
                        .requirements(&exports)
                        .map_err(|error| {
                            format!(
                                "cannot record requirements for `{}`: {error}",
                                dependency.module_name
                            )
                        })?,
                )
            };
            let directory = blake3::hash(identity.as_bytes()).to_hex().to_string();
            let relative_index = format!("dependencies/{directory}/interface.nialib");
            let relative_root = Path::new(&relative_index)
                .parent()
                .ok_or("dependency index path has no package directory")?;
            let source_root = dependency
                .index_path
                .parent()
                .ok_or("dependency index has no package root")?;
            let destination_root = output.join(relative_root);
            copy_library_package(
                &dependency.import,
                source_root,
                &destination_root,
                dependency.import.library.target,
                0,
            )?;
            dependencies.push(NativeDependency {
                alias: dependency.module_name.clone(),
                identity,
                index_path: relative_index,
                requirements,
            });
        }
        dependencies.sort_by(|left, right| left.alias.cmp(&right.alias));
        Ok(dependencies)
    }
}

fn register_identity(
    identity: &str,
    import: &Import,
    route: &str,
    binding: Binding,
    identities: &mut BTreeMap<String, ([u8; 32], String)>,
    identity_bindings: &mut BTreeMap<String, Binding>,
) -> Result<(), String> {
    let fingerprint = import.index_fingerprint();
    if let Some((previous_fingerprint, previous_module)) = identities.get(identity) {
        if previous_fingerprint != &fingerprint {
            return Err(format!(
                "conflicting native library {identity} is supplied through routes `{previous_module}` and `{route}`"
            ));
        }
    } else {
        identities.insert(identity.to_owned(), (fingerprint, route.to_owned()));
    }
    if let Some(previous_binding) = identity_bindings.get(identity) {
        if *previous_binding != binding {
            return Err(format!(
                "native library {identity} is mapped as both a linked dependency and a plugin"
            ));
        }
    } else {
        identity_bindings.insert(identity.to_owned(), binding);
    }
    Ok(())
}

struct DependencyResolver<'a> {
    target: TargetConfig,
    map: &'a mut nia_driver::ModuleMap,
    aliases: &'a mut BTreeMap<String, String>,
    identities: &'a mut BTreeMap<String, ([u8; 32], String)>,
    identity_bindings: &'a mut BTreeMap<String, Binding>,
    expanded: BTreeSet<String>,
    imports: &'a mut Vec<Dependency>,
}

impl DependencyResolver<'_> {
    fn resolve(
        &mut self,
        module_name: String,
        index_path: PathBuf,
        import: Import,
        route: String,
        native_required: bool,
    ) -> Result<(), String> {
        let identity = import.library.identity();
        let binding_path = SourcePath::with_identity(
            index_path.to_string_lossy(),
            format!("@nialib/{identity}/bindings.nia"),
        );
        register_identity(
            &identity,
            &import,
            &route,
            Binding::Linked,
            self.identities,
            self.identity_bindings,
        )?;
        match self.aliases.get(&module_name) {
            Some(previous_identity) if previous_identity != &identity => {
                return Err(format!(
                    "library dependency alias `{module_name}` resolves to both {previous_identity} and {identity}"
                ));
            }
            Some(_) => {
                if let Some(existing) = self.imports.iter_mut().find(|dependency| {
                    dependency.module_name == module_name
                        && dependency.import.library.identity() == identity
                }) {
                    existing.native_required |= native_required;
                }
            }
            None => {
                if self.map.get(&module_name).is_some() {
                    return Err(format!(
                        "library dependency alias `{module_name}` conflicts with an existing source module"
                    ));
                }
                self.map
                    .try_insert(module_name.clone(), binding_path.clone())?;
                self.aliases.insert(module_name.clone(), identity.clone());
                self.imports.push(Dependency {
                    module_name,
                    path: binding_path.clone(),
                    index_path: index_path.clone(),
                    import: import.clone(),
                    binding: Binding::Linked,
                    declared: false,
                    native_required,
                });
            }
        }
        insert_library_binding_alias(self.map, self.aliases, &identity, binding_path)?;
        if !self.expanded.insert(identity) {
            return Ok(());
        }
        let package_root = index_path
            .parent()
            .ok_or("dependency library index has no package root")?;
        for edge in import.dependencies() {
            let child_index = bundled_dependency_index(package_root, &edge.index_path)?;
            let child = Library::open(&child_index, self.target).map_err(|error| {
                format!(
                    "dependency `{}` at {}: {error}",
                    edge.alias,
                    child_index.display()
                )
            })?;
            validate_dependency_edge(edge, &child.library)?;
            self.resolve(
                edge.alias.clone(),
                child_index,
                child,
                format!("{route} -> {}", edge.alias),
                edge.requirements.is_some(),
            )?;
        }
        Ok(())
    }
}

fn insert_library_binding_alias(
    map: &mut nia_driver::ModuleMap,
    aliases: &mut BTreeMap<String, String>,
    identity: &str,
    path: SourcePath,
) -> Result<(), String> {
    let name = library_binding_module_name(identity);
    if let Some(previous) = aliases.get(&name) {
        if previous != identity {
            return Err(format!(
                "generated native library module `{name}` collides between {previous} and {identity}"
            ));
        }
    } else if map.get(&name).is_some() {
        return Err(format!(
            "source module `{name}` conflicts with a generated native library module"
        ));
    }
    if map.get(&name).is_none() {
        map.try_insert(name.clone(), path)?;
    }
    aliases.insert(name, identity.to_owned());
    Ok(())
}

fn validate_dependency_edge(edge: &NativeDependency, dependency: &Library) -> Result<(), String> {
    let identity = dependency.identity();
    if identity != edge.identity {
        return Err(format!(
            "dependency `{}` expected library {}, found {identity}",
            edge.alias, edge.identity
        ));
    }
    if let Some(requirements) = &edge.requirements {
        dependency
            .check_requirements(requirements)
            .map_err(|error| {
                format!(
                    "dependency `{}` ({identity}) does not satisfy its recorded requirements: {}",
                    edge.alias,
                    compatibility_error(&error)
                )
            })?;
    }
    Ok(())
}

fn bundled_dependency_index(package_root: &Path, relative_index: &str) -> Result<PathBuf, String> {
    let mut path = package_root.to_path_buf();
    let components = relative_index.split('/').collect::<Vec<_>>();
    for (position, component) in components.iter().enumerate() {
        path.push(component);
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "cannot read bundled library dependency {}: {error}",
                path.display()
            )
        })?;
        #[cfg(windows)]
        let is_reparse_point = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let is_reparse_point = false;
        if metadata.file_type().is_symlink() || is_reparse_point {
            return Err(format!(
                "bundled library dependency path contains a symbolic link: {}",
                path.display()
            ));
        }
        let final_component = position + 1 == components.len();
        if final_component && !metadata.is_file() {
            return Err(format!(
                "bundled library dependency index is not a regular file: {}",
                path.display()
            ));
        }
        if !final_component && !metadata.is_dir() {
            return Err(format!(
                "bundled library dependency component is not a directory: {}",
                path.display()
            ));
        }
    }
    Ok(path)
}

fn copy_library_package(
    import: &Import,
    source_root: &Path,
    destination_root: &Path,
    target: TargetConfig,
    depth: usize,
) -> Result<(), String> {
    if depth >= 32 {
        return Err("native library dependency closure exceeds the nesting limit".into());
    }
    let _ = import.verified_link_input(source_root).map_err(|error| {
        format!(
            "cannot package dependency {}: {error}",
            import.library.identity()
        )
    })?;
    let source_index = source_root.join("interface.nialib");
    let destination_index = destination_root.join("interface.nialib");
    let source_index_bytes = read_library_index(&source_index)?;
    if blake3::hash(&source_index_bytes).as_bytes() != &import.index_fingerprint() {
        return Err(format!(
            "library index changed while packaging dependency {}",
            import.library.identity()
        ));
    }
    if destination_index.exists() {
        let existing = read_library_index(&destination_index)?;
        if source_index_bytes == existing {
            import
                .verified_link_input(destination_root)
                .map_err(|error| {
                    format!(
                        "cannot reuse bundled dependency {}: {error}",
                        import.library.identity()
                    )
                })?;
            return Ok(());
        }
        return Err(format!(
            "conflicting bundled copies of native library {}",
            import.library.identity()
        ));
    }
    fs::create_dir_all(destination_root).map_err(|error| {
        format!(
            "cannot create bundled dependency directory {}: {error}",
            destination_root.display()
        )
    })?;
    fs::write(&destination_index, source_index_bytes).map_err(|error| {
        format!(
            "cannot write bundled library index {}: {error}",
            destination_index.display()
        )
    })?;
    match import.library.artifact_paths(source_root) {
        ArtifactPaths::Interface => {}
        ArtifactPaths::Static { archive } => {
            copy_artifact(&archive, destination_root)?;
        }
        ArtifactPaths::Shared { image, imports } => {
            copy_artifact(&image, destination_root)?;
            if let Some(imports) = imports {
                copy_artifact(&imports, destination_root)?;
            }
        }
    }
    for edge in import.dependencies() {
        let child_index = bundled_dependency_index(source_root, &edge.index_path)?;
        let child = Library::open(&child_index, target).map_err(|error| {
            format!(
                "dependency `{}` at {}: {error}",
                edge.alias,
                child_index.display()
            )
        })?;
        validate_dependency_edge(edge, &child.library)?;
        let relative_root = Path::new(&edge.index_path)
            .parent()
            .ok_or("dependency index path has no package root")?;
        let child_destination = destination_root.join(relative_root);
        copy_library_package(
            &child,
            child_index
                .parent()
                .ok_or("dependency index has no package root")?,
            &child_destination,
            target,
            depth + 1,
        )?;
    }
    import
        .verified_link_input(destination_root)
        .map_err(|error| {
            format!(
                "copied dependency {} failed artifact verification: {error}",
                import.library.identity()
            )
        })?;
    Ok(())
}

fn read_library_index(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("cannot read library index {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(nia_package_metadata::library::MAX_LIBRARY_INDEX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read library index {}: {error}", path.display()))?;
    if bytes.len() > nia_package_metadata::library::MAX_LIBRARY_INDEX_BYTES {
        return Err(format!(
            "library index exceeds size limit: {}",
            path.display()
        ));
    }
    Ok(bytes)
}

fn copy_artifact(source: &Path, destination_root: &Path) -> Result<(), String> {
    let file_name = source
        .file_name()
        .ok_or("native library artifact has no file name")?;
    fs::copy(source, destination_root.join(file_name)).map_err(|error| {
        format!(
            "cannot copy native library artifact {}: {error}",
            source.display()
        )
    })?;
    Ok(())
}

fn requirements_path(output: &Path, module_name: &str) -> PathBuf {
    let mut directory = OsString::from(output.as_os_str());
    directory.push(".requirements");
    let filename = blake3::hash(module_name.as_bytes()).to_hex();
    PathBuf::from(directory).join(format!("{filename}.nialibrq"))
}

fn compatibility_error(error: &nia_package_metadata::library::CompatibilityError) -> String {
    use nia_package_metadata::library::CompatibilityError;
    match error {
        CompatibilityError::Identity => "library identity changed".into(),
        CompatibilityError::InvalidRequirements(reason) => {
            format!("invalid client library requirements: {reason}")
        }
        CompatibilityError::InvalidProviderContract(reason) => {
            format!("invalid replacement library contract: {reason}")
        }
        CompatibilityError::MissingExport(name) => format!("missing required export `{name}`"),
        CompatibilityError::ContractChanged { name, difference } => {
            format!(
                "contract changed for required export `{name}` ({})",
                match difference {
                    nia_package_metadata::library::ContractDifference::Parameters => "parameters",
                    nia_package_metadata::library::ContractDifference::Result => "result",
                    nia_package_metadata::library::ContractDifference::Effects => "effects",
                    nia_package_metadata::library::ContractDifference::Layout => "layout",
                    nia_package_metadata::library::ContractDifference::NominalDefinitions => {
                        "nominal definitions"
                    }
                }
            )
        }
    }
}

fn require_dynamic_executable(options: &mut LinkOptions) -> Result<(), String> {
    if matches!(
        options.form,
        Some(ExecutableForm::Static | ExecutableForm::StaticPie)
    ) {
        return Err("a shared Nia library requires a dynamic executable".into());
    }
    options
        .form
        .get_or_insert(ExecutableForm::Dynamic(Interpreter::Standard));
    Ok(())
}

fn archive_link_input(library: &Library, path: PathBuf) -> Result<StaticArchiveLinkInput, String> {
    let read = || -> std::io::Result<StaticArchiveLinkInput> {
        let mut file = fs::File::open(&path)?;
        let length = file.metadata()?.len();
        StaticArchiveLinkInput::from_reader(
            library.identity(),
            &library.interface.name,
            path.clone(),
            &mut file,
            length,
        )
    };
    read().map_err(|error| format!("cannot read library archive {}: {error}", path.display()))
}

pub fn publish(
    driver: &Driver,
    request: CheckRequest,
    imports: &Imports,
    declaration: &Path,
    destination: &Path,
) -> Result<(), String> {
    let target = driver.config().artifact_target;
    let roots = imports
        .call_roots(driver, &request)
        .map_err(|error| nia_driver::render_driver_error(&error, None, None))?;
    let library = Library::declaration(declaration, target, |selection| {
        driver.library_interface(&request, selection)
    })?;
    let root = std::path::absolute(destination).map_err(|e| e.to_string())?;
    if root.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("library output {} already exists", root.display()));
    }
    let parent = root.parent().ok_or("missing library output parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let stage = create_library_stage(parent)?;
    let output = stage.join("package");
    fs::create_dir(&output).map_err(|e| e.to_string())?;
    if library.linkage() != Linkage::Interface {
        publish_native(driver, request, &library, &stage, &output)?;
    }
    if imports
        .0
        .iter()
        .filter(|dependency| dependency.declared)
        .any(|dependency| dependency.import.library.identity() == library.identity())
    {
        return Err(format!(
            "library `{}` cannot depend on its own identity",
            library.identity()
        ));
    }
    let dependencies = imports.bundle_declared_dependencies(&output, &roots, &library.interface)?;
    library.seal_with_dependencies(&output, dependencies)?;
    fs::rename(output, root).map_err(|e| format!("cannot publish library: {e}"))
}

fn create_library_stage(parent: &Path) -> Result<TemporaryDirectory, String> {
    TemporaryDirectory::create_in(parent, ".nia-library")
        .map_err(|error| format!("cannot stage library under {}: {error}", parent.display()))
}

fn publish_native(
    driver: &Driver,
    mut request: CheckRequest,
    library: &Library,
    stage: &Path,
    output: &Path,
) -> Result<(), String> {
    request
        .module_map
        .try_insert("niaProvider", request.entry_path.clone())?;
    request.entry_path = SourcePath::with_identity(
        stage.join("query.nia").to_string_lossy(),
        format!("@nialib/{}/query.nia", library.identity()),
    );
    driver
        .set_source_path(request.entry_path.clone(), provider(library)?)
        .map_err(|e| format!("cannot install library query: {e:?}"))?;
    let request = nia_driver::EmitObjectRequest::new(request);
    let render = |error| nia_driver::render_driver_error(&error, None, None);
    match library.artifact_paths(output) {
        ArtifactPaths::Interface => unreachable!(),
        ArtifactPaths::Static { archive } => {
            let objects = driver
                .emit_native_library_objects(request, &library.symbol())
                .result
                .map_err(render)?;
            driver
                .archive_static_library_from_objects(&objects, archive, ArchiveOptions::default())
                .result
                .map_err(render)?;
        }
        ArtifactPaths::Shared { image, .. } => {
            let objects = driver.emit_native_objects(request).result.map_err(render)?;
            link_shared(driver, &objects, library, stage, &image)?;
        }
    }
    Ok(())
}

fn link_shared(
    driver: &Driver,
    objects: &nia_driver::ObjectArtifact,
    library: &Library,
    stage: &Path,
    image: &Path,
) -> Result<(), String> {
    let written = driver
        .write_native_objects(objects, &stage.join("objects"))
        .result
        .map_err(|e| format!("cannot write objects: {e:?}"))?;
    let mut linker = ExecutableLinker::default();
    if let Some(path) = driver.config().toolchain.bundled_lld() {
        linker = linker.with_bundled_program(path.to_string_lossy());
    }
    let target = library.target;
    let symbol = library.symbol();
    let map = image.with_extension("map");
    if target.os() == Os::Linux {
        fs::write(&map, format!("{{ global: {symbol}; local: *; }};\n"))
            .map_err(|e| e.to_string())?;
    }
    let invocation = linker
        .shared_invocation(target, image, &symbol, &written.link_inputs)
        .map_err(|e| e.to_string())?;
    let result = Command::new(&invocation.program)
        .args(invocation.args)
        .output()
        .map_err(|e| format!("{}: {e}", invocation.program))?;
    if !result.status.success() {
        return Err(format!(
            "shared link failed ({}): {}{}",
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    if target.os() == Os::Linux {
        fs::remove_file(map).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::create_library_stage;

    #[test]
    fn concurrent_library_stages_have_independent_owned_roots() {
        let root = nia_test_support::test_dir("nia-library-stage-ownership");
        let first = create_library_stage(&root).expect("create first stage");
        let second = create_library_stage(&root).expect("create second stage");
        assert_ne!(first.path(), second.path());
        let first_path = first.path().to_path_buf();
        let second_path = second.path().to_path_buf();
        assert!(first_path.is_dir());
        assert!(second_path.is_dir());

        drop(first);
        assert!(!first_path.exists());
        assert!(second_path.is_dir());
        drop(second);
        assert!(!second_path.exists());
    }
}
