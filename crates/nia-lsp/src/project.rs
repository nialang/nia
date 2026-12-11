// SPDX-License-Identifier: GPL-3.0-or-later
//! Package contexts for editor analysis.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use nia_build::compiler_inputs::CompilerContext;
use nia_build::compiler_inputs::build_script_path;
use nia_build::{ConfigureManifest, ObservationValidation};
use nia_build_plan::{
    BuildDraftError, BuildPlan, ModuleKey, PlanCodecError, PlanConfiguration, PlanHandoffError,
    read_configured_plan,
};
use nia_driver::CheckRequest;
use nia_imports::ModuleMap;
use nia_lexer::TokenKind;
use nia_package_metadata::{
    ArtifactKind, BuildLayout, DependencyScope, InstalledDependencies, PackageManifest,
    WorkspaceManifest,
};
use nia_source::{SourceIdentity, SourcePath};
use nia_syntax::SyntaxKind;
use nia_target_config::CompilationMode;

use crate::analysis::{Documents, normalized};

mod configured;
mod standalone;

#[derive(Clone, Default)]
pub(crate) struct Projects {
    packages: HashMap<PathBuf, Package>,
    discovered_folders: HashMap<PathBuf, PackageDiscovery>,
    standalone_headers: standalone::StandaloneHeaders,
}

#[derive(Clone, Default)]
struct PackageDiscovery {
    roots: BTreeSet<PathBuf>,
    errors: BTreeMap<PathBuf, String>,
}

