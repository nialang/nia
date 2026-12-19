// SPDX-License-Identifier: GPL-3.0-or-later
//! Native library publication and source-free bindings.
use nia_compat::TemporaryDirectory;
use nia_driver::{CheckRequest, Driver, SourcePath};
use nia_linker::{
    ArchiveOptions, ExecutableForm, ExecutableLinker, ImageDependency, Interpreter, LinkOptions,
    StaticArchiveLinkInput,
};
use nia_package_metadata::library::{
    ArtifactPaths, Import, Library, Linkage, NativeDependency, NativeLinkInput, query,
};
use nia_target::Os;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

mod bindings;
mod bundle;
mod resolve;

use bindings::{bindings, provider};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Linked,
    Plugin,
}

struct Location {
    index: PathBuf,
    route: String,
}

struct Dependency {
    aliases: BTreeSet<String>,
    module_name: String,
    path: SourcePath,
    primary: Location,
    copies: Vec<Location>,
    import: Arc<Import>,
    binding: Binding,
    declared: bool,
}

impl Dependency {
    fn native_exports(&self, roots: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
        let library = &self.import.library;
        let Some(names) = roots.get(&library.identity()) else {
            return BTreeSet::new();
        };
        // Persist the same set the generated binding queries. A plugin's
        // isCompatible only reads the state published by load.
        let table_query = match self.binding {
            Binding::Linked => "isCompatible",
            Binding::Plugin => "load",
        };
        let all = names.iter().any(|name| name == table_query);
        library
            .interface
            .exports
            .iter()
            .filter(|export| all || names.contains(&export.name))
            .map(|export| export.name.clone())
            .collect()
    }

    fn verified_input(&self) -> Result<NativeLinkInput, String> {
        let verify = |location: &Location| {
            let root = location.index.parent().ok_or("missing library root")?;
            self.import.verified_link_input(root).map_err(|error| {
                format!(
                    "library {} via {} at {}: {error}",
                    self.import.library.identity(),
                    location.route,
                    location.index.display()
                )
            })
        };
        for copy in &self.copies {
            verify(copy)?;
        }
        verify(&self.primary)
    }
}

pub struct Imports(Vec<Dependency>);

fn visit_dependency(visits: &mut usize, depth: usize) -> Result<(), &'static str> {
    if depth > query::MAX_DEPENDENCY_DEPTH {
        return Err("native library dependency closure exceeds the nesting limit");
    }
    if *visits >= query::MAX_DEPENDENCY_VISITS {
        return Err("native library dependency closure exceeds the visit limit");
    }
    *visits += 1;
    Ok(())
}

