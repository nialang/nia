// SPDX-License-Identifier: GPL-3.0-or-later
//! Compiler entry points from the last configured build plan.

use super::*;
use nia_build::compiler_inputs::{
    ModuleImportError, PlanCompilation, PlanDependencyScopes, PlanDirectories, add_module_imports,
};
use nia_build_plan::{LogicalPathRoot, PlanPackageSource};

impl Package {
    pub(crate) fn configured_requests(
        &self,
        toolchain: &nia_toolchain::ToolchainLayout,
    ) -> Result<Vec<EditorRequest>, String> {
        self.planned_requests
            .get_or_init(|| self.read_configured_requests(toolchain, &BTreeMap::new()))
            .clone()
    }

    pub(super) fn read_configured_requests(
        &self,
        toolchain: &nia_toolchain::ToolchainLayout,
        edits: &BTreeMap<PathBuf, String>,
    ) -> Result<Vec<EditorRequest>, String> {
        let Some((plan, configuration)) = self.plan.as_deref() else {
            if let Some(message) = self.configuration_message() {
                return Err(message);
            }
            return Ok(Vec::new());
        };
        let installed =
            InstalledDependencies::read(&self.layout).map_err(|error| error.to_string())?;
        let root = self.layout.package_root();
        let manifest = self.manifest_with_edits(root, edits)?;
        let mut package_roots = HashMap::new();
        for package in plan.packages() {
            let path = match &package.source {
                PlanPackageSource::Local(path) => root.join(path),
                PlanPackageSource::Dependency(alias) => {
                    let dependency = manifest
                        .dependencies
                        .iter()
                        .find(|dependency| &dependency.name == alias)
                        .ok_or_else(|| format!("Build plan uses unknown dependency `{alias}`"))?;
                    installed
                        .source_root(root, dependency)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| format!("Build plan dependency `{alias}` is unavailable"))?
                }
            };
            package_roots.insert(&package.key, path);
        }
        let dependency_scopes = self
            .plan_dependency_scopes(plan, &installed, manifest, edits)
            .classify(plan, |package| package_roots.get(&package.key).cloned());
        let output = self.layout.out_dir();
        let cache = self.layout.cache_dir();
        let directories = PlanDirectories {
            build: &output,
            cache: &cache,
            toolchain: toolchain.resource_root(),
        };
        let package_root: &nia_build::compiler_inputs::PackageRoot<'_> =
            &|key| package_roots.get(key).cloned();
        let preferred_action = plan
            .selected_step()
            .or_else(|| plan.default_step())
            .and_then(|key| plan.steps().iter().find(|step| &step.key == key))
            .map(|step| &step.action);
        let selected_actions: BTreeSet<_> = plan
            .selected_step_indices()
            .into_iter()
            .map(|index| &plan.steps()[index].action)
            .collect();
        let mut contexts = Vec::new();
        for action in plan.actions() {
            let Some(input) = PlanCompilation::for_action(plan, action) else {
                continue;
            };
            let context = CompilerContext::for_action(plan, &input, *configuration);
            contexts.push((
                Some(&action.key) != preferred_action,
                !selected_actions.contains(&action.key),
                context,
                input,
            ));
        }
        contexts.sort_by_key(|(secondary, outside_selection, context, _)| {
            (
                *secondary,
                *outside_selection,
                &context.target != plan.artifact_target(),
                context.mode,
            )
        });
        let mut seen = BTreeSet::new();
        let mut requests = Vec::new();
        for (_, _, context, input) in contexts {
            if !seen.insert((&input.module.key, context)) {
                continue;
            }
            let mode = context.mode;
            let module = input.module;
            let entry = directories
                .resolve(plan, &module.root_source, package_root)
                .map_err(|error| format!("Could not resolve compiler entry: {error:?}"))?;
            let manifest_context = if mode == nia_build_plan::CompilationMode::Test {
                Context::Test
            } else {
                Context::Executable
            };
            let (mut modules, packages) =
                self.module_map_with_manifests(manifest_context, edits)?;
            let directory = match module.root_source.root() {
                LogicalPathRoot::Package(package) => &package_roots[package],
                LogicalPathRoot::Build => &output,
                _ => entry.parent().unwrap_or(&output),
            };
            let scope = SourceIdentity::new(normalized(directory));
            modules.add_scope(&scope);
            let entry = SourcePath::new(normalized(&entry));
            add_module_imports(
                &mut modules,
                &entry,
                module,
                &dependency_scopes,
                mode,
                |path| {
                    directories
                        .resolve(plan, path, package_root)
                        .map(|path| SourcePath::new(normalized(&path)))
                },
            )
            .map_err(|error| match error {
                ModuleImportError::Source { name, error } => {
                    format!("Could not resolve import `{name}`: {error:?}")
                }
                ModuleImportError::Binding { name, reason } => {
                    format!("Could not bind import `{name}`: {reason}")
                }
            })?;
            requests.push(EditorRequest {
                check: input
                    .check_request(entry)
                    .with_profile(context.profile)
                    .with_module_map(modules)
                    .with_source_packages(packages),
                context,
                origin: RequestOrigin::Configured {
                    owner: self.source_root(),
                    module: module.key.clone(),
                },
            });
        }
        Ok(requests)
    }

    fn plan_dependency_scopes(
        &self,
        plan: &BuildPlan,
        installed: &InstalledDependencies,
        manifest: PackageManifest,
        edits: &BTreeMap<PathBuf, String>,
    ) -> PlanDependencyScopes {
        let mut scopes = PlanDependencyScopes::default();
        let needs_directories = plan.packages().iter().any(|package| {
            &package.key != plan.root_package()
                && matches!(package.source, PlanPackageSource::Local(_))
        });
        let root = self.layout.package_root();
        let mut pending = vec![(root.to_path_buf(), manifest)];
        let mut seen = BTreeSet::from([root.to_path_buf()]);
        while let Some((owner, manifest)) = pending.pop() {
            let is_root = owner == root;
            for dependency in &manifest.dependencies {
                let development_only = !is_root && dependency.scope == DependencyScope::Development;
                // Filtered development dependencies still classify their local directories.
                let directory = if needs_directories
                    && (!development_only
                        || matches!(
                            dependency.source,
                            nia_package_metadata::DependencySource::Path(_)
                        )) {
                    installed.source_root(&owner, dependency).ok().flatten()
                } else {
                    None
                };
                scopes.declare(
                    is_root.then_some(dependency.name.as_str()),
                    directory.as_deref(),
                    dependency.scope,
                );
                if !development_only
                    && let Some(directory) = directory
                    && seen.insert(directory.clone())
                    && let Ok(manifest) = self.manifest_with_edits(&directory, edits)
                {
                    pending.push((directory, manifest));
                }
            }
        }
        scopes
    }
}
