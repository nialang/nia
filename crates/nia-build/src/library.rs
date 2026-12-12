// SPDX-License-Identifier: GPL-3.0-or-later
//! Native library publication and source-free bindings.
use nia_driver::{CheckRequest, Driver, SourcePath};
use nia_linker::{
    ArchiveOptions, ExecutableForm, ExecutableLinker, Interpreter, LinkOptions,
    StaticArchiveLinkInput,
};
use nia_package_metadata::library::{
    ArtifactPaths, Export, Import, Library, NativeLinkInput, Value,
};
use nia_target::{Os, TargetConfig};
use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn pointer(export: &Export) -> String {
    let types = export
        .parameters
        .iter()
        .map(Value::spelling)
        .collect::<Vec<_>>()
        .join(", ");
    format!("&fun({types}) {}", export.result.spelling())
}

// Bind exactly one requested entry. Compare the complete record even when
// multiple entries have the same machine representation or hash.
fn provider(lib: &Library) -> Result<String, String> {
    let mut imports = String::from("using niaProvider;\n");
    for name in lib.interface.records()?.keys() {
        writeln!(imports, "using niaProvider::{{{name}}};").unwrap();
    }
    let mut code = format!(
        "{imports}extern fun {}(key: &u8, length: usize, slot: &mut usize) u32 {{\n",
        lib.symbol()
    );
    for export in &lib.interface.exports {
        let record = lib.contract(export);
        writeln!(
            code,
            r#"    if length == {} {{
        let expected = b"{}";
        let mut i: usize = 0;
        while i < length {{
            let byte = ((key as usize) + i) as &u8;
            if byte.* != expected[i] {{ break; }}
            i += 1;
        }}
        if i == length {{
            let mut output = slot as &mut {};
            output.* = &niaProvider::{};
            return 0;
        }}
    }}"#,
            record.len(),
            record,
            pointer(export),
            export.name
        )
        .unwrap();
    }
    code.push_str("    3\n}\n");
    Ok(code)
}

fn bindings(lib: &Library) -> Result<String, String> {
    let query = lib.symbol();
    let mut code = format!("extern fun {query}(key: &u8, length: usize, slot: &mut usize) u32;\n");
    for (name, body) in lib.interface.records()? {
        writeln!(code, "pub struct {name} {{ {body} }}").unwrap();
    }
    let mut probes = Vec::new();
    for (index, export) in lib.interface.exports.iter().enumerate() {
        let args = (0..export.parameters.len())
            .map(|i| format!("arg{i}"))
            .collect::<Vec<_>>();
        let params = args
            .iter()
            .zip(&export.parameters)
            .map(|(name, ty)| format!("{name}: {}", ty.spelling()))
            .collect::<Vec<_>>()
            .join(", ");
        let record = lib.contract(export);
        let lookup = format!(r#"{query}(&b"{}"[0], {}, slot)"#, record, record.len());
        writeln!(
            code,
            r#"static mut niaSlot{index}: usize = 0;
pub fun {}({params}) {} {{
    let mut slot = std::builtin::atomicLoad[usize](niaSlot{index}, std::atomic::Acquire);
    if slot == 0 {{
        if {lookup} != 0 or slot == 0 {{ std::builtin::trap(); }}
        std::builtin::atomicStore[usize](niaSlot{index}, slot, std::atomic::Release);
    }}
    let ptr = &slot as &{};
    (ptr.*)({})
}}"#,
            export.name,
            export.result.spelling(),
            pointer(export),
            args.join(", ")
        )
        .unwrap();
        probes.push(format!(
            "    slot = 0;\n    if {lookup} != 0 or slot == 0 {{ return false; }}"
        ));
    }
    writeln!(
        code,
        "pub fun isCompatible() bool {{\n    let mut slot: usize;\n{}\n    true\n}}",
        probes.join("\n")
    )
    .unwrap();
    Ok(code)
}

pub struct Imports(Vec<(SourcePath, Import)>);

impl Imports {
    pub fn resolve(map: &mut nia_driver::ModuleMap, target: TargetConfig) -> Result<Self, String> {
        let mut imports = Vec::new();
        let mut seen = BTreeSet::new();
        for path in map.root_paths_mut() {
            let file = Path::new(path.as_str());
            if file.extension().is_none_or(|ext| ext != "nialib") {
                continue;
            }
            let import =
                Library::open(file, target).map_err(|e| format!("{}: {e}", file.display()))?;
            if !seen.insert(import.library.identity()) {
                return Err(format!(
                    "duplicate native library {}",
                    import.library.identity()
                ));
            }
            // Generated declarations have no relative source imports. Their
            // identity follows the library series across installations. The
            // frontend fingerprints their contents separately.
            *path = SourcePath::with_identity(
                path.as_str(),
                format!("@nialib/{}/bindings.nia", import.library.identity()),
            );
            imports.push((path.clone(), import));
        }
        imports.sort_by_key(|(_, import)| import.library.identity());
        Ok(Self(imports))
    }

    pub fn install(&self, driver: &Driver) -> Result<(), String> {
        for (path, import) in &self.0 {
            driver
                .set_source_path(path.clone(), bindings(&import.library)?)
                .map_err(|e| format!("cannot install library bindings: {e:?}"))?;
        }
        Ok(())
    }

    pub fn link(&self, options: &mut LinkOptions) -> Result<(), String> {
        for (path, import) in &self.0 {
            let root = Path::new(path.as_str())
                .parent()
                .ok_or("missing library root")?;
            let input = match import.verified_link_input(root)? {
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
                    if matches!(
                        options.form,
                        Some(ExecutableForm::Static | ExecutableForm::StaticPie)
                    ) {
                        return Err("a shared Nia library requires a dynamic executable".into());
                    }
                    options
                        .form
                        .get_or_insert(ExecutableForm::Dynamic(Interpreter::Standard));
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
    mut request: CheckRequest,
    declaration: &Path,
    destination: &Path,
) -> Result<(), String> {
    let target = driver.config().artifact_target;
    let library = Library::declaration(declaration, target, |names| {
        driver.library_exports(&request, names)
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
    request
        .module_map
        .try_insert("niaProvider", request.entry_path.clone())?;
    request.entry_path = SourcePath::with_identity(
        stage.0.join("query.nia").to_string_lossy(),
        format!("@nialib/{}/query.nia", library.identity()),
    );
    driver
        .set_source_path(request.entry_path.clone(), provider(&library)?)
        .map_err(|e| format!("cannot install library query: {e:?}"))?;
    let request = nia_driver::EmitObjectRequest::new(request);
    let render = |error| nia_driver::render_driver_error(&error, None, None);
    match library.artifact_paths(&output) {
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
            link_shared(driver, &objects, &library, &stage.0, &image)?;
        }
    }
    library.seal(&output)?;
    fs::rename(output, root).map_err(|e| format!("cannot publish library: {e}"))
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
