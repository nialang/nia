// SPDX-License-Identifier: GPL-3.0-or-later
//! Stage the resolved dependency graph without reopening it for resolution.
use super::{Binding, Dependency, Imports, bindings::DependencyCheck, bundled_dependency_index};
use nia_package_metadata::library::{
    ArtifactPaths, Import, Interface, NativeDependency, NativeLinkInput, query,
};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

pub(super) struct Bundle<'a> {
    pub(super) edges: Vec<NativeDependency>,
    pub(super) checks: Vec<DependencyCheck>,
    resolved: BTreeMap<String, &'a Import>,
    inputs: BTreeMap<String, NativeLinkInput>,
}

impl Imports {
    /// Bundle explicit mappings and native roots used in this compilation.
    pub(super) fn bundle_dependencies(
        &self,
        output: &Path,
        roots: &BTreeMap<String, Vec<String>>,
        interface: &Interface,
    ) -> Result<Bundle<'_>, String> {
        let template_calls = interface.template_native_library_calls();
        let mut bundle = Bundle {
            edges: Vec::new(),
            checks: Vec::new(),
            resolved: self
                .0
                .iter()
                .map(|dep| (dep.import.library.identity(), dep.import.as_ref()))
                .collect(),
            inputs: BTreeMap::new(),
        };
        for dependency in &self.0 {
            if dependency.binding == Binding::Plugin {
                return Err(format!(
                    "cannot publish a library with explicit plugin dependency `{}`",
                    dependency.module_name
                ));
            }
            let identity = dependency.import.library.identity();
            let mut required_exports = dependency.native_exports(roots);
            // Only calls made by this provider belong in its bootstrap.
            // Template-only requirements apply at client instantiation.
            if !required_exports.is_empty() {
                let library = &dependency.import.library;
                let names = required_exports
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                let contract = library.requirements(&names)?;
                bundle.checks.push(DependencyCheck {
                    symbol: library.symbol(),
                    request: query::Query::dependency_request(library, &contract.exports)?,
                });
            }
            required_exports.extend(
                template_calls
                    .iter()
                    .filter(|(called_identity, _)| called_identity == &identity)
                    .map(|(_, name)| name.clone()),
            );
            // Instantiating an imported template can call a library that
            // was only mapped by the template provider. The new object now
            // references it directly, even if the provider has no image.
            if !dependency.declared && required_exports.is_empty() {
                continue;
            }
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
                .primary
                .index
                .parent()
                .ok_or("dependency index has no package root")?;
            let destination_root = output.join(relative_root);
            bundle.copy_package(&identity, source_root, &destination_root, 0)?;
            bundle.edges.push(NativeDependency {
                alias: dependency.module_name.clone(),
                identity,
                index_path: relative_index,
                requirements,
            });
        }
        bundle
            .edges
            .sort_by(|left, right| left.alias.cmp(&right.alias));
        Ok(bundle)
    }
}

impl Bundle<'_> {
    pub(super) fn take_input(&mut self, dep: &Dependency) -> Result<NativeLinkInput, String> {
        let identity = dep.import.library.identity();
        self.inputs
            .remove(&identity)
            .ok_or_else(|| format!("missing staged native library {identity}"))
    }

    fn copy_package(
        &mut self,
        identity: &str,
        source_root: &Path,
        destination_root: &Path,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= query::MAX_DEPENDENCY_DEPTH {
            return Err("native library dependency closure exceeds the nesting limit".into());
        }
        let import = *self
            .resolved
            .get(identity)
            .ok_or_else(|| format!("unresolved library dependency {identity}"))?;
        import.verified_link_input(source_root).map_err(|error| {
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
            let relative_root = Path::new(&edge.index_path)
                .parent()
                .ok_or("dependency index path has no package root")?;
            let child_destination = destination_root.join(relative_root);
            self.copy_package(
                &edge.identity,
                child_index
                    .parent()
                    .ok_or("dependency index has no package root")?,
                &child_destination,
                depth + 1,
            )?;
        }
        let input = import
            .verified_link_input(destination_root)
            .map_err(|error| {
                format!(
                    "copied dependency {} failed artifact verification: {error}",
                    import.library.identity()
                )
            })?;
        self.inputs.entry(identity.to_owned()).or_insert(input);
        Ok(())
    }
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
