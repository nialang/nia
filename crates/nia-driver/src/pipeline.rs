// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use nia_compiler_query::{
    BackendFunctionStats, CompileRequest, CompilerDatabase, RootScope, TimingMode,
    has_error_diagnostics, query_error_diagnostic,
};
use nia_diagnostic::Diagnostic;
use nia_loader_query::{LoadRequest, LoaderDatabase, SourceFrontendSnapshot, SourceInputManifest};
use nia_opt::OptimizationPolicy;
use nia_source::{SourceDatabase, SourceIdentity, SourcePath};
use nia_toolchain::ToolchainLayout;

use crate::{CheckedProgram, CodegenProgram, ProgramDiagnostic};

mod artifact_cache;
mod compilation;
mod contracts;
mod counters;
mod emission;
mod linking;
mod output;
mod requests;
mod sessions;

pub(crate) use output::ensure_output_directory;

pub use contracts::{
    CheckedProgramWithSourceManifest, DriverConfig, ExecutableCacheEnvironment,
    ExecutableCacheReference, ExecutableCacheRestore, LinkedExecutableWithSourceManifest,
    StaticArchiveCacheEnvironment, StaticArchiveCacheReference, StaticArchiveCacheRestore,
};
pub use requests::{
    CheckRequest, EmitLlvmRequest, EmitObjectRequest, LinkExecutableRequest, LinkTimeOptimization,
};

use counters::*;
use output::{object_file_name, write_output_file};
use sessions::{LoaderKey, SessionCompiler, SessionLoader};

/// Stateful compiler driver reusing source, loader, and compiler sessions.
#[derive(Debug)]
pub struct Driver {
    config: DriverConfig,
    sources: SourceDatabase,
    loader: std::sync::Arc<Mutex<Option<SessionLoader>>>,
    compiler: std::sync::Arc<Mutex<Option<SessionCompiler>>>,
    frontend_snapshot: Mutex<SourceFrontendSnapshot>,
    object_cache: Option<std::sync::Arc<crate::object_cache::PersistentObjectWorkProductCache>>,
    lto_module_cache:
        Option<std::sync::Arc<crate::object_cache::PersistentLtoModuleWorkProductCache>>,
    thin_lto_backend_cache_directory: Option<PathBuf>,
    link_cache: Option<std::sync::Arc<crate::executable_cache::PersistentLinkResultCache>>,
    archive_cache: Option<std::sync::Arc<crate::archive_cache::PersistentArchiveCache>>,
    #[cfg(test)]
    _test_resources: Option<nia_test_support::TestResourceSession<'static>>,
}

impl Driver {
    /// Creates a driver with default configuration for `toolchain`.
    pub fn new(toolchain: std::sync::Arc<ToolchainLayout>) -> Self {
        Self::with_config(DriverConfig::new(toolchain))
    }

    /// Creates a driver with explicit configuration and optional caches.
    pub fn with_config(config: DriverConfig) -> Self {
        let object_cache = config.artifact_cache_dir.as_ref().map(|path| {
            std::sync::Arc::new(crate::object_cache::PersistentObjectWorkProductCache::new(
                path.clone(),
            ))
        });
        let lto_module_cache = config.artifact_cache_dir.as_ref().map(|path| {
            std::sync::Arc::new(
                crate::object_cache::PersistentLtoModuleWorkProductCache::new(path.clone()),
            )
        });
        let thin_lto_backend_cache_directory = config.artifact_cache_dir.as_ref().map(|path| {
            let [first, second] = nia_toolchain::ToolchainIdentityFingerprint::current().parts();
            path.join("artifacts")
                .join("thin-lto-backends")
                .join(nia_compat::formats::THIN_LTO_BACKEND_CACHE.path_component)
                .join(format!("{first:016x}{second:016x}"))
        });
        let link_cache = config.artifact_cache_dir.as_ref().map(|path| {
            std::sync::Arc::new(crate::executable_cache::PersistentLinkResultCache::new(
                path.clone(),
            ))
        });
        let archive_cache = config.artifact_cache_dir.as_ref().map(|path| {
            std::sync::Arc::new(crate::archive_cache::PersistentArchiveCache::new(
                path.clone(),
            ))
        });
        Self {
            config,
            sources: SourceDatabase::new(),
            loader: std::sync::Arc::new(Mutex::new(None)),
            compiler: std::sync::Arc::new(Mutex::new(None)),
            frontend_snapshot: Mutex::default(),
            object_cache,
            lto_module_cache,
            thin_lto_backend_cache_directory,
            link_cache,
            archive_cache,
            #[cfg(test)]
            _test_resources: nia_test_support::acquire_test_resources_if_needed(
                nia_test_support::TestWorkload::Compiler,
            ),
        }
    }

    /// Returns the immutable driver configuration.
    pub fn config(&self) -> &DriverConfig {
        &self.config
    }