impl Imports {
    pub fn install(&self, driver: &Driver) -> Result<(), String> {
        for dep in &self.0 {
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

    // Each shared image owns its outgoing native references. Verify the
    // transitive closure, but only pass a child to this linker if a local
    // root or an archive in this image needs it.
    fn link_inputs(
        &self,
        roots: &BTreeMap<String, Vec<String>>,
        mut input_for: impl FnMut(&Dependency) -> Result<NativeLinkInput, String>,
    ) -> Result<Vec<(&Library, ImageDependency)>, String> {
        let mut local = self
            .0
            .iter()
            .filter(|dep| !dep.native_exports(roots).is_empty())
            .map(|dep| dep.import.library.identity())
            .collect::<BTreeSet<_>>();
        let mut required = local.clone();
        required.extend(
            self.0
                .iter()
                .filter(|dep| dep.declared)
                .map(|dep| dep.import.library.identity()),
        );
        let mut inputs = Vec::new();
        for dep in &self.0 {
            let import = &dep.import;
            let library = &import.library;
            let identity = library.identity();
            if dep.binding == Binding::Plugin || !required.contains(&identity) {
                continue;
            }
            let input = input_for(dep)?;
            let here = local.contains(&identity);
            for edge in import
                .dependencies()
                .iter()
                .filter(|edge| edge.requirements.is_some())
            {
                required.insert(edge.identity.clone());
                if here && matches!(input, NativeLinkInput::Archive(_)) {
                    local.insert(edge.identity.clone());
                }
            }
            if here {
                let dependency = match input {
                    NativeLinkInput::Interface => continue,
                    NativeLinkInput::Archive(path) => ImageDependency::Archive(path),
                    NativeLinkInput::Shared(path) => ImageDependency::Shared(path),
                };
                inputs.push((library, dependency));
            }
        }
        Ok(inputs)
    }

    pub fn link(
        &self,
        options: &mut LinkOptions,
        roots: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        if self.0.iter().any(|dep| {
            dep.binding == Binding::Plugin && dep.import.library.target.os() == Os::Linux
        }) {
            require_dynamic_executable(options)?;
            for name in ["dl", "c"] {
                let library = nia_linker::NativeLibrary::dynamic(name);
                if !options.libraries.contains(&library) {
                    options.libraries.push(library);
                }
            }
        }
        for (library, input) in self.link_inputs(roots, Dependency::verified_input)? {
            match input {
                ImageDependency::Archive(path) => options
                    .static_archives
                    .push(archive_link_input(library, path)?),
                ImageDependency::Shared(path) => {
                    options.raw_args.push(path.to_string_lossy().into_owned());
                    let search = match library.target.os() {
                        Os::Linux => {
                            require_dynamic_executable(options)?;
                            "$ORIGIN"
                        }
                        Os::Macos => "@loader_path",
                        Os::Windows => continue,
                    };
                    if !options.rpaths.iter().any(|p| p == search) {
                        options.rpaths.push(search.into());
                    }
                }
            }
        }
        Ok(())
    }

    fn named_dependencies(&self) -> impl Iterator<Item = (&str, &Dependency)> {
        self.0
            .iter()
            .flat_map(|dep| dep.aliases.iter().map(move |alias| (alias.as_str(), dep)))
    }

    /// Check persisted client contracts against the exports this source
    /// actually resolves before selecting native link inputs.
    pub fn validate_client_requirements(&self, output: &Path) -> Result<(), String> {
        for (alias, dependency) in self.named_dependencies() {
            let path = requirements_path(output, alias);
            // An absent record means first use. An inaccessible or
            // dangling entry must not silently disable the old contract.
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "cannot inspect requirements for `{alias}` at {}: {error}",
                        path.display()
                    ));
                }
                Ok(_) => {}
            }
            let requirements = nia_package_metadata::library::ClientRequirements::read(
                &path,
                dependency.import.library.target,
            )
            .map_err(|error| format!("invalid client requirements for `{alias}`: {error}"))?;
            dependency
                .import
                .library
                .check_requirements(&requirements)
                .map_err(|error| {
                    format!(
                        "library `{}` is incompatible with the existing client requirements: {}",
                        alias,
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
        for (alias, dependency) in self.named_dependencies() {
            let path = requirements_path(output, alias);
            let exports = dependency.native_exports(roots);
            if exports.is_empty() {
                nia_package_metadata::library::ClientRequirements::remove(&path)?;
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

#[derive(Debug, PartialEq, Eq)]
pub enum PublicationError {
    Cpu(nia_target::CpuLevel),
    StartupRuntime,
    Library(String),
}

impl std::fmt::Display for PublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cpu(cpu) => write!(
                f,
                "native library publication requires baseline CPU, got {}",
                cpu.name()
            ),
            Self::StartupRuntime => f.write_str("native library publication requires bare runtime"),
            Self::Library(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for PublicationError {}

/// Publish a library with the target's baseline instruction set and no
/// executable startup. Check the actual codegen and source-selection inputs.
pub fn publish(
    driver: &Driver,
    request: CheckRequest,
    imports: &Imports,
    declaration: &Path,
    destination: &Path,
) -> Result<(), PublicationError> {
    let cpu = driver.config().cpu;
    if cpu != nia_target::CpuLevel::Baseline {
        return Err(PublicationError::Cpu(cpu));
    }
    if request.runtime != nia_driver::RuntimeSpec::Bare {
        return Err(PublicationError::StartupRuntime);
    }
    publish_package(driver, request, imports, declaration, destination)
        .map_err(PublicationError::Library)
}

fn publish_package(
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
    if imports
        .0
        .iter()
        .any(|dependency| dependency.import.library.identity() == library.identity())
    {
        return Err(format!(
            "library `{}` cannot depend on its own identity",
            library.identity()
        ));
    }
    let mut bundle = imports.bundle_dependencies(&output, &roots, &library)?;
    if library.linkage() != Linkage::Interface {
        let inputs = if library.linkage() == Linkage::Shared {
            imports
                .link_inputs(&roots, |dep| bundle.take_input(dep))?
                .into_iter()
                .map(|(_, input)| input)
                .collect()
        } else {
            Vec::new()
        };
        publish_native(
            driver,
            request,
            &library,
            &stage,
            &output,
            &inputs,
            &bundle.checks,
        )?;
    }
    library.seal_with_dependencies(&output, bundle.edges)?;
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
    inputs: &[ImageDependency],
    checks: &[bindings::DependencyCheck],
) -> Result<(), String> {
    let scope = format!("@nialib/{}", library.identity());
    let namespace = nia_source::SourceIdentity::new(&scope);
    request
        .module_map
        .insert_scoped(&namespace, "niaProvider", request.entry_path.clone())?;
    request.entry_path = SourcePath::with_identity(
        stage.join("query.nia").to_string_lossy(),
        format!("{scope}/query.nia"),
    );
    // The DLL owns its probes even for calls introduced by an archive.
    // Static providers defer to their final image to avoid duplicate owners.
    let probe = nia_toolchain::stack_probe(&library.target)
        .filter(|_| library.linkage() == Linkage::Shared);
    if let Some(probe) = probe {
        let runtime = driver.config().toolchain.freestanding_runtime_package();
        request.module_map.insert_scoped(
            &namespace,
            "nia_query_stack_probe",
            SourcePath::with_identity(
                runtime.directory().join(probe.module).to_string_lossy(),
                runtime.identity(probe.module),
            ),
        )?;
    }
    driver
        .set_source_path(
            request.entry_path.clone(),
            provider(library, checks, probe)?,
        )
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
            link_shared(driver, &objects, library, stage, &image, inputs)?;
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
    inputs: &[ImageDependency],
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
        .shared_invocation(target, image, &symbol, &written.link_inputs, inputs)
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
    use super::{Imports, PublicationError, create_library_stage, publish};
    use nia_driver::{CheckRequest, Driver, DriverConfig, RuntimeSpec};
    use nia_target::{CpuLevel, TargetConfig};

    #[test]
    fn publication_rejects_incompatible_driver_inputs_before_reading_the_declaration() {
        let target = TargetConfig::host().unwrap();
        let toolchain = crate::tests::test_toolchain_layout_for(target);
        let startup = RuntimeSpec::freestanding(&toolchain, &target).unwrap();
        let root = nia_test_support::test_dir("library-publication-inputs");
        for (cpu, runtime, reason) in [
            (
                CpuLevel::Native,
                RuntimeSpec::Bare,
                PublicationError::Cpu(CpuLevel::Native),
            ),
            (
                CpuLevel::X86_64V3,
                RuntimeSpec::Bare,
                PublicationError::Cpu(CpuLevel::X86_64V3),
            ),
            (
                CpuLevel::Baseline,
                startup,
                PublicationError::StartupRuntime,
            ),
        ] {
            let driver = Driver::with_config(DriverConfig::new(toolchain.clone()).with_cpu(cpu));
            let request =
                CheckRequest::new(root.join("absent.nia").to_string_lossy()).with_runtime(runtime);
            let result = publish(
                &driver,
                request,
                &Imports(Vec::new()),
                &root.join("absent.toml"),
                &root.join("output/dist"),
            );
            assert_eq!(result.unwrap_err(), reason);
            assert!(!root.join("output").exists());
        }
    }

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
