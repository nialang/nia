// SPDX-License-Identifier: GPL-3.0-or-later
//! Link and archive workflows for driver-produced object artifacts.

use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

use super::emission::ObjectEmissionMode;
use super::output::{
    TempDir, ensure_output_directory, install_streamed_output, object_file_name, write_output_file,
};
use super::*;
use nia_linker::{ArchiveOptions, LinkOptions, LinkerFlavor, SystemImportLibrary};

const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
// Keep enough headroom for the executable path and Windows' command-line
// quoting. The hard CreateProcess limit is 32,768 UTF-16 code units.
const WINDOWS_RESPONSE_FILE_THRESHOLD: usize = 24 * 1024;

/// Owns the one linker response file needed when a Windows link command is
/// too long for CreateProcess. The linker consumes it while this guard lives.
#[derive(Debug)]
struct LinkerResponseFile {
    path: PathBuf,
    file: Option<fs::File>,
}

const MAX_RESPONSE_FILE_NAME_ATTEMPTS: usize = 128;

impl LinkerResponseFile {
    fn create(parent: &std::path::Path, arguments: &[String]) -> io::Result<Self> {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for _ in 0..MAX_RESPONSE_FILE_NAME_ATTEMPTS {
            let path = parent.join(format!(
                "nia-linker-{}-{}.rsp",
                std::process::id(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ));
            match Self::create_at(path, arguments) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique linker response-file name",
        ))
    }

    fn create_at(path: PathBuf, arguments: &[String]) -> io::Result<Self> {
        Self::create_at_with(path, |file| {
            file.write_all(windows_response_file_contents(arguments).as_bytes())?;
            file.flush()
        })
    }

    fn create_at_with(
        path: PathBuf,
        write_contents: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut owner = Self {
            path,
            file: Some(file),
        };
        let file = owner
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("new response file is closed"))?;
        write_contents(file)?;
        drop(owner.file.take());
        Ok(owner)
    }

    fn argument(&self) -> OsString {
        let mut argument = OsString::from("@");
        argument.push(&self.path);
        argument
    }
}

impl Drop for LinkerResponseFile {
    fn drop(&mut self) {
        drop(self.file.take());
        let mut delay = std::time::Duration::from_millis(10);
        for attempt in 0..5 {
            match fs::remove_file(&self.path) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(error) => {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "warning: could not remove Nia linker response file {}: {error}",
                        self.path.display()
                    );
                }
            }
        }
    }
}

struct BoundedToolProcess {
    status: std::process::ExitStatus,
    stdout: ToolStream,
    stderr: ToolStream,
}

#[derive(Default)]
struct ToolStream {
    bytes: Vec<u8>,
    truncated: bool,
}

impl ToolStream {
    fn diagnostic(&self) -> String {
        let mut output = String::from_utf8_lossy(&self.bytes).trim().to_owned();
        if self.truncated {
            output.push_str("\n[tool output truncated]");
        }
        output
    }
}

fn run_bounded_tool(command: &mut Command) -> io::Result<BoundedToolProcess> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    std::thread::scope(|scope| {
        let result = (|| {
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("link tool stdout pipe missing"))?;
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| io::Error::other("link tool stderr pipe missing"))?;
            let stdout_thread =
                std::thread::Builder::new().spawn_scoped(scope, || capture_tool_tail(stdout))?;
            let stderr_thread =
                std::thread::Builder::new().spawn_scoped(scope, || capture_tool_tail(stderr))?;
            let status = child.wait()?;
            // Join both readers before interpreting either failure.
            let stdout = stdout_thread.join();
            let stderr = stderr_thread.join();
            Ok(BoundedToolProcess {
                status,
                stdout: stdout
                    .map_err(|_| io::Error::other("link tool stdout reader failed"))??,
                stderr: stderr
                    .map_err(|_| io::Error::other("link tool stderr reader failed"))??,
            })
        })();
        if result.is_err() {
            // Scope exit joins any started reader; stop the child first so a
            // failed reader startup or wait cannot leave that join blocked.
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    })
}