    /// Returns the source database owned by this driver.
    pub fn sources(&self) -> &SourceDatabase {
        &self.sources
    }

    #[cfg(test)]
    pub(crate) fn compiler_query_executions(&self, name: &str) -> usize {
        self.compiler
            .lock()
            .expect("driver compiler lock poisoned")
            .as_ref()
            .map(|compiler| {
                compiler
                    .database
                    .query_trace()
                    .expect("test compiler query trace")
                    .queries
                    .iter()
                    .filter(|query| query.frame.name == name)
                    .map(|query| query.stats.executions)
                    .sum()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn compiler_provider_demand_rounds(&self) -> u64 {
        self.compiler
            .lock()
            .expect("driver compiler lock poisoned")
            .as_ref()
            .map(|compiler| compiler.database.provider_demand_rounds())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn loader_and_compiler_share_query_session(&self) -> bool {
        let loader = self.loader.lock().expect("driver loader lock poisoned");
        let compiler = self.compiler.lock().expect("driver compiler lock poisoned");
        match (loader.as_ref(), compiler.as_ref()) {
            (Some(loader), Some(compiler)) => loader
                .database
                .query_session()
                .ptr_eq(&compiler.database.query_session()),
            _ => false,
        }
    }

    /// Writes each object of `objects` into `dir`, one file per codegen unit.
    pub fn write_native_objects(
        &self,
        objects: &ObjectArtifact,
        dir: &Path,
    ) -> DriverOutput<WrittenObjectArtifact> {
        if let Err(error) = ensure_output_directory(dir) {
            return DriverOutput::from_error(DriverError::Io {
                path: dir.to_path_buf(),
                operation: "create object output directory",
                error,
            });
        }
        let mut written = Vec::with_capacity(objects.link_inputs.len());
        for (index, input) in objects.link_inputs.as_slice().iter().enumerate() {
            let path = dir.join(object_file_name(index, &input.key));
            if let Err(error) = write_output_file(&path, &input.object.bytes) {
                return DriverOutput::from_error(DriverError::Io {
                    path,
                    operation: "write object file",
                    error,
                });
            }
            written.push(nia_codegen_llvm::IncrementalLinkInput {
                key: input.key.clone(),
                fingerprint: input.fingerprint,
                object: path,
            });
        }
        match nia_codegen_llvm::IncrementalLinkInputs::new(written) {
            Ok(link_inputs) => DriverOutput::success(WrittenObjectArtifact { link_inputs }),
            Err(error) => {
                DriverOutput::from_error(DriverError::InternalDiagnostic(Diagnostic::from(error)))
            }
        }
    }

    fn loader_database(
        &self,
        request: &CheckRequest,
        recover_declarations: bool,
    ) -> nia_query::QueryResult<LoaderDatabase> {
        let cpu_features = self.cpu_features().map_err(|error| {
            nia_query::QueryError::internal(format!(
                "could not determine the CPU features of the target: {error:?}"
            ))
        })?;
        let key = LoaderKey {
            entry_path: request.entry_path.clone(),
            module_map: request.module_map.clone(),
            target: self.config.artifact_target,
            cpu_features,
            profile: request.profile,
            compilation_mode: request.compilation_mode,
            runtime: request.runtime.clone(),
            recover_declarations,
            timings: request.timings,
        };
        let mut loader_guard = self
            .loader
            .lock()
            .map_err(|_| nia_query::QueryError::internal("driver loader state lock is poisoned"))?;
        let database = match &*loader_guard {
            Some(loader) if loader.key == key => loader.database.clone(),
            _ => {
                if key.timings.enabled() {
                    nia_timing::emit_counter("driver.loader_session.created", 1);
                }
                let snapshot =
                    std::mem::take(&mut *self.frontend_snapshot.lock().map_err(|_| {
                        nia_query::QueryError::internal("driver frontend snapshot lock is poisoned")
                    })?);
                let load_request = LoadRequest::from_source_path(key.entry_path.clone())
                    .with_module_map(key.module_map.clone())
                    .with_sources(self.sources.clone())
                    .with_frontend_snapshot(snapshot)
                    .with_target(key.target)
                    .with_cpu_features(key.cpu_features)
                    .with_profile(key.profile)
                    .with_compilation_mode(key.compilation_mode)
                    .with_runtime(key.runtime.clone())
                    .with_declaration_recovery(key.recover_declarations)
                    .with_timings(key.timings)
                    .with_toolchain_layout(std::sync::Arc::clone(&self.config.toolchain))
                    .with_frontend_cache_dir(self.config.artifact_cache_dir.clone())
                    .with_frontend_cache_verification(self.config.verify_frontend_cache);
                let database = LoaderDatabase::new(load_request)?;
                *loader_guard = Some(SessionLoader {
                    key,
                    database: database.clone(),
                });
                database
            }
        };
        drop(loader_guard);
        Ok(database)
    }

    /// Seeds the first loader session with immutable source facts from another driver.
    pub fn with_source_frontend(mut self, snapshot: SourceFrontendSnapshot) -> Self {
        self.frontend_snapshot = Mutex::new(snapshot);
        self
    }

    /// Captures reusable source facts from the current loader, if initialized.
    pub fn source_frontend_snapshot(&self) -> nia_query::QueryResult<SourceFrontendSnapshot> {
        let loader = self
            .loader
            .lock()
            .map_err(|_| nia_query::QueryError::internal("driver loader state lock is poisoned"))?;
        loader.as_ref().map_or_else(
            || Ok(SourceFrontendSnapshot::default()),
            |loader| loader.database.source_frontend_snapshot(),
        )
    }

    fn loader_query_trace(&self) -> nia_query::QueryResult<nia_query::QueryTrace> {
        let loader = self
            .loader
            .lock()
            .map_err(|_| nia_query::QueryError::internal("driver loader state lock is poisoned"))?;
        loader.as_ref().map_or_else(
            || Ok(nia_query::QueryTrace::default()),
            |loader| loader.database.query_trace(),
        )
    }
}

/// LLVM IR artifact and its semantic diagnostics/report.
#[derive(Debug, Clone, PartialEq)]
pub struct LlvmIrArtifact {
    /// Source snapshots for retained diagnostics.
    pub diagnostic_sources: crate::DiagnosticSources,
    /// Lowered LLVM modules.
    pub modules: Vec<nia_codegen_llvm::LlvmModuleOutput>,
    /// Effective optimization policy.
    pub optimization: OptimizationPolicy,
    /// Backend optimization changes.
    pub optimization_report: crate::BackendOptimizationReport,
    /// Warnings and non-fatal diagnostics.
    pub diagnostics: Vec<nia_compiler_query::ProgramDiagnostic>,
}

/// Native object artifact and incremental link inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectArtifact {
    /// Source snapshots for retained diagnostics.
    pub diagnostic_sources: crate::DiagnosticSources,
    /// In-memory object inputs keyed for incremental linking.
    pub link_inputs: nia_codegen_llvm::IncrementalLinkInputs<nia_codegen_llvm::NativeObject>,
    /// Effective optimization policy.
    pub optimization: OptimizationPolicy,
    /// Backend optimization changes.
    pub optimization_report: crate::BackendOptimizationReport,
    /// Warnings and non-fatal diagnostics.
    pub diagnostics: Vec<ProgramDiagnostic>,
}

#[derive(Debug, Clone, PartialEq)]
struct ObjectArtifactWithSourceManifest {
    artifact: ObjectArtifact,
    source_manifest: SourceInputManifest,
}

/// Native object artifact after writing inputs to filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenObjectArtifact {
    /// Path-based incremental link inputs.
    pub link_inputs: nia_codegen_llvm::IncrementalLinkInputs<PathBuf>,
}

/// Linked executable artifact and its cache identity.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutableArtifact {
    /// Source snapshots for retained diagnostics.
    pub diagnostic_sources: crate::DiagnosticSources,
    /// Output executable path.
    pub path: PathBuf,
    /// Effective optimization policy.
    pub optimization: OptimizationPolicy,
    /// Backend optimization changes.
    pub optimization_report: crate::BackendOptimizationReport,
    /// Warnings and non-fatal diagnostics.
    pub diagnostics: Vec<ProgramDiagnostic>,
    /// Cache identity installed with this artifact, when enabled.
    pub cache_reference: Option<ExecutableCacheReference>,
}

/// Static archive artifact and its cache identity.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticArchiveArtifact {
    /// Source snapshots for retained diagnostics.
    pub diagnostic_sources: crate::DiagnosticSources,
    /// Output archive path.
    pub path: PathBuf,
    /// Effective optimization policy.
    pub optimization: OptimizationPolicy,
    /// Backend optimization changes.
    pub optimization_report: crate::BackendOptimizationReport,
    /// Warnings and non-fatal diagnostics.
    pub diagnostics: Vec<ProgramDiagnostic>,
    /// Cache identity installed with this artifact, when enabled.
    pub cache_reference: Option<StaticArchiveCacheReference>,
}

