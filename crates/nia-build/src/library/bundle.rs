// SPDX-License-Identifier: GPL-3.0-or-later
//! Stage the resolved dependency graph without reopening it for resolution.
use super::{Binding, Dependency, Imports, bindings::DependencyCheck, bundled_dependency_index};
use nia_package_metadata::library::{
    ArtifactPaths, Library, NativeDependency, NativeLinkInput, query,
};
use std::{collections::BTreeMap, fs, path::Path};

pub(super) struct Bundle {
    pub(super) edges: Vec<NativeDependency>,
    inputs: BTreeMap<String, NativeLinkInput>,
}

struct Stager<'a> {
    resolved: BTreeMap<String, &'a Dependency>,
    inputs: BTreeMap<String, NativeLinkInput>,
}

impl Imports {
    /// Only native calls made by the provider belong to its bootstrap.
    /// Template-only requirements apply at client instantiation.
    pub(super) fn dependency_checks(
        &self,
        roots: &BTreeMap<String, Vec<String>>,
    ) -> Result<Vec<DependencyCheck>, String> {
        let mut checks = BTreeMap::new();
        for dependency in &self.0 {
            if dependency.binding == Binding::Plugin {
                return Err(format!(
                    "cannot publish a library with explicit plugin dependency `{}`",
                    dependency.module_name
                ));
            }
            let required = dependency.native_exports(roots);
            if required.is_empty() {
                continue;
            }
            let library = &dependency.import.library;
            let names = required.iter().map(String::as_str).collect::<Vec<_>>();
            let contract = library.requirements(&names)?;
            checks.insert(
                &dependency.module_name,
                DependencyCheck {
                    symbol: library.symbol(),
                    request: query::Query::dependency_request(library, &contract.exports)?,
                    diagnostic: query::Query::diagnostic_request(library, &contract.exports)?,
                    collector: library
                        .requires_activation()
                        .then(|| query::Query::collector_request(library))
                        .transpose()?,
                },
            );
        }
        Ok(checks.into_values().collect())
    }

    /// Bundle explicit mappings and native roots used in this compilation.
    pub(super) fn bundle_dependencies(
        &self,
        output: &Path,
        roots: &BTreeMap<String, Vec<String>>,
        library: &Library,
    ) -> Result<Bundle, String> {
        let template_calls = library.interface.template_native_library_calls();
        let mut edges = Vec::new();
        for dependency in &self.0 {
            let identity = dependency.import.library.identity();
            let mut required_exports = dependency.native_exports(roots);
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
            edges.push(NativeDependency {
                alias: dependency.module_name.clone(),
                identity,
                index_path: relative_index,
                requirements,
            });
        }
        edges.sort_by(|left, right| left.alias.cmp(&right.alias));
        library.validate_dependencies(&edges)?;
        let mut stager = Stager {
            resolved: self
                .0
                .iter()
                .map(|dep| (dep.import.library.identity(), dep))
                .collect(),
            inputs: BTreeMap::new(),
        };
        stager.stage(output, &edges)?;
        Ok(Bundle {
            edges,
            inputs: stager.inputs,
        })
    }
}

impl Bundle {
    pub(super) fn take_input(&mut self, dep: &Dependency) -> Result<NativeLinkInput, String> {
        let identity = dep.import.library.identity();
        self.inputs
            .remove(&identity)
            .ok_or_else(|| format!("missing staged native library {identity}"))
    }
}

impl<'a> Stager<'a> {
    fn dependency(&self, identity: &str) -> Result<&'a Dependency, String> {
        self.resolved
            .get(identity)
            .copied()
            .ok_or_else(|| format!("unresolved library dependency {identity}"))
    }

    fn stage(&mut self, output: &Path, edges: &[NativeDependency]) -> Result<(), String> {
        // A new parent adds one level. Promoting a template's native calls
        // also adds routes that were absent from the original import graph.
        self.preflight(edges, &mut Vec::new(), &mut 0)?;
        for edge in edges {
            let source = &self.dependency(&edge.identity)?.primary.index;
            let relative_root = Path::new(&edge.index_path)
                .parent()
                .ok_or("dependency index has no package directory")?;
            self.copy_package(&edge.identity, source, &output.join(relative_root))?;
        }
        Ok(())
    }

    fn preflight<'b>(
        &'b self,
        edges: &'b [NativeDependency],
        route: &mut Vec<&'b str>,
        visits: &mut usize,
    ) -> Result<(), String> {
        for edge in edges {
            route.push(&edge.alias);
            super::visit_dependency(visits, route.len())
                .map_err(|error| format!("{error} at `{}`", route.join(" -> ")))?;
            let children = self.dependency(&edge.identity)?.import.dependencies();
            self.preflight(children, route, visits)?;
            route.pop();
        }
        Ok(())
    }

    fn copy_package(
        &mut self,
        identity: &str,
        source_index: &Path,
        destination_root: &Path,
    ) -> Result<(), String> {
        let import = &self.dependency(identity)?.import;
        let source_root = source_index
            .parent()
            .ok_or("dependency index has no package root")?;
        let source_index_bytes = import.verified_index(source_index)?;
        import.verified_link_input(source_root).map_err(|error| {
            format!(
                "cannot package dependency {identity} at {}: {error}",
                source_index.display()
            )
        })?;
        let destination_index = destination_root.join("interface.nialib");
        if destination_index
            .try_exists()
            .map_err(|error| error.to_string())?
        {
            import.verified_index(&destination_index)?;
            import
                .verified_link_input(destination_root)
                .map_err(|error| format!("cannot reuse bundled dependency {identity}: {error}"))?;
            return Ok(());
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
            self.copy_package(&edge.identity, &child_index, &child_destination)?;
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