fn capture_tool_tail(mut reader: impl Read) -> io::Result<ToolStream> {
    let mut stream = ToolStream::default();
    let mut buffer = [0u8; 8192];
    loop {
        let count = match reader.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Ok(stream);
        }
        let bytes = &buffer[..count];
        let excess = stream
            .bytes
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(MAX_TOOL_OUTPUT_BYTES);
        stream.truncated |= excess != 0;
        if excess != 0 {
            stream.bytes.drain(..excess);
        }
        stream.bytes.extend_from_slice(bytes);
    }
}

fn quote_windows_response_argument(argument: &str) -> String {
    let needs_quotes = argument.is_empty()
        || argument
            .chars()
            .any(|character| character.is_whitespace() || character == '"');
    if !needs_quotes {
        return argument.to_owned();
    }

    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            character => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(character);
                backslashes = 0;
            }
        }
    }
    // Backslashes before the closing quote must be doubled.
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

fn windows_response_file_contents(arguments: &[String]) -> String {
    let mut contents = arguments
        .iter()
        .map(|argument| quote_windows_response_argument(argument))
        .collect::<Vec<_>>()
        .join("\n");
    contents.push('\n');
    contents
}

fn windows_command_line_length(program: &str, arguments: &[String]) -> usize {
    quote_windows_response_argument(program)
        .encode_utf16()
        .count()
        + arguments
            .iter()
            .map(|argument| {
                1 + quote_windows_response_argument(argument)
                    .encode_utf16()
                    .count()
            })
            .sum::<usize>()
}

