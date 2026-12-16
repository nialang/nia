// SPDX-License-Identifier: GPL-3.0-or-later
//! Native library publication and source-free bindings.
use nia_driver::{CheckRequest, Driver, SourcePath};
use nia_linker::{
    ArchiveOptions, ExecutableForm, ExecutableLinker, Interpreter, LinkOptions,
    StaticArchiveLinkInput,
};
use nia_package_metadata::library::{ArtifactPaths, Import, Library, Linkage, NativeLinkInput};
use nia_target::{Os, TargetConfig};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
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
    import: Import,
    binding: Binding,
}

pub struct Imports(Vec<Dependency>);

impl Imports {
    pub fn resolve(
        map: &mut nia_driver::ModuleMap,
        plugins: Vec<(String, SourcePath)>,
        target: TargetConfig,
    ) -> Result<Self, String> {
        let mut imports = Vec::new();
        let mut seen = BTreeMap::new();
        let mut resolve = |module_name: &str,
                           path: &mut SourcePath,
                           binding|
         -> Result<(), String> {
            let file = Path::new(path.as_str());
            if file.extension().is_none_or(|ext| ext != "nialib") {
                return if binding == Binding::Plugin {
                    Err("--plugin requires a .nialib index".into())
                } else {
                    Ok(())
                };
            }
            let import =
                Library::open(file, target).map_err(|e| format!("{}: {e}", file.display()))?;
            if binding == Binding::Plugin && import.library.linkage() != Linkage::Shared {
                return Err(format!(
                    "--plugin requires a shared library: {}",
                    file.display()
                ));
            }
            let identity = import.library.identity();
            if let Some(previous_module) = seen.get(&identity) {
                return Err(format!(
                    "duplicate native library {identity} mapped by modules `{previous_module}` and `{module_name}`"
                ));
            }
            seen.insert(identity, module_name.to_owned());
            // Generated declarations have no relative source imports. Their
            // identity follows the library series across installations. The
            // frontend fingerprints their contents separately.
            *path = SourcePath::with_identity(
                path.as_str(),
                format!("@nialib/{}/bindings.nia", import.library.identity()),
            );
            imports.push(Dependency {
                module_name: module_name.to_owned(),
                path: path.clone(),
                import,
                binding,
            });
            Ok(())
        };
        for (name, path) in map.root_bindings_mut() {
            resolve(name, path, Binding::Linked)?;
        }
        for (name, mut path) in plugins {
            if map.get(&name).is_some() {
                return Err(format!("duplicate plugin module `{name}`"));
            }
            resolve(&name, &mut path, Binding::Plugin)?;
            map.try_insert(name, path)?;
        }
        imports.sort_by_key(|dep| dep.import.library.identity());
        Ok(Self(imports))
    }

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

    pub fn link(&self, options: &mut LinkOptions) -> Result<(), String> {
        for Dependency {
            path,
            import,
            binding,
            ..
        } in &self.0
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

/// Keep unsealed records and intermediate objects out of the published tree.
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn publish(
    driver: &Driver,
    request: CheckRequest,
    declaration: &Path,
    destination: &Path,
) -> Result<(), String> {
    let target = driver.config().artifact_target;
    let library = Library::declaration(declaration, target, |selection| {
        driver.library_interface(&request, selection)
    })?;
    let root = std::path::absolute(destination).map_err(|e| e.to_string())?;
    if root.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("library output {} already exists", root.display()));
    }
    let parent = root.parent().ok_or("missing library output parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let dir = parent.join(format!(".nia-library-{}", std::process::id()));
    fs::create_dir(&dir).map_err(|e| format!("cannot stage {}: {e}", dir.display()))?;
    let stage = Stage(dir);
    let output = stage.0.join("package");
    fs::create_dir(&output).map_err(|e| e.to_string())?;
    if library.linkage() != Linkage::Interface {
        publish_native(driver, request, &library, &stage.0, &output)?;
    }
    library.seal(&output)?;
    fs::rename(output, root).map_err(|e| format!("cannot publish library: {e}"))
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