/// Driver operation result, including structured failure categories.
#[derive(Debug)]
pub struct DriverOutput<T> {
    /// Successful artifact/program or structured driver failure.
    pub result: Result<T, DriverError>,
}

impl<T> DriverOutput<T> {
    fn map<U>(self, map: impl FnOnce(T) -> U) -> DriverOutput<U> {
        DriverOutput {
            result: self.result.map(map),
        }
    }

    fn success(value: T) -> Self {
        Self { result: Ok(value) }
    }

    fn from_error(error: DriverError) -> Self {
        Self { result: Err(error) }
    }

    fn from_check_diagnostics(program: CheckedProgram) -> Self {
        Self::from_error(DriverError::CheckDiagnostics(program))
    }

    fn from_codegen_diagnostics(program: CodegenProgram) -> Self {
        Self::from_error(DriverError::CodegenProgramDiagnostics(Box::new(program)))
    }
}

impl DriverError {
    /// Backend diagnostics for code in a module other than the entry name
    /// that module's source by its stable identity, the only source handle
    /// the backend program carries. Each identity is replaced by the path the
    /// module was loaded from, so the report reads and shows that file.
    pub(crate) fn codegen_diagnostics(
        mut diagnostics: Vec<Diagnostic>,
        graph: &nia_imports::ModuleGraphSnapshot,
    ) -> Self {
        let loaded = graph
            .modules()
            .map(|module| {
                (
                    module.path.identity_ref().normalized_path().to_owned(),
                    module.path.as_str().to_owned(),
                )
            })
            .collect::<HashMap<_, _>>();
        let resolve = |path: &mut Option<String>| {
            if let Some(current) = path
                && let Some(loaded_path) = loaded.get(current.as_str())
            {
                *current = loaded_path.clone();
            }
        };
        for diagnostic in &mut diagnostics {
            resolve(&mut diagnostic.source_path);
            for related in diagnostic.related.iter_mut() {
                resolve(&mut related.source_path);
            }
        }
        Self::CodegenDiagnostics(diagnostics)
    }
}