impl PackageDiscovery {
    fn record_error(&mut self, path: &Path, error: std::io::Error) {
        self.errors
            .insert(PathBuf::from(normalized(path)), error.to_string());
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct WorkspaceRequests {
    pub(crate) entries: Vec<EditorRequest>,
    pub(crate) build_candidates: Vec<EditorRequest>,
    pub(crate) standalone: Vec<EditorRequest>,
    pub(crate) editable: BTreeSet<PathBuf>,
    pub(crate) managed: BTreeSet<PathBuf>,
    pub(crate) unavailable_plans: Vec<(PathBuf, String)>,
    pub(crate) package_errors: BTreeMap<PathBuf, String>,
    pub(crate) incomplete_inputs: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    pub(crate) package_names: BTreeMap<PathBuf, String>,
    pub(crate) declared_entries: BTreeMap<PathBuf, PathBuf>,
    pub(crate) plans: BTreeMap<PathBuf, Arc<(BuildPlan, PlanConfiguration)>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EditorRequest {
    pub(crate) check: CheckRequest,
    pub(crate) context: CompilerContext,
    origin: RequestOrigin,
}

#[derive(Clone, PartialEq, Eq)]
enum RequestOrigin {
    Standalone,
    Manifest(Context),
    Configured { owner: PathBuf, module: ModuleKey },
}

impl EditorRequest {
    pub(crate) fn follows_manifest_entry(&self) -> bool {
        matches!(
            self.origin,
            RequestOrigin::Manifest(Context::Executable | Context::Library | Context::Test)
        )
    }

    pub(crate) fn standalone(path: &Path, toolchain: &nia_toolchain::ToolchainLayout) -> Self {
        Self::manifest(
            CheckRequest::new(normalized(path)),
            *toolchain.artifact_target(),
            RequestOrigin::Standalone,
        )
    }

    fn manifest(
        check: CheckRequest,
        target: nia_target::TargetConfig,
        origin: RequestOrigin,
    ) -> Self {
        let context = CompilerContext {
            target,
            cpu: nia_target::CpuLevel::default(),
            runtime: nia_build_plan::Runtime::Bare,
            profile: check.profile,
            mode: match check.compilation_mode {
                CompilationMode::Normal => nia_build_plan::CompilationMode::Normal,
                CompilationMode::Test => nia_build_plan::CompilationMode::Test,
            },
        };
        Self {
            check,
            context,
            origin,
        }
    }

    pub(crate) fn with_manifest_edits(
        &self,
        projects: &mut Projects,
        edits: &BTreeMap<PathBuf, String>,
        toolchain: &nia_toolchain::ToolchainLayout,
    ) -> Result<Self, String> {
        match &self.origin {
            RequestOrigin::Standalone => Ok(self.clone()),
            RequestOrigin::Manifest(context) => {
                let entry = Path::new(self.check.entry_path.as_str());
                let package = projects
                    .package(entry)?
                    .ok_or("Compilation package is unavailable")?;
                let mut request = self.clone();
                let (modules, packages) = package.module_map_with_manifests(*context, edits)?;
                request.check.module_map = modules;
                request.check.source_packages = packages;
                Ok(request)
            }
            RequestOrigin::Configured { owner, .. } => {
                let package = projects
                    .package(&owner.join("nia.toml"))?
                    .ok_or("Configured compilation package is unavailable")?;
                package
                    .read_configured_requests(toolchain, edits)?
                    .into_iter()
                    .find(|request| {
                        request.origin == self.origin
                            && request.context == self.context
                            && request.check.entry_path == self.check.entry_path
                    })
                    .ok_or_else(|| format!("Cannot recover configured module for {self}"))
            }
        }
    }
}

impl fmt::Display for EditorRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let context = self.context;
        write!(f, "`{}` (", self.check.entry_path.as_str())?;
        if let RequestOrigin::Configured { module, .. } = &self.origin {
            write!(
                f,
                "module `{}::{}`, ",
                module.package().as_str(),
                module.name()
            )?;
        }
        write!(
            f,
            "target {}, CPU {}, {:?} runtime, {:?} profile, {:?} mode)",
            context.target, context.cpu, context.runtime, context.profile, context.mode,
        )
    }
}

impl Projects {
    pub(crate) fn workspace_requests(
        &mut self,
        entry: Option<&Path>,
        open: &Documents,
        folders: &[PathBuf],
        toolchain: &nia_toolchain::ToolchainLayout,
        cancel: &crate::workspace::Cancellation,
    ) -> Result<WorkspaceRequests, String> {
        let mut entries = BTreeMap::new();
        let mut standalone = BTreeSet::new();
        let mut standalone_roots = BTreeSet::new();
        let mut roots = BTreeSet::new();
        let mut editable = BTreeSet::new();
        let mut managed = BTreeSet::new();
        let mut configured = Vec::new();
        let mut build_candidates = Vec::new();
        let mut unavailable_plans = Vec::new();
        let mut package_errors = BTreeMap::new();
        let mut package_names = BTreeMap::new();
        let mut declared_entries = BTreeMap::new();
        let mut plans = BTreeMap::new();
        for folder in folders {
            if !self.discovered_folders.contains_key(folder) {
                let discovered = discover_packages(folder, cancel)?;
                self.discovered_folders.insert(folder.clone(), discovered);
            }
            let discovered = &self.discovered_folders[folder];
            roots.extend(discovered.roots.iter().cloned());
            package_errors.extend(discovered.errors.clone());
        }
        for path in entry
            .map(Path::to_path_buf)
            .into_iter()
            .chain(open.keys().cloned())
        {
            let package = match self.package(&path) {
                Ok(package) => package,
                Err(error) => {
                    package_errors
                        .insert(package_directory(&path).unwrap_or(&path).to_owned(), error);
                    continue;
                }
            };
            standalone.insert(PathBuf::from(normalized(&path)));
            let Some(package) = package else {
                for root in self.standalone_candidates(
                    &path,
                    open.keys(),
                    |path| open.get(path).map(|open| &open.document.text),
                    Some(cancel),
                )? {
                    if let Some(parent) = root.parent() {
                        editable.insert(parent.to_owned());
                    }
                    standalone_roots.insert(root);
                }
                if let Some(parent) = path.parent() {
                    editable.insert(PathBuf::from(normalized(parent)));
                }
                continue;
            };
            roots.insert(package.layout.state_root().to_path_buf());
            roots.insert(package.layout.package_root().to_path_buf());
        }
        let mut visited = BTreeSet::new();
        while let Some(root) = roots.pop_first() {
            cancel.check()?;
            if !visited.insert(root.clone()) {
                continue;
            }
            if root.join("nia.toml").is_file() {
                match WorkspaceManifest::declared_at(&root) {
                    Ok(Some(workspace)) => {
                        roots.extend(
                            workspace
                                .members
                                .iter()
                                .filter(|member| *member != ".")
                                .map(|member| root.join(member)),
                        );
                        if !workspace.members.iter().any(|member| member == ".") {
                            continue;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        package_errors.insert(PathBuf::from(normalized(&root)), error.to_string());
                        continue;
                    }
                }
            }
            let package = match self.package(&root.join("nia.toml")) {
                Ok(Some(package)) => package,
                Ok(None) => return Err("Workspace package disappeared".into()),
                Err(error) => {
                    package_errors.insert(PathBuf::from(normalized(&root)), error);
                    continue;
                }
            };
            let package_root = package.source_root();
            package_names.insert(package_root.clone(), package.manifest.package.name.clone());
            if let Some(plan) = &package.plan {
                plans.insert(package_root.clone(), plan.clone());
            }
            editable.insert(PathBuf::from(normalized(package.layout.package_root())));
            managed.extend(
                package
                    .layout
                    .managed_directories()
                    .map(|path| PathBuf::from(normalized(&path))),
            );
            if let Some(build) = package.build_candidate() {
                match package.build_request(&build, toolchain) {
                    Ok(request) => build_candidates.push(request),
                    Err(error) => {
                        package_errors.insert(package_root.clone(), error);
                    }
                }
            }
            let planned = match package.configured_requests(toolchain) {
                Ok(requests) => requests,
                Err(error) => {
                    unavailable_plans.push((package_root.clone(), error));
                    Vec::new()
                }
            };
            for (path, context) in package.declared_entries() {
                let key = normalized(&path);
                declared_entries.insert(PathBuf::from(&key), package_root.clone());
                if planned.iter().any(|request| {
                    request.check.entry_path.as_str() == key
                        && (request.check.compilation_mode == CompilationMode::Test)
                            == (context == Context::Test)
                }) {
                    continue;
                }
                match package.editor_request(&path, context, toolchain) {
                    Ok(request) => {
                        entries.insert((key, context), request);
                    }
                    Err(error) => {
                        package_errors.insert(package_root.clone(), error);
                    }
                }
            }
            configured.extend(planned);
        }
        let mut entries: Vec<_> = entries.into_values().collect();
        entries.extend(configured);
        let mut standalone_requests = Vec::new();
        standalone.retain(|path| !standalone_roots.contains(path));
        for path in standalone_roots.into_iter().chain(standalone) {
            match self.package(&path)? {
                Some(package) => {
                    match package.editor_request(&path, package.fallback_context(&path), toolchain)
                    {
                        Ok(request) => standalone_requests.push(request),
                        Err(error) => {
                            package_errors.insert(package.source_root(), error);
                        }
                    }
                }
                None => standalone_requests.push(EditorRequest::standalone(&path, toolchain)),
            }
        }
        let mut incomplete_inputs = BTreeMap::new();
        for root in package_errors
            .keys()
            .chain(unavailable_plans.iter().map(|(root, _)| root))
        {
            if let Some(package) = self.packages.get(root)
                && !incomplete_inputs.contains_key(root)
            {
                incomplete_inputs.insert(root.clone(), package.local_dependency_roots(cancel)?);
            }
        }
        Ok(WorkspaceRequests {
            entries,
            build_candidates,
            standalone: standalone_requests,
            package_errors,
            incomplete_inputs,
            editable,
            managed,
            unavailable_plans,
            package_names,
            declared_entries,
            plans,
        })
    }

    pub(crate) fn package(&mut self, entry: &Path) -> Result<Option<&mut Package>, String> {
        let Some(mut root) = package_directory(entry).map(Path::to_path_buf) else {
            return Ok(None);
        };
        let output = root.join("build/out");
        if entry.starts_with(&output)
            && root.join("nia.toml").is_file()
            && let Some(workspace) =
                WorkspaceManifest::declared_at(&root).map_err(|error| error.to_string())?
            && let Ok(relative) = entry.strip_prefix(&root)
            && let Some(layout) =
                BuildLayout::for_workspace_output(&workspace, &workspace.root.join(relative))
        {
            root = layout.package_root().to_owned();
        }
        let root = PathBuf::from(normalized(&root));
        if !self.packages.contains_key(&root) {
            let package = Package::load(&root)?;
            self.packages.insert(root.clone(), package);
        }
        Ok(self.packages.get_mut(&root))
    }
}

fn package_directory(entry: &Path) -> Option<&Path> {
    entry.ancestors().skip(1).find(|directory| {
        directory.join("nia.toml").is_file() || build_script_path(directory).is_file()
    })
}

fn discover_packages(
    folder: &Path,
    cancel: &crate::workspace::Cancellation,
) -> Result<PackageDiscovery, String> {
    let mut discovered = PackageDiscovery::default();
    let mut directories = vec![folder.to_owned()];
    while let Some(directory) = directories.pop() {
        cancel.check()?;
        if directory.join("nia.toml").is_file() || build_script_path(&directory).is_file() {
            match directory.canonicalize() {
                Ok(root) => {
                    discovered.roots.insert(root);
                }
                Err(error) => discovered.record_error(&directory, error),
            }
            continue;
        }
        let cargo = directory.join("Cargo.toml").is_file();
        let entries = match directory.read_dir() {
            Ok(entries) => entries,
            Err(error) => {
                discovered.record_error(&directory, error);
                continue;
            }
        };
        for item in entries {
            cancel.check()?;
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    discovered.record_error(&directory, error);
                    continue;
                }
            };
            let name = item.file_name();
            if matches!(
                name.to_str(),
                Some(".git" | ".hg" | ".svn" | "node_modules")
            ) || (cargo && name == "target")
            {
                continue;
            }
            match item.file_type() {
                Ok(kind) if kind.is_dir() => directories.push(item.path()),
                Ok(_) => {}
                Err(error) => discovered.record_error(&item.path(), error),
            }
        }
    }
    Ok(discovered)
}