fn needs_windows_response_file(program: &str, arguments: &[String], flavor: LinkerFlavor) -> bool {
    flavor == LinkerFlavor::LldLink
        && windows_command_line_length(program, arguments) > WINDOWS_RESPONSE_FILE_THRESHOLD
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkResultReuse {
    Hit,
    Miss(LinkResultReuseMiss),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkResultReuseMiss {
    Disabled,
    Uncacheable,
    NotFound,
    Invalidated(nia_linker::LinkResultInvalidation),
    Corrupt,
    ReadError,
}

fn emit_link_result_reuse(timings: TimingMode, reuse: LinkResultReuse) {
    if !timings.enabled() {
        return;
    }
    let hit = u64::from(reuse == LinkResultReuse::Hit);
    nia_timing::emit_counter("link.result_reuse_hits", hit);
    nia_timing::emit_counter("link.result_reuse_misses", 1 - hit);
    for (name, reason) in [
        (
            "link.result_reuse_miss_disabled",
            LinkResultReuseMiss::Disabled,
        ),
        (
            "link.result_reuse_miss_uncacheable",
            LinkResultReuseMiss::Uncacheable,
        ),
        (
            "link.result_reuse_miss_not_found",
            LinkResultReuseMiss::NotFound,
        ),
        (
            "link.result_reuse_miss_corrupt",
            LinkResultReuseMiss::Corrupt,
        ),
        (
            "link.result_reuse_miss_read_error",
            LinkResultReuseMiss::ReadError,
        ),
    ] {
        nia_timing::emit_counter(name, u64::from(reuse == LinkResultReuse::Miss(reason)));
    }
    let invalidation = match reuse {
        LinkResultReuse::Miss(LinkResultReuseMiss::Invalidated(reasons)) => Some(reasons),
        _ => None,
    };
    nia_timing::emit_counter(
        "link.result_reuse_miss_invalidated",
        u64::from(invalidation.is_some()),
    );
    nia_timing::emit_counter(
        "link.result_invalidation_inputs",
        u64::from(invalidation.is_some_and(|reasons| reasons.inputs)),
    );
    nia_timing::emit_counter(
        "link.result_invalidation_toolchain",
        u64::from(invalidation.is_some_and(|reasons| reasons.toolchain)),
    );
    nia_timing::emit_counter(
        "link.result_invalidation_target",
        u64::from(invalidation.is_some_and(|reasons| reasons.target)),
    );
    nia_timing::emit_counter(
        "link.result_invalidation_linker",
        u64::from(invalidation.is_some_and(|reasons| reasons.linker)),
    );
    nia_timing::emit_counter(
        "link.result_invalidation_options",
        u64::from(invalidation.is_some_and(|reasons| reasons.options)),
    );
}

impl Driver {
    /// Links an executable from a checked request and writes it to `output`.
    pub fn link_executable(
        &self,
        request: LinkExecutableRequest,
    ) -> DriverOutput<ExecutableArtifact> {
        self.link_executable_with_source_manifest(request)
            .map(|output| output.artifact)
    }

    /// Links an executable while retaining the exact source manifest.
    pub fn link_executable_with_source_manifest(
        &self,
        request: LinkExecutableRequest,
    ) -> DriverOutput<LinkedExecutableWithSourceManifest> {
        let mut request = request;
        let timings = request.check.timings;
        let runtime = request.check.runtime.clone();
        if let Some(runtime) = runtime.source() {
            request.link_options.entry = Some(runtime.entry_point().linker_symbol().to_owned());
        }
        let preserved_symbols = runtime
            .source()
            .map(|runtime| runtime.entry_point().definition_name())
            .or(request.link_options.entry.as_deref())
            .into_iter()
            .collect::<Vec<_>>();
        let thin_lto_backend_cache_directory = if request.link_time_optimization
            == LinkTimeOptimization::Thin
        {
            match (
                self.config.artifact_cache_dir.as_deref(),
                self.thin_lto_backend_cache_directory.as_deref(),
            ) {
                (Some(root), Some(directory)) => {
                    if let Err(error) = crate::cache_fs::ensure_cache_directory(root, directory) {
                        return DriverOutput::from_error(DriverError::Io {
                            path: directory.to_path_buf(),
                            operation: "prepare ThinLTO backend cache namespace",
                            error,
                        });
                    }
                    Some(directory)
                }
                _ => None,
            }
        } else {
            None
        };
        let linkage_source_identity = request.check.entry_path.identity();
        let emission_mode = match request.link_time_optimization {
            LinkTimeOptimization::Off => ObjectEmissionMode::NoLto,
            LinkTimeOptimization::Thin => ObjectEmissionMode::Lto {
                lto_mode: nia_codegen_llvm::LtoMode::Thin,
                linkage_source_identity: &linkage_source_identity,
                preserved_symbols: &preserved_symbols,
                backend_cache_directory: thin_lto_backend_cache_directory,
                max_native_partitions: None,
            },
            LinkTimeOptimization::Full => ObjectEmissionMode::Lto {
                lto_mode: nia_codegen_llvm::LtoMode::Full,
                linkage_source_identity: &linkage_source_identity,
                preserved_symbols: &preserved_symbols,
                backend_cache_directory: None,
                max_native_partitions: None,
            },
        };
        let emission_stage = match request.link_time_optimization {
            LinkTimeOptimization::Off => "emit_native_objects",
            LinkTimeOptimization::Thin => "emit_thin_lto_objects",
            LinkTimeOptimization::Full => "emit_full_lto_objects",
        };
        let output = nia_timing::time_stage(
            timings,
            nia_timing::TimingLevel::Summary,
            emission_stage,
            || {
                self.emit_objects_with_source_manifest(
                    EmitObjectRequest {
                        check: request.check.with_runtime(runtime.clone()),
                    },
                    emission_mode,
                )
            },
        );
        let objects = match output.result {
            Ok(objects) => objects,
            Err(error) => return DriverOutput::from_error(error),
        };
        let linked = self.link_executable_from_objects(
            &objects.artifact,
            request.output,
            request.link_options,
            timings,
        );
        match linked.result {
            Ok(artifact) => DriverOutput::success(LinkedExecutableWithSourceManifest {
                artifact,
                source_manifest: objects.source_manifest,
            }),
            Err(error) => DriverOutput::from_error(error),
        }
    }

    /// Completes caller link options with the toolchain's inputs for the
    /// artifact target: the bundled LLD for discovery and the system import
    /// libraries, placed in `import_dir`. Cache checks and links must prepare
    /// options identically, so both use this; import paths are not identity.
    pub(super) fn prepare_link_options(
        &self,
        mut link_options: LinkOptions,
        import_dir: &std::path::Path,
    ) -> Result<(LinkOptions, Vec<nia_toolchain::ImportDescription>), DriverError> {
        // A discovered LLD falls back to the toolchain's bundled binary; an
        // explicit program is used as given.
        if link_options.linker.program.is_empty()
            && let Some(lld) = self.config.toolchain.bundled_lld()
        {
            link_options.linker = link_options
                .linker
                .clone()
                .with_bundled_program(lld.to_string_lossy());
        }
        let descriptions = self
            .config
            .toolchain
            .import_descriptions(self.config.artifact_target)
            .map_err(DriverError::SystemImports)?;
        let extension = match self.config.artifact_target.object_format() {
            nia_target::ObjectFormat::Coff => "lib",
            nia_target::ObjectFormat::MachO => "tbd",
            nia_target::ObjectFormat::Elf => "bin",
        };
        link_options.system_imports = descriptions
            .iter()
            .map(|description| {
                SystemImportLibrary::new(
                    description.library(),
                    import_dir.join(format!("{}.{}", description.library(), extension)),
                    description.contents(),
                )
            })
            .collect();
        Ok((link_options, descriptions))
    }

    /// Links an executable from already emitted object inputs.
    pub fn link_executable_from_objects(
        &self,
        objects: &ObjectArtifact,
        output: PathBuf,
        link_options: LinkOptions,
        timings: TimingMode,
    ) -> DriverOutput<ExecutableArtifact> {
        let temp = TempDir::new("nia_emit_exe");
        let (link_options, system_imports) =
            match self.prepare_link_options(link_options, temp.path()) {
                Ok(prepared) => prepared,
                Err(error) => return DriverOutput::from_error(error),
            };
        let link_fingerprint = match link_options.result_fingerprint(
            self.config.artifact_target,
            &objects.link_inputs,
            self.config.toolchain.identity().fingerprint(),
        ) {
            Ok(fingerprint) => fingerprint,
            Err(error) => return DriverOutput::from_error(DriverError::LinkerConfig(error)),
        };
        let reuse = match (&self.link_cache, link_fingerprint) {
            (None, _) => LinkResultReuse::Miss(LinkResultReuseMiss::Disabled),
            (Some(_), None) => LinkResultReuse::Miss(LinkResultReuseMiss::Uncacheable),
            (Some(cache), Some(fingerprint)) => match cache.restore(fingerprint, &output) {
                Ok(crate::executable_cache::LinkResultCacheLookup::Hit) => LinkResultReuse::Hit,
                Ok(crate::executable_cache::LinkResultCacheLookup::NotFound) => {
                    LinkResultReuse::Miss(LinkResultReuseMiss::NotFound)
                }
                Ok(crate::executable_cache::LinkResultCacheLookup::Invalidated(reasons)) => {
                    LinkResultReuse::Miss(LinkResultReuseMiss::Invalidated(reasons))
                }
                Ok(crate::executable_cache::LinkResultCacheLookup::Corrupt) => {
                    LinkResultReuse::Miss(LinkResultReuseMiss::Corrupt)
                }
                Err(_) => LinkResultReuse::Miss(LinkResultReuseMiss::ReadError),
            },
        };
        emit_link_result_reuse(timings, reuse);
        if reuse == LinkResultReuse::Hit {
            return DriverOutput::success(ExecutableArtifact {
                diagnostic_sources: objects.diagnostic_sources.clone(),
                path: output,
                optimization: objects.optimization,
                optimization_report: objects.optimization_report.clone(),
                diagnostics: objects.diagnostics.clone(),
                cache_reference: link_fingerprint.map(ExecutableCacheReference::from),
            });
        }
        let link_inputs = nia_timing::time_stage(
            timings,
            nia_timing::TimingLevel::Summary,
            "link_prepare_inputs",
            || {
                if let Err(error) = fs::create_dir_all(temp.path()) {
                    return Err(DriverError::Io {
                        path: temp.path().to_path_buf(),
                        operation: "create temporary object directory",
                        error,
                    });
                }
                write_system_imports(
                    self.config.artifact_target,
                    &system_imports,
                    &link_options.system_imports,
                )?;
                let mut link_inputs = Vec::with_capacity(objects.link_inputs.len());
                for (index, input) in objects.link_inputs.as_slice().iter().enumerate() {
                    let object_path = temp.path().join(object_file_name(index, &input.key));
                    if let Err(error) = write_output_file(&object_path, &input.object.bytes) {
                        return Err(DriverError::Io {
                            path: object_path,
                            operation: "write temporary object file",
                            error,
                        });
                    }
                    link_inputs.push(nia_codegen_llvm::IncrementalLinkInput {
                        key: input.key.clone(),
                        fingerprint: input.fingerprint,
                        object: object_path,
                    });
                }
                nia_codegen_llvm::IncrementalLinkInputs::new(link_inputs)
                    .map_err(|error| DriverError::InternalDiagnostic(Diagnostic::from(error)))
            },
        );
        let link_inputs = match link_inputs {
            Ok(inputs) => inputs,
            Err(error) => return DriverOutput::from_error(error),
        };
        if let Some(parent) = output.parent()
            && !parent.as_os_str().is_empty()
            && let Err(error) = ensure_output_directory(parent)
        {
            return DriverOutput::from_error(DriverError::Io {
                path: parent.to_path_buf(),
                operation: "create executable output directory",
                error,
            });
        }

        let invocation = match link_options.invocation(
            self.config.artifact_target,
            &link_inputs,
            output.clone(),
        ) {
            Ok(invocation) => invocation,
            Err(error) => return DriverOutput::from_error(DriverError::LinkerConfig(error)),
        };
        let response_file = if cfg!(windows)
            && link_options
                .linker
                .flavor_for(self.config.artifact_target)
                .is_ok_and(|flavor| {
                    needs_windows_response_file(&invocation.program, &invocation.args, flavor)
                }) {
            match LinkerResponseFile::create(temp.path(), &invocation.args) {
                Ok(response_file) => Some(response_file),
                Err(error) => {
                    return DriverOutput::from_error(DriverError::Io {
                        path: temp.path().to_path_buf(),
                        operation: "write linker response file",
                        error,
                    });
                }
            }
        } else {
            None
        };
        let command_args = if let Some(response_file) = &response_file {
            vec![response_file.argument()]
        } else {
            invocation.args.iter().map(OsString::from).collect()
        };
        let linker_output = nia_timing::time_stage(
            timings,
            nia_timing::TimingLevel::Summary,
            "link_invoke",
            || run_bounded_tool(Command::new(&invocation.program).args(&command_args)),
        );
        match linker_output {
            Ok(process) if process.status.success() => {
                let cache_reference = nia_timing::time_stage(
                    timings,
                    nia_timing::TimingLevel::Summary,
                    "link_publish_result",
                    || {
                        if let (Some(cache), Some(fingerprint)) =
                            (&self.link_cache, link_fingerprint)
                        {
                            let publish_error = cache.publish(fingerprint, &output).is_err();
                            if timings.enabled() {
                                nia_timing::emit_counter(
                                    "link.result_cache_publish_errors",
                                    u64::from(publish_error),
                                );
                            }
                            (!publish_error).then(|| ExecutableCacheReference::from(fingerprint))
                        } else {
                            None
                        }
                    },
                );
                DriverOutput::success(ExecutableArtifact {
                    diagnostic_sources: objects.diagnostic_sources.clone(),
                    path: output,
                    optimization: objects.optimization,
                    optimization_report: objects.optimization_report.clone(),
                    diagnostics: objects.diagnostics.clone(),
                    cache_reference,
                })
            }
            Ok(process) => DriverOutput::from_error(DriverError::LinkerStatus {
                program: invocation.program,
                status: process.status,
                stdout: process.stdout.diagnostic(),
                stderr: process.stderr.diagnostic(),
            }),
            Err(error) => DriverOutput::from_error(DriverError::LinkerIo {
                program: invocation.program,
                error,
            }),
        }
    }

    /// Archives already emitted objects into a static library.
    pub fn archive_static_library_from_objects(
        &self,
        objects: &ObjectArtifact,
        output: PathBuf,
        archive_options: ArchiveOptions,
    ) -> DriverOutput<StaticArchiveArtifact> {
        let archive_fingerprint = match archive_options.result_fingerprint(
            self.config.artifact_target,
            &objects.link_inputs,
            self.config.toolchain.identity().fingerprint(),
        ) {
            Ok(fingerprint) => fingerprint,
            Err(error) => return DriverOutput::from_error(DriverError::ArchiveConfig(error)),
        };
        if let Some(cache) = &self.archive_cache
            && matches!(
                cache.restore(archive_fingerprint, &output),
                Ok(crate::archive_cache::ArchiveCacheLookup::Hit)
            )
        {
            return DriverOutput::success(StaticArchiveArtifact {
                diagnostic_sources: objects.diagnostic_sources.clone(),
                path: output,
                optimization: objects.optimization,
                optimization_report: objects.optimization_report.clone(),
                diagnostics: objects.diagnostics.clone(),
                cache_reference: Some(StaticArchiveCacheReference::from(archive_fingerprint)),
            });
        }
        let temp = TempDir::new("nia_archive");
        if let Err(error) = fs::create_dir_all(temp.path()) {
            return DriverOutput::from_error(DriverError::Io {
                path: temp.path().to_path_buf(),
                operation: "create temporary archive directory",
                error,
            });
        }
        let mut inputs = Vec::with_capacity(objects.link_inputs.len());
        for (index, input) in objects.link_inputs.as_slice().iter().enumerate() {
            let object_path = temp.path().join(object_file_name(index, &input.key));
            if let Err(error) = write_output_file(&object_path, &input.object.bytes) {
                return DriverOutput::from_error(DriverError::Io {
                    path: object_path,
                    operation: "write temporary archive member",
                    error,
                });
            }
            inputs.push(object_path);
        }
        let temporary_archive = temp.path().join("output.a");
        let invocation = match archive_options.invocation(&inputs, temporary_archive.clone()) {
            Ok(invocation) => invocation,
            Err(error) => return DriverOutput::from_error(DriverError::ArchiveConfig(error)),
        };
        match run_bounded_tool(Command::new(&invocation.program).args(&invocation.args)) {
            Ok(process) if process.status.success() => {
                if let Err(error) = install_streamed_output(&temporary_archive, &output) {
                    return DriverOutput::from_error(DriverError::Io {
                        path: output,
                        operation: "install temporary static archive",
                        error,
                    });
                }
                let cache_reference = self.archive_cache.as_ref().and_then(|cache| {
                    cache
                        .publish(archive_fingerprint, &output)
                        .ok()
                        .map(|()| StaticArchiveCacheReference::from(archive_fingerprint))
                });
                DriverOutput::success(StaticArchiveArtifact {
                    diagnostic_sources: objects.diagnostic_sources.clone(),
                    path: output,
                    optimization: objects.optimization,
                    optimization_report: objects.optimization_report.clone(),
                    diagnostics: objects.diagnostics.clone(),
                    cache_reference,
                })
            }
            Ok(process) => DriverOutput::from_error(DriverError::ArchiveStatus {
                program: invocation.program,
                status: process.status,
                stdout: process.stdout.diagnostic(),
                stderr: process.stderr.diagnostic(),
            }),
            Err(error) => DriverOutput::from_error(DriverError::ArchiveIo {
                program: invocation.program,
                error,
            }),
        }
    }
}

// Writes each system import library at the path its link input names. COFF
// descriptions become short-import archives; Mach-O descriptions are already
// linker-readable text stubs and only need to be staged.
fn write_system_imports(
    target: nia_target::TargetConfig,
    descriptions: &[nia_toolchain::ImportDescription],
    libraries: &[SystemImportLibrary],
) -> Result<(), DriverError> {
    for (description, library) in descriptions.iter().zip(libraries) {
        let machine: nia_llvm::coff::CoffMachine = match (target.object_format(), target.arch()) {
            (nia_target::ObjectFormat::Coff, nia_target::Arch::X86_64) => {
                nia_llvm::coff::CoffMachine::Amd64
            }
            (nia_target::ObjectFormat::Coff, nia_target::Arch::Aarch64) => {
                nia_llvm::coff::CoffMachine::Arm64
            }
            (nia_target::ObjectFormat::MachO, _) => {
                write_output_file(library.path(), description.contents()).map_err(|error| {
                    DriverError::SystemImportLibrary {
                        library: description.library().to_string(),
                        message: error.to_string(),
                    }
                })?;
                continue;
            }
            _ => {
                return Err(DriverError::InternalDiagnostic(Diagnostic::from(
                    nia_ice::Ice::new(format!(
                        "target `{target}` has an import description but no import library format"
                    )),
                )));
            }
        };
        nia_llvm::coff::write_coff_import_library(description.contents(), machine, library.path())
            .map_err(|error| match error {
                nia_llvm::LlvmError::Error(message) => DriverError::SystemImportLibrary {
                    library: description.library().to_string(),
                    message,
                },
                nia_llvm::LlvmError::Ice(ice) => {
                    DriverError::InternalDiagnostic(Diagnostic::from(ice))
                }
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tool_process_tests {
    use super::*;
    use std::io::Write;

    #[test]
    #[ignore = "child process fixture"]
    fn tool_output_fixture() {
        let Ok(status) = std::env::var("NIA_DRIVER_TOOL_FIXTURE_STATUS") else {
            return;
        };
        let mut stdin = Vec::new();
        io::stdin().read_to_end(&mut stdin).unwrap();
        assert!(stdin.is_empty());
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        for _ in 0..128 {
            stdout.write_all(&[b'o'; 8192]).unwrap();
            stderr.write_all(&[b'e'; 8192]).unwrap();
        }
        stdout.write_all(b"stdout-final\n").unwrap();
        stderr.write_all(b"stderr-final\n").unwrap();
        stdout.flush().unwrap();
        stderr.flush().unwrap();
        std::process::exit(status.parse().unwrap());
    }

    #[test]
    fn tool_output_is_drained_and_bounded_on_success_and_failure() {
        let _resources =
            nia_test_support::acquire_test_resources(nia_test_support::TestWorkload::Compiler);
        for status in [0, 23] {
            let output = run_bounded_tool(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "pipeline::linking::tool_process_tests::tool_output_fixture",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("NIA_DRIVER_TOOL_FIXTURE_STATUS", status.to_string()),
            )
            .expect("run noisy tool fixture");
            assert_eq!(output.status.code(), Some(status));
            for (stream, ending) in [
                (output.stdout, "stdout-final"),
                (output.stderr, "stderr-final"),
            ] {
                assert_eq!(stream.bytes.len(), MAX_TOOL_OUTPUT_BYTES);
                assert!(stream.truncated);
                assert!(
                    stream
                        .diagnostic()
                        .ends_with(&format!("{ending}\n[tool output truncated]"))
                );
            }
        }
    }

    #[test]
    fn tool_output_truncation_distinguishes_exact_limit_from_overflow() {
        for length in [0, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_BYTES + 1] {
            let bytes = vec![b'x'; length];
            let stream = capture_tool_tail(bytes.as_slice()).unwrap();
            assert_eq!(stream.bytes.len(), length.min(MAX_TOOL_OUTPUT_BYTES));
            assert_eq!(stream.truncated, length > MAX_TOOL_OUTPUT_BYTES);
        }
    }

    #[test]
    fn tool_output_reader_retries_interruptions_and_propagates_errors() {
        struct InterruptedOnce(bool);
        impl Read for InterruptedOnce {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    b"tail".as_slice().read(buffer)
                }
            }
        }
        let stream = capture_tool_tail(InterruptedOnce(false).take(4)).unwrap();
        assert_eq!(stream.bytes, b"tail");
        assert!(!stream.truncated);

        struct FailedReader;
        impl Read for FailedReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        assert_eq!(
            capture_tool_tail(FailedReader).err().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}

#[cfg(test)]
mod response_file_tests {
    use super::*;
    use nia_test_support::test_dir;

    #[test]
    fn linker_response_file_lives_through_invocation_and_is_removed_by_its_owner() {
        let root = test_dir("driver-linker-response-file");
        let contents = vec!["object with spaces.obj".to_owned()];
        let response_file = LinkerResponseFile::create(&root, &contents)
            .expect("create owned linker response file");
        let path = response_file.path.clone();

        assert_eq!(
            fs::read_to_string(&path).expect("read response file"),
            windows_response_file_contents(&contents)
        );
        assert_eq!(response_file.argument(), {
            let mut argument = OsString::from("@");
            argument.push(&path);
            argument
        });
        assert!(
            path.is_file(),
            "linker input must remain while its owner lives"
        );

        drop(response_file);

        assert!(!path.exists(), "owner must remove its response file");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn linker_response_file_collision_preserves_the_existing_file() {
        let root = test_dir("driver-linker-response-collision");
        let path = root.join("existing.rsp");
        fs::write(&path, b"owned elsewhere").expect("write collision target");

        let error = LinkerResponseFile::create_at(path.clone(), &["replacement".to_owned()])
            .expect_err("response file must not replace an existing path");

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(path).unwrap(), b"owned elsewhere");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn linker_response_file_write_failure_removes_its_partial_file() {
        let root = test_dir("driver-linker-response-write-failure");
        let path = root.join("partial.rsp");

        let error = LinkerResponseFile::create_at_with(path.clone(), |file| {
            file.write_all(b"partial")?;
            Err(io::ErrorKind::BrokenPipe.into())
        })
        .expect_err("failed response-file writes must fail");

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(!path.exists(), "partial response file must be removed");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn windows_response_arguments_preserve_spaces_quotes_and_trailing_slashes() {
        let arguments = vec![
            "plain.obj".to_owned(),
            "path with spaces\\module.obj".to_owned(),
            "embedded\"quote".to_owned(),
            "trailing space\\".to_owned(),
            String::new(),
        ];

        assert_eq!(
            windows_response_file_contents(&arguments)
                .lines()
                .collect::<Vec<_>>(),
            [
                "plain.obj",
                "\"path with spaces\\module.obj\"",
                "\"embedded\\\"quote\"",
                "\"trailing space\\\\\"",
                "\"\"",
            ]
        );
    }

    #[test]
    fn only_large_coff_invocations_use_response_files() {
        let short = vec!["module.obj".to_owned()];
        let long = vec!["x".repeat(WINDOWS_RESPONSE_FILE_THRESHOLD)];

        assert!(!needs_windows_response_file(
            "lld-link.exe",
            &short,
            LinkerFlavor::LldLink,
        ));
        assert!(needs_windows_response_file(
            "lld-link.exe",
            &long,
            LinkerFlavor::LldLink,
        ));
        assert!(!needs_windows_response_file(
            "ld.lld",
            &long,
            LinkerFlavor::Lld,
        ));
    }
}