/// Failures produced by orchestration, tools, diagnostics, or artifact I/O.
#[derive(Debug)]
pub enum DriverError {
    /// Archive tool exited unsuccessfully.
    ArchiveStatus {
        /// Tool program name.
        program: String,
        /// Process exit status.
        status: std::process::ExitStatus,
        /// Bounded stdout captured from the tool.
        stdout: String,
        /// Bounded stderr captured from the tool.
        stderr: String,
    },
    /// Archive tool could not be started or read.
    ArchiveIo {
        /// Tool program name.
        program: String,
        /// Underlying I/O error.
        error: io::Error,
    },
    /// Archive configuration was rejected before execution.
    ArchiveConfig(nia_linker::LinkerConfigError),
    /// Semantic checking produced user diagnostics.
    CheckDiagnostics(CheckedProgram),
    /// Codegen preparation retained a checked program with diagnostics.
    CodegenProgramDiagnostics(Box<CodegenProgram>),
    /// Codegen preparation diagnostics without a codegen product.
    CodegenPreparationDiagnostics {
        diagnostic_sources: crate::DiagnosticSources,
        diagnostics: Vec<nia_compiler_query::ProgramDiagnostic>,
        suppressed_downstream: usize,
    },
    /// Backend codegen diagnostics.
    CodegenDiagnostics(Vec<Diagnostic>),
    /// Internal compiler diagnostic or ICE conversion.
    InternalDiagnostic(Diagnostic),
    /// Request shape cannot produce the requested artifact.
    InvalidArtifactRequest(String),
    /// Runtime startup selection is unsupported for the artifact target.
    Runtime(nia_toolchain::RuntimeSpecError),
    /// Filesystem operation failed while publishing an artifact.
    Io {
        /// Destination path.
        path: PathBuf,
        /// Operation description.
        operation: &'static str,
        /// Underlying I/O error.
        error: io::Error,
    },
    /// Linker exited unsuccessfully.
    LinkerStatus {
        /// Tool program name.
        program: String,
        /// Process exit status.
        status: std::process::ExitStatus,
        /// Bounded stdout captured from the tool.
        stdout: String,
        /// Bounded stderr captured from the tool.
        stderr: String,
    },
    /// Linker could not be started or read.
    LinkerIo {
        /// Tool program name.
        program: String,
        /// Underlying I/O error.
        error: io::Error,
    },
    /// Linker configuration was rejected before execution.
    LinkerConfig(nia_linker::LinkerConfigError),
    /// The toolchain lacks a readable import description the target needs.
    SystemImports(nia_toolchain::ToolchainLayoutError),
    /// A system import library could not be generated from its description.
    SystemImportLibrary {
        /// System library name.
        library: String,
        /// Generator failure.
        message: String,
    },
}

fn codegen_options(
    optimization: OptimizationPolicy,
    timings: TimingMode,
    toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    target: nia_target::TargetConfig,
    cpu: nia_target::CpuLevel,
	builtin_runtime : nia_codegen_llvm::BuiltinRuntime,
) -> nia_codegen_llvm::LlvmCodegenOptions {
    nia_codegen_llvm::LlvmCodegenOptions {
        optimization,
        timings,
        toolchain_identity,
        target,
        cpu,
		builtin_runtime,
    }
}