#[derive(Clone)]
pub(crate) struct Package {
    layout: BuildLayout,
    manifest: PackageManifest,
    maps: HashMap<Context, (ModuleMap, nia_driver::SourcePackageIdentities)>,
    plan: Option<Arc<(BuildPlan, PlanConfiguration)>>,
    configuration: ConfigurationStatus,
    planned_requests: OnceLock<Result<Vec<EditorRequest>, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConfigurationStatus {
    Unconfigured,
    Missing,
    Ready,
    Corrupt(String),
    Stale(String),
}

impl ConfigurationStatus {
    pub(crate) fn message(&self) -> Option<String> {
        match self {
            Self::Unconfigured | Self::Ready => None,
            Self::Missing => Some(
                "The build script has no configured build plan. Using manifest entries until `nia build` publishes the plan."
                    .to_owned(),
            ),
            Self::Corrupt(detail) => Some(format!(
                "Configured build plan is corrupt. Using manifest entries. {detail}"
            )),
            Self::Stale(detail) => Some(format!(
                "Configured build plan is stale. Using manifest entries. {detail}"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Context {
    Library,
    Executable,
    Test,
    Build,
}

impl Package {
    // A failed module map has no entry in the index. Follow the remaining
    // readable path dependencies so a rename cannot bypass that caller.
    fn local_dependency_roots(
        &self,
        cancel: &crate::workspace::Cancellation,
    ) -> Result<BTreeSet<PathBuf>, String> {
        let mut seen = BTreeSet::from([self.source_root()]);
        let mut pending = vec![(self.source_root(), self.manifest.clone())];
        while let Some((owner, manifest)) = pending.pop() {
            cancel.check()?;
            for dependency in manifest.dependencies {
                let nia_package_metadata::DependencySource::Path(relative) = dependency.source
                else {
                    continue;
                };
                let target = PathBuf::from(normalized(&owner.join(relative)));
                let target = target
                    .canonicalize()
                    .map_or(target, |path| PathBuf::from(normalized(&path)));
                if seen.insert(target.clone())
                    && let Ok(manifest) = PackageManifest::read(&target)
                {
                    pending.push((target, manifest));
                }
            }
        }
        Ok(seen)
    }

    pub(crate) fn generated_origin(
        &self,
        generated: &Path,
        text: &str,
        span: nia_span::Span,
        load: impl FnOnce(&Path) -> std::io::Result<std::sync::Arc<str>>,
    ) -> Option<nia_build::source_map::SourceOrigin> {
        let source_map = self.generated_source_map(generated, text).ok()??;
        source_map
            .origin(self.layout.package_root(), &self.output_root(), span, load)
            .ok()?
    }

    pub(crate) fn generated_source_map<'a>(
        &self,
        generated: &Path,
        text: &'a str,
    ) -> std::io::Result<Option<nia_build::source_map::GeneratedSourceMap<'a>>> {
        let Some((plan, _)) = self.plan.as_deref() else {
            return Ok(None);
        };
        nia_build::source_map::GeneratedSourceMap::read(plan, &self.output_root(), generated, text)
    }

    pub(crate) fn source_root(&self) -> PathBuf {
        PathBuf::from(normalized(self.layout.package_root()))
    }

    pub(crate) fn output_root(&self) -> PathBuf {
        PathBuf::from(normalized(&self.layout.out_dir()))
    }

    pub(crate) fn generated_outputs_reading(&self, source: &Path) -> Vec<PathBuf> {
        let Some((plan, _)) = self.plan.as_deref() else {
            return Vec::new();
        };
        nia_build::source_map::outputs_reading_input(
            plan,
            &self.source_root(),
            &self.output_root(),
            source,
        )
    }

    fn build_candidate(&self) -> Option<PathBuf> {
        let source = build_script_path(self.layout.package_root());
        source.is_file().then_some(source)
    }

    pub(crate) fn fallback_context(&self, path: &Path) -> Context {
        if normalized(path) == normalized(&build_script_path(self.layout.package_root())) {
            Context::Build
        } else {
            Context::Executable
        }
    }

    pub(crate) fn declared_entries(&self) -> Vec<(PathBuf, Context)> {
        let root = self.layout.package_root();
        let mut entries = Vec::new();
        if let Some(library) = &self.manifest.library_path {
            entries.push((root.join(library), Context::Library));
        }
        entries.extend(self.manifest.artifacts.iter().map(|artifact| {
            let context = match artifact.kind {
                ArtifactKind::Executable => Context::Executable,
                ArtifactKind::Test => Context::Test,
            };
            (root.join(&artifact.path), context)
        }));
        entries
    }
    fn load(root: &Path) -> Result<Self, String> {
        let error =
            |error: std::io::Error| format!("{}: {error}", normalized(&root.join("nia.toml")));
        let layout = BuildLayout::for_package(root).map_err(error)?;
        let manifest = PackageManifest::read_or_implicit(layout.package_root()).map_err(error)?;
        let plan_path = layout.out_dir().join("build-plan.bin");
        let (plan, configuration) = match read_configured_plan(&plan_path) {
            Ok((draft, config)) => match ConfigureManifest::decode(&draft.observations) {
                Err(error) => (
                    None,
                    ConfigurationStatus::Corrupt(format!(
                        "Invalid observations in `{}`: {error:?}",
                        normalized(&plan_path)
                    )),
                ),
                Ok(observations) => match observations.validate_filesystem(layout.package_root()) {
                    ObservationValidation::Match => (
                        Some(Arc::new((draft.plan, config))),
                        ConfigurationStatus::Ready,
                    ),
                    ObservationValidation::Changed { path, kind } => (
                        None,
                        ConfigurationStatus::Stale(format!(
                            "The {kind} observation for `{}` has changed.",
                            normalized(&path)
                        )),
                    ),
                    ObservationValidation::Missing { path, kind } => (
                        None,
                        ConfigurationStatus::Stale(format!(
                            "The {kind} observation for `{}` could not be read.",
                            normalized(&path)
                        )),
                    ),
                },
            },
            Err(PlanHandoffError::Open { error, .. })
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                let build_script = build_script_path(layout.package_root());
                let status = if nia_source::read_source_text(&build_script)
                    .is_ok_and(|text| declares_build_hook(&text))
                {
                    ConfigurationStatus::Missing
                } else {
                    ConfigurationStatus::Unconfigured
                };
                (None, status)
            }
            Err(error) => {
                if matches!(
                    &error,
                    PlanHandoffError::Decode {
                        error: BuildDraftError::UnsupportedCompatibility { .. }
                            | BuildDraftError::Plan(PlanCodecError::UnsupportedCompatibility(_)),
                        ..
                    }
                ) {
                    (
                        None,
                        ConfigurationStatus::Stale(
                            "The build-plan format has expired. Run `nia build` to publish a current plan.".into(),
                        ),
                    )
                } else {
                    let detail = match error {
                        PlanHandoffError::Open { error, .. }
                        | PlanHandoffError::Read { error, .. } => {
                            format!("Could not read `{}`: {error}", normalized(&plan_path))
                        }
                        PlanHandoffError::Decode { error, .. } => {
                            format!("Could not decode `{}`: {error}", normalized(&plan_path))
                        }
                        error => error.to_string(),
                    };
                    (None, ConfigurationStatus::Corrupt(detail))
                }
            }
        };
        Ok(Self {
            layout,
            manifest,
            maps: HashMap::new(),
            plan,
            configuration,
            planned_requests: OnceLock::new(),
        })
    }

    pub(crate) fn configuration_message(&self) -> Option<String> {
        self.configuration.message()
    }

    pub(crate) fn candidate_entries(&self, entry: &Path) -> Vec<(PathBuf, Context)> {
        let entry_path = normalized(entry);
        let mut entries = self.declared_entries();
        if let Some((_, context)) = entries
            .iter()
            .filter(|(path, _)| normalized(path) == entry_path)
            .min_by_key(|(_, context)| *context == Context::Library)
        {
            return vec![(entry.to_path_buf(), *context)];
        }
        if let Some(build) = self.build_candidate() {
            entries.push((build, Context::Build));
        }
        entries
    }

    pub(crate) fn editor_request(
        &mut self,
        path: &Path,
        context: Context,
        toolchain: &nia_toolchain::ToolchainLayout,
    ) -> Result<EditorRequest, String> {
        if context == Context::Build {
            self.build_request(path, toolchain)
        } else {
            let check = self.request(path, context)?;
            Ok(EditorRequest::manifest(
                check,
                *toolchain.artifact_target(),
                RequestOrigin::Manifest(context),
            ))
        }
    }

    pub(crate) fn request(
        &mut self,
        path: &Path,
        context: Context,
    ) -> Result<CheckRequest, String> {
        let (modules, packages) = match self.maps.get(&context) {
            Some(modules) => modules.clone(),
            None => {
                let modules = self.module_map_with_manifests(context, &BTreeMap::new())?;
                self.maps.insert(context, modules.clone());
                modules
            }
        };
        Ok(CheckRequest::new(normalized(path))
            .with_module_map(modules)
            .with_source_packages(packages)
            .with_compilation_mode(if context == Context::Test {
                CompilationMode::Test
            } else {
                CompilationMode::Normal
            }))
    }

    fn build_request(
        &mut self,
        path: &Path,
        toolchain: &nia_toolchain::ToolchainLayout,
    ) -> Result<EditorRequest, String> {
        let target = *toolchain.host_target();
        let profile = self
            .plan
            .as_deref()
            .map_or_else(Default::default, |(_, config)| config.profile);
        let check = self
            .request(path, Context::Build)?
            .with_profile(profile)
            .with_optimization(nia_driver::NiaOptimizationLevel::O0);
        Ok(EditorRequest::manifest(
            check,
            target,
            RequestOrigin::Manifest(Context::Build),
        ))
    }

    fn manifest_with_edits(
        &self,
        root: &Path,
        edits: &BTreeMap<PathBuf, String>,
    ) -> Result<PackageManifest, String> {
        let manifest = if let Some(text) = edits.get(Path::new(&normalized(root))) {
            PackageManifest::read_with_text(root, text)
        } else if root == self.layout.package_root() {
            Ok(self.manifest.clone())
        } else {
            PackageManifest::read(root)
        };
        manifest.map_err(|error| format!("{}: {error}", normalized(&root.join("nia.toml"))))
    }

    fn module_map_with_manifests(
        &self,
        context: Context,
        edits: &BTreeMap<PathBuf, String>,
    ) -> Result<(ModuleMap, nia_driver::SourcePackageIdentities), String> {
        let root = self.layout.package_root();
        let installed = InstalledDependencies::read(&self.layout).map_err(|error| {
            format!(
                "{}: {error}",
                normalized(&self.layout.state_root().join("nia.lock"))
            )
        })?;
        let mut modules = ModuleMap::new();
        let mut packages = nia_driver::SourcePackageIdentities::default();
        let mut seen = BTreeSet::new();
        let mut pending = vec![(root.to_path_buf(), self.manifest_with_edits(root, edits)?)];
        while let Some((owner, manifest)) = pending.pop() {
            if !seen.insert(owner.clone()) {
                continue;
            }
            let scope = SourceIdentity::new(normalized(&owner));
            modules.add_scope(&scope);
            if edits.contains_key(Path::new(&normalized(&owner)))
                || owner.join("nia.toml").is_file()
            {
                packages.insert(&scope, manifest.package.clone());
            }
            let is_root = owner == root;
            let scopes: &[_] = match context {
                Context::Build => &[DependencyScope::Build],
                Context::Test if is_root => {
                    &[DependencyScope::Runtime, DependencyScope::Development]
                }
                _ => &[DependencyScope::Runtime],
            };
            let mode = if context == Context::Test {
                nia_build_plan::CompilationMode::Test
            } else {
                nia_build_plan::CompilationMode::Normal
            };
            for dependency in manifest.dependencies.iter().filter(|dependency| {
                nia_build::compiler_inputs::manifest_dependency_visible(
                    dependency.scope,
                    scopes,
                    mode,
                )
            }) {
                let Some(target) = installed.source_root(&owner, dependency).map_err(|error| {
                    format!(
                        "{}: dependency `{}`: {error}",
                        normalized(&owner),
                        dependency.name
                    )
                })?
                else {
                    continue;
                };
                let target_manifest =
                    self.manifest_with_edits(&target, edits).map_err(|error| {
                        format!(
                            "{}: dependency `{}`: {error}",
                            normalized(&owner),
                            dependency.name
                        )
                    })?;
                if let Some(library_path) = &target_manifest.library_path {
                    modules.insert_scoped(
                        &scope,
                        &dependency.name,
                        SourcePath::new(normalized(&target.join(library_path))),
                    )?;
                    pending.push((target, target_manifest));
                }
            }
            if is_root
                && matches!(context, Context::Executable | Context::Test)
                && let Some(library) = &manifest.library_path
            {
                modules.insert_scoped(
                    &scope,
                    &manifest.package.name,
                    SourcePath::new(normalized(&owner.join(library))),
                )?;
            }
        }
        Ok((modules, packages))
    }
}

pub(crate) fn declares_build_hook(text: &str) -> bool {
    nia_syntax::parse(text, None).is_ok_and(|parsed| declares_build_hook_in(&parsed))
}

pub(crate) fn declares_build_hook_in(parsed: &nia_syntax::Parse) -> bool {
    parsed.tree.green_root().child_nodes().any(|item| {
        item.child(&SyntaxKind::FunctionDecl)
            .and_then(|function| function.token(&TokenKind::Ident))
            .is_some_and(|name| name.text() == "build")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_package_metadata::{LOCKFILE_VERSION, LockedPackage, LockedSource, PackageLock};

    #[test]
    fn configuration_states_keep_missing_corrupt_and_stale_distinct() {
        assert_eq!(ConfigurationStatus::Unconfigured.message(), None);
        assert!(
            ConfigurationStatus::Missing
                .message()
                .unwrap()
                .contains("no configured build plan")
        );
        assert!(
            ConfigurationStatus::Corrupt("decode failed".into())
                .message()
                .unwrap()
                .contains("corrupt")
        );
        assert!(
            ConfigurationStatus::Stale("nia.toml changed".into())
                .message()
                .unwrap()
                .contains("stale")
        );
    }

    #[test]
    fn maps_materialized_git_and_registry_dependencies_from_the_workspace_lock() {
        let root = nia_test_support::test_dir("editor-locked-deps");
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("nia.toml", "[workspace]\nmembers = [\"app\"]\n");
        write(
            "app/nia.toml",
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n\
             [dependencies]\nremote = { git = \"https://example.com/nia.git\", branch = \"main\" }\n\
             fixture = { registry = \"central\", package = \"demo/fixture\", version = \"^1.0\" }\n\
             missing = { git = \"https://example.com/missing.git\" }\n",
        );
        let fingerprint = |digit: &str| digit.repeat(64);
        let git = fingerprint("a");
        let registry = fingerprint("b");
        for (digest, name) in [(&git, "remote"), (&registry, "fixture")] {
            write(
                &format!("build/packages/{digest}/nia.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nnamespace = \"demo\"\nversion = \"1.0.0\"\n[library]\npath = \"root.nia\"\n"
                ),
            );
        }
        let lock_path = root.join("nia.lock");
        PackageLock {
            version: LOCKFILE_VERSION,
            package: vec![
                LockedPackage {
                    name: "remote".into(),
                    source: LockedSource::Git {
                        url: "https://example.com/nia.git".into(),
                        selector: "branch:main".into(),
                        revision: "1".repeat(40),
                        source_fingerprint: format!("blake3:{git}"),
                    },
                },
                LockedPackage {
                    name: "fixture".into(),
                    source: LockedSource::Registry {
                        registry: "central".into(),
                        namespace: "demo".into(),
                        package: "fixture".into(),
                        version: "1.0.0".into(),
                        archive_digest: format!("blake3:{}", fingerprint("c")),
                        source_fingerprint: format!("blake3:{registry}"),
                    },
                },
            ],
        }
        .write_atomic(&lock_path)
        .unwrap();
        let before = std::fs::read(&lock_path).unwrap();
        let entry = root.join("app/main.nia");
        let mut package = Package::load(entry.parent().unwrap()).unwrap();
        let request = package.request(&entry, Context::Executable).unwrap();
        let visible = request.module_map.for_source(&request.entry_path);
        for (name, digest) in [("remote", git), ("fixture", registry)] {
            assert_eq!(
                visible.get(name).unwrap().as_str(),
                normalized(&root.join(format!("build/packages/{digest}/root.nia")))
            );
        }
        assert!(visible.get("missing").is_none());
        assert_eq!(std::fs::read(lock_path).unwrap(), before);
    }
}
