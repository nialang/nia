// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed linker/archive invocation and incremental result identity.
//!
//! Cache identity is split into independently diagnosable input, toolchain,
//! target, tool, and option components. Executable links are cacheable only
//! when every external input can be represented by those components; opaque
//! sysroots, native libraries, and raw arguments deliberately disable reuse.
//!
//! The artifact target is not a link option. The driver passes its typed
//! target to every invocation and cache identity, and the target selects the
//! default flavor: LLD for its object format (`ld.lld` for ELF, `lld-link`
//! for COFF, `ld64.lld` for Mach-O). A generic discovered LLD is invoked with
//! an explicit `-flavor`; dedicated drivers such as `lld-link` use their own
//! command-line protocol. An explicit program keeps the object format's system
//! argument contract, and a flavor for another object format is rejected.
//! System `ld` is an explicit ELF flavor. Bare tool names resolve with the
//! host executable suffix, so a host never selects a foreign executable
//! exposed on `PATH`.
//!
//! Package inputs are compiled from source for the selected target, profile,
//! and the artifact's normal or test compilation mode. Object and executable results may be reused
//! through private, compiler-version-specific caches, but they are not a
//! library interchange format.

use std::{
    collections::HashSet,
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[cfg(target_os = "linux")]
use std::io::{Seek, SeekFrom};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use nia_backend_ir::{CodegenUnitKey, IncrementalLinkInputs};
use nia_query::{FingerprintDomain, QueryFingerprintBuilder};
use nia_target::{Arch, ObjectFormat, Os, TargetConfig};

const LINK_RESULT_FINGERPRINT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.link-result-components");

fn stream_chunk_len(remaining: u64, buffer_len: usize) -> usize {
    usize::try_from(remaining).map_or(buffer_len, |remaining| remaining.min(buffer_len))
}
const ARCHIVE_RESULT_FINGERPRINT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.archive-result-components");
const ARCHIVE_TOOLCHAIN_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.archive-toolchain");
const ARCHIVE_TARGET_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.archive-target");
const ARCHIVE_TOOL_DOMAIN: FingerprintDomain =
    FingerprintDomain::new(nia_compat::identities::ARCHIVE_TOOL.name);
const ARCHIVE_OPTIONS_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.archive-options");
const ARCHIVE_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new(nia_compat::identities::ARCHIVE_RESULT_CACHE_KEY.name);
const ARCHIVE_INPUTS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.archive-result-inputs");
const STATIC_ARCHIVE_LINK_INPUT_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.static-archive-link-input");
const STATIC_ARCHIVE_LINK_INPUTS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.static-archive-link-inputs");
const SYSTEM_IMPORT_LIBRARY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.system-import-library");
const LINK_RESULT_CACHE_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new(nia_compat::identities::LINK_RESULT_CACHE_KEY.name);
const LINK_RESULT_INPUTS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.link-result-inputs");
const LINK_RESULT_TOOLCHAIN_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.link-result-toolchain");
const LINK_RESULT_TARGET_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.link-result-target");
const LINK_RESULT_LINKER_DOMAIN: FingerprintDomain =
    FingerprintDomain::new(nia_compat::identities::LINK_RESULT_LINKER.name);
const LINK_RESULT_OPTIONS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.link-result-options");
const MAX_LD_SO_CONF_FILE_BYTES: usize = 1024 * 1024;
const MAX_LD_SO_CONF_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_LD_SO_CONF_FILES: usize = 1024;
const MAX_LD_SO_CONF_INCLUDE_ENTRIES: usize = 4096;

/// Stable identity for an executable link result or one of its components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkResultFingerprint([u64; 2]);

impl LinkResultFingerprint {
    /// Reconstructs a persisted fingerprint from two 64-bit lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(parts)
    }

    /// Returns the two lanes for persistence.
    pub const fn parts(self) -> [u64; 2] {
        self.0
    }
}

/// Stable logical link key derived from ordered codegen-unit identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkResultCacheKey([u64; 2]);

impl LinkResultCacheKey {
    /// Reconstructs a persisted cache key from two 64-bit lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(parts)
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0
    }
}

/// Independently comparable components of executable link identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkResultFingerprintComponents {
    /// Ordered codegen-unit and static-archive identities and contents.
    pub inputs: LinkResultFingerprint,
    /// Compiler/toolchain compatibility identity.
    pub toolchain: LinkResultFingerprint,
    /// Target triple, dynamic loader, and implicit target search paths.
    pub target: LinkResultFingerprint,
    /// Canonical linker path, bytes, and flavor.
    pub linker: LinkResultFingerprint,
    /// Structured invocation options owned by this crate.
    pub options: LinkResultFingerprint,
}

/// Complete cache identity for one executable link result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkResultFingerprintSet {
    /// Logical key shared by revisions of the same ordered input identities.
    pub cache_key: LinkResultCacheKey,
    /// Combined identity of every component.
    pub fingerprint: LinkResultFingerprint,
    /// Components retained for precise invalidation reporting.
    pub components: LinkResultFingerprintComponents,
}

/// Non-input components used to validate a previously described link environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkResultEnvironmentFingerprint {
    /// Toolchain identity component.
    pub toolchain: LinkResultFingerprint,
    /// Target environment component.
    pub target: LinkResultFingerprint,
    /// Linker executable component.
    pub linker: LinkResultFingerprint,
    /// Structured options component.
    pub options: LinkResultFingerprint,
}

impl LinkResultFingerprintSet {
    /// Combines a logical cache key and all independently stored components.
    pub fn new(cache_key: LinkResultCacheKey, components: LinkResultFingerprintComponents) -> Self {
        let mut builder = QueryFingerprintBuilder::new(LINK_RESULT_FINGERPRINT_DOMAIN);
        for component in [
            components.inputs,
            components.toolchain,
            components.target,
            components.linker,
            components.options,
        ] {
            for part in component.parts() {
                builder.write_u64(part);
            }
        }
        Self {
            cache_key,
            fingerprint: LinkResultFingerprint::from_parts(builder.finish().parts()),
            components,
        }
    }
}

/// Component-level reasons why a cached executable link result is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkResultInvalidation {
    /// Whether typed inputs changed.
    pub inputs: bool,
    /// Whether toolchain compatibility changed.
    pub toolchain: bool,
    /// Whether the target environment changed.
    pub target: bool,
    /// Whether linker identity changed.
    pub linker: bool,
    /// Whether structured options changed.
    pub options: bool,
}

impl LinkResultInvalidation {
    /// Compares cached and expected components.
    pub fn between(
        cached: LinkResultFingerprintComponents,
        expected: LinkResultFingerprintComponents,
    ) -> Self {
        Self {
            inputs: cached.inputs != expected.inputs,
            toolchain: cached.toolchain != expected.toolchain,
            target: cached.target != expected.target,
            linker: cached.linker != expected.linker,
            options: cached.options != expected.options,
        }
    }

    /// Returns the number of changed components.
    pub fn count(self) -> u32 {
        u32::from(self.inputs)
            + u32::from(self.toolchain)
            + u32::from(self.target)
            + u32::from(self.linker)
            + u32::from(self.options)
    }
}

/// Command-line protocol implemented by an executable linker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkerFlavor {
    /// GNU `ld` compatible command line.
    Gnu,
    /// LLVM `ld.lld` using the GNU-compatible command line.
    Lld,
    /// LLVM `lld-link` using the Windows COFF command line.
    LldLink,
    /// LLVM `ld64.lld` using the Darwin Mach-O command line.
    Ld64Lld,
    /// Reserved future in-process ELF linker.
    SelfHostedElf,
}

impl LinkerFlavor {
    /// LLD's linker for the target's object format, used when nothing is
    /// selected explicitly.
    pub const fn for_target(target: TargetConfig) -> Self {
        match target.object_format() {
            ObjectFormat::Elf => Self::Lld,
            ObjectFormat::Coff => Self::LldLink,
            ObjectFormat::MachO => Self::Ld64Lld,
        }
    }

    /// Argument contract assumed for an explicitly selected program: the
    /// system linker convention of the target's object format.
    const fn for_program(target: TargetConfig) -> Self {
        match target.object_format() {
            ObjectFormat::Elf => Self::Gnu,
            ObjectFormat::Coff => Self::LldLink,
            ObjectFormat::MachO => Self::Ld64Lld,
        }
    }

    /// Object format whose executables this flavor links.
    pub const fn object_format(self) -> ObjectFormat {
        match self {
            Self::Gnu | Self::Lld | Self::SelfHostedElf => ObjectFormat::Elf,
            Self::LldLink => ObjectFormat::Coff,
            Self::Ld64Lld => ObjectFormat::MachO,
        }
    }

    /// Whether the flavor is implemented by LLD, whose program is discovered.
    pub const fn is_lld(self) -> bool {
        self.lld_driver().is_some()
    }

    /// LLD driver name and `-flavor` value, for flavors implemented by LLD.
    const fn lld_driver(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Lld => Some(("ld.lld", "gnu")),
            Self::LldLink => Some(("lld-link", "link")),
            Self::Ld64Lld => Some(("ld64.lld", "darwin")),
            Self::Gnu | Self::SelfHostedElf => None,
        }
    }
}

impl std::fmt::Display for LinkerFlavor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Gnu => "gnu",
            Self::Lld => "lld",
            Self::LldLink => "lld-link",
            Self::Ld64Lld => "ld64.lld",
            Self::SelfHostedElf => "self-hosted-elf",
        })
    }
}

/// How an ELF executable is loaded. Each form carries only what it uses, so
/// no option combination describes an executable that cannot exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutableForm {
    /// Position independent with no interpreter: the kernel maps it at a
    /// random base and its own startup applies the relocations. The default.
    StaticPie,
    /// Linked at a fixed address with no interpreter and no relocations.
    Static,
    /// Position independent and loaded by an interpreter, which relocates it
    /// and resolves its shared libraries.
    Dynamic(Interpreter),
}

impl ExecutableForm {
    /// Stable user-facing spelling, accepted by `--executable`.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::StaticPie => "static-pie",
            Self::Static => "static",
            Self::Dynamic(_) => "dynamic",
        }
    }
}

/// Program interpreter of a dynamic executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interpreter {
    /// The target's standard loader; a native link asks the host for its own.
    Standard,
    /// An exact loader path.
    Path(String),
}

/// Per-library override for static or dynamic search behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryLinkMode {
    /// Follow the enclosing executable form.
    Default,
    /// Search only static libraries for this and following libraries.
    Static,
    /// Search only dynamic libraries; valid only for dynamic executables.
    Dynamic,
}

/// One native library name and its search-mode selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLibrary {
    /// Linker library name, without the `-l` prefix.
    pub name: String,
    /// Search mode applied before this library.
    pub mode: LibraryLinkMode,
}

impl NativeLibrary {
    /// Creates a library following the enclosing link mode.
    pub fn default(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: LibraryLinkMode::Default,
        }
    }

    /// Creates a library selected from static archives.
    pub fn static_(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: LibraryLinkMode::Static,
        }
    }

    /// Creates a library selected from dynamic libraries.
    pub fn dynamic(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: LibraryLinkMode::Dynamic,
        }
    }
}

/// Executable linker program and command-line flavor.
///
/// Both are resolved against the artifact target when a link is described:
/// an unset flavor follows the target, and an empty program discovers LLD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutableLinker {
    /// Program name or path; empty discovers the flavor's LLD driver.
    pub program: String,
    /// Explicit command-line protocol, or `None` to follow the target.
    pub flavor: Option<LinkerFlavor>,
    bundled_program: Option<String>,
}

impl Default for ExecutableLinker {
    /// Selects `NIA_LINKER` when set, otherwise LLD for the target.
    fn default() -> Self {
        let program = env::var("NIA_LINKER").unwrap_or_default();
        Self::with_program(program)
    }
}

/// A verified input to a shared image, in dependency order. On COFF a
/// shared input is the import library, never the DLL itself.
pub enum ImageDependency {
    Archive(PathBuf),
    Shared(PathBuf),
}

// PE timestamps must not depend on wall time. Discard unreachable sections,
// but keep distinct function addresses even for identical machine code.
// lld-link would otherwise fold them in images linked without /DEBUG.
const COFF_IMAGE_OPTIONS: [&str; 3] = ["/TIMESTAMP:0", "/OPT:REF", "/OPT:NOICF"];

impl ExecutableLinker {
    /// Plans a freestanding Nia image with a single public bootstrap symbol.
    pub fn shared_plan(
        &self,
        target: TargetConfig,
        output: &Path,
        scratch: &Path,
        query: &str,
        objects: &IncrementalLinkInputs<PathBuf>,
        dependencies: &[ImageDependency],
    ) -> Result<SharedLinkPlan, LinkerConfigError> {
        let resolved = self.resolve(target)?;
        let mut args = resolved.driver_args;
        let mut version_script = None;
        let name = output.file_name().unwrap_or_default().to_string_lossy();
        let path = output.to_string_lossy();
        match target.os() {
            Os::Windows => {
                args.extend(COFF_IMAGE_OPTIONS.map(str::to_owned));
                args.extend([
                    "/dll".into(),
                    "/noentry".into(),
                    "/nodefaultlib".into(),
                    format!("/export:{query}"),
                    format!("/out:{path}"),
                    format!("/implib:{}", output.with_extension("lib").display()),
                ]);
            }
            Os::Linux => {
                let script = scratch.join("exports.map");
                args.extend([
                    "-shared".into(),
                    "-z".into(),
                    "defs".into(),
                    "-soname".into(),
                    name.into_owned(),
                    format!("--version-script={}", script.display()),
                    "-o".into(),
                    path.into_owned(),
                ]);
                version_script = Some((script, format!("{{ global: {query}; local: *; }};\n")));
            }
            Os::Macos => {
                let version = target
                    .minimum_os_version()
                    .expect("Darwin minimum")
                    .to_string();
                args.extend([
                    "-dylib".into(),
                    "-arch".into(),
                    if target.arch() == Arch::Aarch64 {
                        "arm64"
                    } else {
                        "x86_64"
                    }
                    .into(),
                    "-platform_version".into(),
                    "macos".into(),
                    version.clone(),
                    version,
                    "-install_name".into(),
                    format!("@rpath/{name}"),
                    "-exported_symbol".into(),
                    format!("_{query}"),
                    "-o".into(),
                    path.into_owned(),
                ]);
            }
        }
        if dependencies
            .iter()
            .any(|input| matches!(input, ImageDependency::Shared(_)))
        {
            match target.os() {
                Os::Linux => args.extend(["-rpath".into(), "$ORIGIN".into()]),
                Os::Macos => args.extend(["-rpath".into(), "@loader_path".into()]),
                Os::Windows => {}
            }
        }
        args.extend(
            objects
                .as_slice()
                .iter()
                .map(|input| input.object.to_string_lossy().into_owned()),
        );
        args.extend(dependencies.iter().map(|dependency| match dependency {
            ImageDependency::Archive(path) | ImageDependency::Shared(path) => {
                path.to_string_lossy().into_owned()
            }
        }));
        Ok(SharedLinkPlan {
            invocation: LinkerInvocation {
                flavor: resolved.flavor,
                program: resolved.program,
                args,
            },
            version_script,
        })
    }

    /// Selects an explicit program using its target's system argument
    /// contract: GNU for ELF, `lld-link` for COFF, `ld64.lld` for Mach-O.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            flavor: None,
            bundled_program: None,
        }
    }

    /// Selects an explicit program and command-line flavor.
    pub fn with_program_and_flavor(program: impl Into<String>, flavor: LinkerFlavor) -> Self {
        Self {
            program: program.into(),
            flavor: Some(flavor),
            bundled_program: None,
        }
    }

    /// Selects a flavor whose program is discovered: `NIA_LLD`, then the
    /// bundled LLD, then the flavor's LLD driver on `PATH`.
    pub fn with_flavor(flavor: LinkerFlavor) -> Self {
        Self::with_program_and_flavor(String::new(), flavor)
    }

    /// Supplies a package-provided fallback for LLD discovery.
    pub fn with_bundled_program(mut self, program: impl Into<String>) -> Self {
        self.bundled_program = Some(program.into());
        self
    }

    /// Resolves a version probe using the same program and LLD driver selection
    /// as executable linking, including explicit and bundled overrides.
    pub fn version_invocation(
        &self,
        target: TargetConfig,
    ) -> Result<LinkerInvocation, LinkerConfigError> {
        let resolved = self.resolve(target)?;
        let mut args = resolved.driver_args;
        args.push("--version".to_owned());
        Ok(LinkerInvocation {
            flavor: resolved.flavor,
            program: resolved.program,
            args,
        })
    }

    /// Resolves the flavor for `target`, rejecting a flavor for another
    /// object format.
    pub fn flavor_for(&self, target: TargetConfig) -> Result<LinkerFlavor, LinkerConfigError> {
        let flavor = match self.flavor {
            Some(flavor) => flavor,
            None if self.program.is_empty() => LinkerFlavor::for_target(target),
            None => LinkerFlavor::for_program(target),
        };
        if flavor.object_format() != target.object_format() {
            return Err(LinkerConfigError::IncompatibleFlavor { flavor, target });
        }
        Ok(flavor)
    }
}

/// Static archive tool program selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveTool {
    /// Explicit program name/path, or empty to discover `llvm-ar` then `ar`.
    pub program: String,
}

impl ArchiveTool {
    /// Selects `NIA_AR` when set, otherwise automatic discovery.
    pub fn native() -> Self {
        if let Ok(program) = env::var("NIA_AR")
            && !program.is_empty()
        {
            return Self::with_program(program);
        }
        Self {
            program: String::new(),
        }
    }

    /// Selects an explicit archive tool program.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn resolve(&self) -> Result<String, LinkerConfigError> {
        if !self.program.is_empty() {
            return find_program_on_path(&self.program).ok_or_else(|| {
                LinkerConfigError::ArchiveToolNotFound {
                    program: self.program.clone(),
                }
            });
        }
        for program in ["llvm-ar", "ar"] {
            if let Some(found) = find_program_on_path(program) {
                return Ok(found);
            }
        }
        Err(LinkerConfigError::ArchiveToolNotFound {
            program: "llvm-ar or ar".to_string(),
        })
    }
}

/// Stable identity for a static archive result or one of its components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArchiveFingerprint([u64; 2]);

impl ArchiveFingerprint {
    /// Reconstructs a persisted fingerprint from two 64-bit lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(parts)
    }

    /// Returns the two lanes for persistence.
    pub const fn parts(self) -> [u64; 2] {
        self.0
    }
}

/// Stable logical archive key derived from ordered codegen-unit identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArchiveCacheKey([u64; 2]);

impl ArchiveCacheKey {
    /// Reconstructs a persisted cache key from two 64-bit lanes.
    pub const fn from_parts(parts: [u64; 2]) -> Self {
        Self(parts)
    }

    /// Returns the two lanes for persistence and cache paths.
    pub const fn parts(self) -> [u64; 2] {
        self.0
    }
}

/// Independently comparable components of static archive identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFingerprintComponents {
    /// Ordered codegen-unit identities and contents.
    pub inputs: ArchiveFingerprint,
    /// Compiler/toolchain compatibility identity.
    pub toolchain: ArchiveFingerprint,
    /// Target architecture, OS, and ABI.
    pub target: ArchiveFingerprint,
    /// Canonical archive-tool path and bytes.
    pub tool: ArchiveFingerprint,
    /// Deterministic archive protocol and compiler version.
    pub options: ArchiveFingerprint,
}

/// Complete cache identity for one static archive result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFingerprintSet {
    /// Logical key shared by revisions of the same ordered member identities.
    pub cache_key: ArchiveCacheKey,
    /// Combined identity of every component.
    pub fingerprint: ArchiveFingerprint,
    /// Components retained for precise invalidation reporting.
    pub components: ArchiveFingerprintComponents,
}

impl ArchiveFingerprintSet {
    /// Combines a logical cache key and all independently stored components.
    pub fn new(cache_key: ArchiveCacheKey, components: ArchiveFingerprintComponents) -> Self {
        let mut builder = QueryFingerprintBuilder::new(ARCHIVE_RESULT_FINGERPRINT_DOMAIN);
        for component in [
            components.inputs,
            components.toolchain,
            components.target,
            components.tool,
            components.options,
        ] {
            for part in component.parts() {
                builder.write_u64(part);
            }
        }
        Self {
            cache_key,
            fingerprint: finish_archive_fingerprint(builder),
            components,
        }
    }
}

/// Component-level reasons why a cached static archive is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveInvalidation {
    /// Whether typed member inputs changed.
    pub inputs: bool,
    /// Whether toolchain compatibility changed.
    pub toolchain: bool,
    /// Whether target identity changed.
    pub target: bool,
    /// Whether archive-tool identity changed.
    pub tool: bool,
    /// Whether deterministic archive options changed.
    pub options: bool,
}

impl ArchiveInvalidation {
    /// Compares cached and expected components.
    pub fn between(
        cached: ArchiveFingerprintComponents,
        expected: ArchiveFingerprintComponents,
    ) -> Self {
        Self {
            inputs: cached.inputs != expected.inputs,
            toolchain: cached.toolchain != expected.toolchain,
            target: cached.target != expected.target,
            tool: cached.tool != expected.tool,
            options: cached.options != expected.options,
        }
    }

    /// Returns the number of changed components.
    pub fn count(self) -> u32 {
        u32::from(self.inputs)
            + u32::from(self.toolchain)
            + u32::from(self.target)
            + u32::from(self.tool)
            + u32::from(self.options)
    }
}

/// Non-input components used to validate a static archive environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveEnvironmentFingerprint {
    /// Toolchain identity component.
    pub toolchain: ArchiveFingerprint,
    /// Target identity component.
    pub target: ArchiveFingerprint,
    /// Archive-tool executable component.
    pub tool: ArchiveFingerprint,
    /// Deterministic options component.
    pub options: ArchiveFingerprint,
}

/// Archive-tool selection for deterministic static archives. The artifact
/// target is supplied by the caller that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOptions {
    /// Archive tool used to materialize the result.
    pub tool: ArchiveTool,
}

impl Default for ArchiveOptions {
    fn default() -> Self {
        Self {
            tool: ArchiveTool::native(),
        }
    }
}

impl ArchiveOptions {
    /// Overrides archive-tool discovery.
    pub fn with_tool(mut self, tool: ArchiveTool) -> Self {
        self.tool = tool;
        self
    }

    /// Fingerprints the toolchain, target, resolved tool bytes, and deterministic options.
    pub fn environment_fingerprint(
        &self,
        target: TargetConfig,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<ArchiveEnvironmentFingerprint, LinkerConfigError> {
        let program = self.tool.resolve()?;
        let program_path =
            PathBuf::from(&program)
                .canonicalize()
                .map_err(|error| LinkerConfigError::Io {
                    path: PathBuf::from(&program),
                    error,
                })?;
        let toolchain = native_toolchain(ARCHIVE_TOOLCHAIN_DOMAIN, toolchain_identity);
        let mut target_component = QueryFingerprintBuilder::new(ARCHIVE_TARGET_DOMAIN);
        target_component.write_str(&target.name());
        let mut tool = QueryFingerprintBuilder::new(ARCHIVE_TOOL_DOMAIN);
        tool.write_str(&program_path.to_string_lossy());
        write_fingerprint_file(&mut tool, &program_path).map_err(|error| {
            LinkerConfigError::Io {
                path: program_path.clone(),
                error,
            }
        })?;
        let mut options = QueryFingerprintBuilder::new(ARCHIVE_OPTIONS_DOMAIN);
        options.write_str(nia_compat::COMPILER_VERSION);
        options.write_str("rcsD");
        Ok(ArchiveEnvironmentFingerprint {
            toolchain: finish_archive_fingerprint(toolchain),
            target: finish_archive_fingerprint(target_component),
            tool: finish_archive_fingerprint(tool),
            options: finish_archive_fingerprint(options),
        })
    }

    /// Computes complete result identity from ordered typed inputs and the environment.
    pub fn result_fingerprint<T>(
        &self,
        target: TargetConfig,
        inputs: &IncrementalLinkInputs<T>,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<ArchiveFingerprintSet, LinkerConfigError> {
        let environment = self.environment_fingerprint(target, toolchain_identity)?;
        let mut cache_key = QueryFingerprintBuilder::new(ARCHIVE_CACHE_KEY_DOMAIN);
        cache_key.write_u64(inputs.len() as u64);
        let mut input_component = QueryFingerprintBuilder::new(ARCHIVE_INPUTS_DOMAIN);
        input_component.write_u64(inputs.len() as u64);
        for input in inputs.as_slice() {
            write_codegen_unit_key(&mut cache_key, &input.key);
            write_codegen_unit_key(&mut input_component, &input.key);
            for part in input.fingerprint.parts() {
                input_component.write_u64(part);
            }
        }
        Ok(ArchiveFingerprintSet::new(
            ArchiveCacheKey::from_parts(cache_key.finish().parts()),
            ArchiveFingerprintComponents {
                inputs: finish_archive_fingerprint(input_component),
                toolchain: environment.toolchain,
                target: environment.target,
                tool: environment.tool,
                options: environment.options,
            },
        ))
    }

    /// Tests whether non-input components still describe the current environment.
    pub fn matches_result_environment(
        &self,
        target: TargetConfig,
        expected: ArchiveFingerprintComponents,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<bool, LinkerConfigError> {
        let current = self.environment_fingerprint(target, toolchain_identity)?;
        Ok(current.toolchain == expected.toolchain
            && current.target == expected.target
            && current.tool == expected.tool
            && current.options == expected.options)
    }

    /// Builds a deterministic `rcsD` archive invocation preserving input order.
    pub fn invocation(
        &self,
        inputs: &[PathBuf],
        output: PathBuf,
    ) -> Result<ArchiveInvocation, LinkerConfigError> {
        let program = self.tool.resolve()?;
        let mut args = Vec::with_capacity(inputs.len() + 2);
        args.push("rcsD".to_string());
        args.push(output.to_string_lossy().into_owned());
        args.extend(
            inputs
                .iter()
                .map(|input| input.to_string_lossy().into_owned()),
        );
        Ok(ArchiveInvocation { program, args })
    }
}

/// Fully resolved archive-tool process invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveInvocation {
    /// Archive-tool executable path.
    pub program: String,
    /// Ordered command-line arguments.
    pub args: Vec<String>,
}

/// Structured executable-link configuration and external inputs.
///
/// The artifact target is not an option: the caller that owns it passes it to
/// every operation, and it selects the default flavor and argument contract.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkOptions {
    /// Executable linker selection.
    pub linker: ExecutableLinker,
    /// Optional entry symbol passed with `-e`.
    pub entry: Option<String>,
    /// ELF executable form, or `None` for the target's default. COFF and
    /// Mach-O executables have one form each and reject an explicit choice.
    pub form: Option<ExecutableForm>,
    /// Optional external sysroot.
    pub sysroot: Option<String>,
    /// Explicit native library search paths.
    pub library_paths: Vec<String>,
    /// Runtime search paths embedded in the result.
    pub rpaths: Vec<String>,
    /// Native libraries searched by the linker.
    pub libraries: Vec<NativeLibrary>,
    /// Typed static archive inputs with content fingerprints.
    pub static_archives: Vec<StaticArchiveLinkInput>,
    /// Import libraries of the system libraries the toolchain sources import.
    pub system_imports: Vec<SystemImportLibrary>,
    /// Opaque trailing linker arguments.
    pub raw_args: Vec<String>,
}

/// Static archive input split into logical identity, physical path, and content identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticArchiveLinkInput {
    package: String,
    name: String,
    path: PathBuf,
    fingerprint: LinkResultFingerprint,
}

impl StaticArchiveLinkInput {
    /// Captures archive content from an in-memory byte slice.
    ///
    /// `package` and `name` participate in logical cache identity; `path` is
    /// used only for invocation, allowing relocation without invalidation.
    pub fn from_bytes(
        package: impl Into<String>,
        name: impl Into<String>,
        path: impl Into<PathBuf>,
        bytes: &[u8],
    ) -> Self {
        let mut fingerprint = QueryFingerprintBuilder::new(STATIC_ARCHIVE_LINK_INPUT_DOMAIN);
        fingerprint.write_bytes(bytes);
        Self {
            package: package.into(),
            name: name.into(),
            path: path.into(),
            fingerprint: finish_link_fingerprint(fingerprint),
        }
    }

    /// Fingerprints exactly `length` bytes from an already opened archive.
    /// A short read or trailing growth byte is rejected so callers can avoid a
    /// whole-archive allocation without weakening link-result identity.
    pub fn from_reader(
        package: impl Into<String>,
        name: impl Into<String>,
        path: impl Into<PathBuf>,
        reader: &mut impl Read,
        length: u64,
    ) -> io::Result<Self> {
        let mut fingerprint = QueryFingerprintBuilder::new(STATIC_ARCHIVE_LINK_INPUT_DOMAIN);
        let mut writer = fingerprint.bytes_writer(length);
        stream_fingerprint_bytes(reader, &mut writer, length)?;
        writer.finish()?;
        Ok(Self {
            package: package.into(),
            name: name.into(),
            path: path.into(),
            fingerprint: finish_link_fingerprint(fingerprint),
        })
    }

    /// Returns the physical archive path used in linker invocation.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Import library generated from a toolchain import description.
///
/// Identity is the library name and description contents; `path` is where the
/// caller writes the generated library and is used only for invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemImportLibrary {
    library: String,
    path: PathBuf,
    fingerprint: LinkResultFingerprint,
}

impl SystemImportLibrary {
    /// Describes the library generated from `description` at `path`.
    pub fn new(library: impl Into<String>, path: impl Into<PathBuf>, description: &[u8]) -> Self {
        let mut fingerprint = QueryFingerprintBuilder::new(SYSTEM_IMPORT_LIBRARY_DOMAIN);
        fingerprint.write_bytes(description);
        Self {
            library: library.into(),
            path: path.into(),
            fingerprint: finish_link_fingerprint(fingerprint),
        }
    }

    /// Returns the physical library path used in linker invocation.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn stream_fingerprint_bytes(
    reader: &mut impl Read,
    writer: &mut nia_query::QueryFingerprintBytesWriter<'_>,
    length: u64,
) -> io::Result<()> {
    let mut buffer = [0; 64 * 1024];
    let mut remaining = length;
    while remaining != 0 {
        let chunk_len = stream_chunk_len(remaining, buffer.len());
        reader.read_exact(&mut buffer[..chunk_len])?;
        writer.write_chunk(&buffer[..chunk_len])?;
        remaining -= chunk_len as u64;
    }
    let mut trailing = [0; 1];
    if reader.read(&mut trailing)? != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file grew while it was fingerprinted",
        ));
    }
    Ok(())
}

fn write_fingerprint_file(
    fingerprint: &mut QueryFingerprintBuilder,
    path: &Path,
) -> io::Result<()> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut writer = fingerprint.bytes_writer(length);
    stream_fingerprint_bytes(&mut file, &mut writer, length)?;
    writer.finish()
}

impl LinkOptions {
    fn effective_entry(&self, target: TargetConfig) -> &str {
        self.entry.as_deref().unwrap_or_else(|| {
            if target.object_format() == ObjectFormat::MachO {
                "_main"
            } else {
                "_start"
            }
        })
    }

    /// Computes complete executable-link identity when every external input is tracked.
    ///
    /// Returns `None` when a sysroot, native library, raw argument, unreadable
    /// linker, or unresolvable linker path prevents complete identity. Callers
    /// must execute the link without persistent result reuse in that case.
    pub fn result_fingerprint<T>(
        &self,
        target: TargetConfig,
        inputs: &IncrementalLinkInputs<T>,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<Option<LinkResultFingerprintSet>, LinkerConfigError> {
        let Some(environment) = self.result_environment_fingerprint(target, toolchain_identity)?
        else {
            return Ok(None);
        };
        let mut cache_key = QueryFingerprintBuilder::new(LINK_RESULT_CACHE_KEY_DOMAIN);
        cache_key.write_u64(inputs.len() as u64);
        let mut input_component = QueryFingerprintBuilder::new(LINK_RESULT_INPUTS_DOMAIN);
        input_component.write_u64(inputs.len() as u64);
        for input in inputs.as_slice() {
            write_codegen_unit_key(&mut cache_key, &input.key);
            write_codegen_unit_key(&mut input_component, &input.key);
            for part in input.fingerprint.parts() {
                input_component.write_u64(part);
            }
        }
        self.write_static_archive_inputs(&mut cache_key, false);
        self.write_static_archive_inputs(&mut input_component, true);

        Ok(Some(LinkResultFingerprintSet::new(
            LinkResultCacheKey::from_parts(cache_key.finish().parts()),
            LinkResultFingerprintComponents {
                inputs: finish_link_fingerprint(input_component),
                toolchain: environment.toolchain,
                target: environment.target,
                linker: environment.linker,
                options: environment.options,
            },
        )))
    }

    /// Fingerprints the ordered static archive inputs independently of objects
    /// for callers restoring a link result before preparing code generation.
    pub fn static_archive_inputs_fingerprint(&self) -> Option<LinkResultFingerprint> {
        if self.static_archives.is_empty() {
            return None;
        }
        let mut builder = QueryFingerprintBuilder::new(STATIC_ARCHIVE_LINK_INPUTS_DOMAIN);
        self.write_static_archive_inputs(&mut builder, true);
        Some(finish_link_fingerprint(builder))
    }

    fn write_static_archive_inputs(&self, builder: &mut QueryFingerprintBuilder, contents: bool) {
        builder.write_u64(self.static_archives.len() as u64);
        for archive in &self.static_archives {
            builder.write_str(&archive.package);
            builder.write_str(&archive.name);
            if contents {
                for part in archive.fingerprint.parts() {
                    builder.write_u64(part);
                }
            }
        }
    }

    /// Tests whether cached non-input components still match the current environment.
    pub fn matches_result_environment(
        &self,
        target: TargetConfig,
        expected: LinkResultFingerprintComponents,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<bool, LinkerConfigError> {
        let Some(current) = self.result_environment_fingerprint(target, toolchain_identity)? else {
            return Ok(false);
        };
        Ok(current.toolchain == expected.toolchain
            && current.target == expected.target
            && current.linker == expected.linker
            && current.options == expected.options)
    }

    /// Computes non-input identity when the environment is fully observable.
    ///
    /// Returns `None` under the same conservative conditions as
    /// [`Self::result_fingerprint`].
    pub fn result_environment_fingerprint(
        &self,
        target: TargetConfig,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) -> Result<Option<LinkResultEnvironmentFingerprint>, LinkerConfigError> {
        if self.sysroot.is_some() || !self.libraries.is_empty() || !self.raw_args.is_empty() {
            return Ok(None);
        }
        let linker = self.linker.resolve(target)?;
        let Some(linker_path) = resolved_linker_path(&linker.program) else {
            return Ok(None);
        };
        let toolchain = native_toolchain(LINK_RESULT_TOOLCHAIN_DOMAIN, toolchain_identity);
        let mut target_component = QueryFingerprintBuilder::new(LINK_RESULT_TARGET_DOMAIN);
        target_component.write_str(&target.name());
        let form = self.form_for(target)?;
        if form == Some(ExecutableForm::Dynamic(Interpreter::Standard)) {
            write_optional_string(
                &mut target_component,
                dynamic_linker_for_target(target)?.as_deref(),
            );
        }
        write_strings(
            &mut target_component,
            &self.default_library_paths_for_linker(target, &linker),
        );
        target_component.write_u64(self.system_imports.len() as u64);
        for import in &self.system_imports {
            target_component.write_str(&import.library);
            for part in import.fingerprint.parts() {
                target_component.write_u64(part);
            }
        }

        let mut linker_component = QueryFingerprintBuilder::new(LINK_RESULT_LINKER_DOMAIN);
        linker_component.write_str(&linker_path.to_string_lossy());
        if write_fingerprint_file(&mut linker_component, &linker_path).is_err() {
            return Ok(None);
        }
        linker_component.write_u8(linker_flavor_tag(linker.flavor));

        let mut options = QueryFingerprintBuilder::new(LINK_RESULT_OPTIONS_DOMAIN);
        options.write_str(nia_compat::COMPILER_VERSION);
        write_optional_string(&mut options, Some(self.effective_entry(target)));
        write_executable_form(&mut options, form.as_ref());
        if target.object_format() == ObjectFormat::Coff {
            options.write_str("coff-timestamp");
            options.write_u64(0);
        }
        write_strings(&mut options, &self.library_paths);
        write_strings(&mut options, &self.rpaths);

        Ok(Some(LinkResultEnvironmentFingerprint {
            toolchain: finish_link_fingerprint(toolchain),
            target: finish_link_fingerprint(target_component),
            linker: finish_link_fingerprint(linker_component),
            options: finish_link_fingerprint(options),
        }))
    }

    /// Replaces opaque linker arguments, which disable result caching.
    pub fn with_raw_args(mut self, args: Vec<String>) -> Self {
        self.raw_args = args;
        self
    }

    /// Overrides executable-linker selection.
    pub fn with_linker(mut self, linker: ExecutableLinker) -> Self {
        self.linker = linker;
        self
    }

    /// Selects the ELF executable form.
    pub fn with_form(mut self, form: ExecutableForm) -> Self {
        self.form = Some(form);
        self
    }

    /// Resolves the executable form for `target` and checks that every option
    /// is meaningful for it. ELF defaults to static-pie; other object formats
    /// have one form each and return `None`.
    pub fn form_for(
        &self,
        target: TargetConfig,
    ) -> Result<Option<ExecutableForm>, LinkerConfigError> {
        if target.object_format() != ObjectFormat::Elf {
            return match &self.form {
                None => Ok(None),
                Some(form) => Err(LinkerConfigError::FormUnavailable {
                    form: form.name(),
                    target,
                }),
            };
        }
        let form = self.form.clone().unwrap_or(ExecutableForm::StaticPie);
        if !matches!(form, ExecutableForm::Dynamic(_)) {
            // Shared libraries exist only for an executable an interpreter loads.
            let dynamic_option = if !self.rpaths.is_empty() {
                Some("--rpath")
            } else if self
                .libraries
                .iter()
                .any(|library| library.mode == LibraryLinkMode::Dynamic)
            {
                Some("a dynamic library")
            } else {
                None
            };
            if let Some(option) = dynamic_option {
                return Err(LinkerConfigError::RequiresDynamicExecutable {
                    option,
                    form: form.name(),
                });
            }
        }
        Ok(Some(form))
    }

    /// Appends a native library search path.
    pub fn add_library_path(mut self, path: impl Into<String>) -> Self {
        self.library_paths.push(path.into());
        self
    }

    /// Appends a runtime library search path.
    pub fn add_rpath(mut self, path: impl Into<String>) -> Self {
        self.rpaths.push(path.into());
        self
    }

    /// Appends a native library following the enclosing link mode.
    pub fn add_library(mut self, library: impl Into<String>) -> Self {
        self.libraries.push(NativeLibrary::default(library));
        self
    }

    /// Appends a native library forced to static search.
    pub fn add_static_library(mut self, library: impl Into<String>) -> Self {
        self.libraries.push(NativeLibrary::static_(library));
        self
    }

    /// Appends a native library forced to dynamic search.
    pub fn add_dynamic_library(mut self, library: impl Into<String>) -> Self {
        self.libraries.push(NativeLibrary::dynamic(library));
        self
    }

    /// Replaces the import libraries of the target's system libraries.
    pub fn with_system_imports(mut self, imports: Vec<SystemImportLibrary>) -> Self {
        self.system_imports = imports;
        self
    }

    /// Replaces typed static archive inputs.
    pub fn with_static_archives(mut self, archives: Vec<StaticArchiveLinkInput>) -> Self {
        self.static_archives = archives;
        self
    }

    /// Builds a resolved linker process invocation for ordered typed inputs.
    pub fn invocation(
        &self,
        target: TargetConfig,
        inputs: &IncrementalLinkInputs<PathBuf>,
        output: PathBuf,
    ) -> Result<LinkerInvocation, LinkerConfigError> {
        let linker = self.linker.resolve(target)?;
        let mut invocation = match linker.flavor {
            LinkerFlavor::Gnu | LinkerFlavor::Lld => {
                self.gnu_like_invocation(target, &linker, inputs, output)?
            }
            LinkerFlavor::LldLink => {
                self.form_for(target)?;
                self.coff_invocation(target, &linker, inputs, output)
            }
            LinkerFlavor::Ld64Lld => {
                self.form_for(target)?;
                self.macho_invocation(target, &linker, inputs, output)
            }
            LinkerFlavor::SelfHostedElf => {
                return Err(LinkerConfigError::UnsupportedFlavor(linker.flavor));
            }
        };
        invocation.args.splice(0..0, linker.driver_args);
        Ok(invocation)
    }

    fn gnu_like_invocation(
        &self,
        target: TargetConfig,
        linker: &ResolvedLinker,
        inputs: &IncrementalLinkInputs<PathBuf>,
        output: PathBuf,
    ) -> Result<LinkerInvocation, LinkerConfigError> {
        // `form_for` is `Some` for every ELF target.
        let form = self.form_for(target)?.unwrap_or(ExecutableForm::StaticPie);
        let mut args = Vec::new();
        if let Some(sysroot) = &self.sysroot {
            args.push(format!("--sysroot={sysroot}"));
        }
        args.push("-e".to_string());
        args.push(self.effective_entry(target).to_string());
        if let Some(emulation) = gnu_emulation_for_target(target) {
            args.push("-m".to_string());
            args.push(emulation.to_string());
        }
        args.extend(
            inputs
                .as_slice()
                .iter()
                .map(|input| input.object.to_string_lossy().into_owned()),
        );
        args.extend(
            self.static_archives
                .iter()
                .map(|archive| archive.path.to_string_lossy().into_owned()),
        );
        match &form {
            ExecutableForm::StaticPie => {
                args.extend(["-static", "-pie", "--no-dynamic-linker"].map(str::to_string));
                // Startup applies RELR as well as REL/RELA; only LLD's GNU
                // flavor is known to support packing them.
                if linker.flavor == LinkerFlavor::Lld {
                    args.extend(["-z", "pack-relative-relocs"].map(str::to_string));
                }
            }
            ExecutableForm::Static => args.push("-static".to_string()),
            ExecutableForm::Dynamic(_) => args.push("-pie".to_string()),
        }
        // Position-independent code never needs a writable text segment.
        args.extend(["-z", "text"].map(str::to_string));
        // Objects give every function and data object a section of its own;
        // keep only those the entry and the retained definitions reach.
        args.push("--gc-sections".to_string());
        for path in self.default_library_paths_for_linker(target, linker) {
            args.push("-L".to_string());
            args.push(path);
        }
        for path in &self.library_paths {
            args.push("-L".to_string());
            args.push(path.clone());
        }
        for rpath in &self.rpaths {
            args.push("-rpath".to_string());
            args.push(rpath.clone());
        }
        let dynamic = matches!(form, ExecutableForm::Dynamic(_));
        self.push_gnu_like_libraries(dynamic, &mut args);
        if let ExecutableForm::Dynamic(interpreter) = &form {
            let path = match interpreter {
                Interpreter::Standard => dynamic_linker_for_target(target)?
                    .ok_or(LinkerConfigError::NoStandardInterpreter { target })?,
                Interpreter::Path(path) => path.clone(),
            };
            args.push("--dynamic-linker".to_string());
            args.push(path);
        }
        args.extend(self.raw_args.iter().cloned());
        args.push("-o".to_string());
        args.push(output.to_string_lossy().into_owned());
        Ok(LinkerInvocation {
            flavor: linker.flavor,
            program: linker.program.clone(),
            args,
        })
    }

    // Every maintained COFF target is a Windows console program.
    fn coff_invocation(
        &self,
        target: TargetConfig,
        linker: &ResolvedLinker,
        inputs: &IncrementalLinkInputs<PathBuf>,
        output: PathBuf,
    ) -> LinkerInvocation {
        let mut args = vec!["/NOLOGO".to_string()];
        args.extend(COFF_IMAGE_OPTIONS.map(str::to_owned));
        args.push(format!("/ENTRY:{}", self.effective_entry(target)));
        args.push("/SUBSYSTEM:CONSOLE".to_string());
        args.extend(
            inputs
                .as_slice()
                .iter()
                .map(|input| input.object.to_string_lossy().into_owned()),
        );
        args.extend(
            self.static_archives
                .iter()
                .map(|archive| archive.path.to_string_lossy().into_owned()),
        );
        for path in self.default_library_paths_for_linker(target, linker) {
            args.push(format!("/LIBPATH:{path}"));
        }
        for path in &self.library_paths {
            args.push(format!("/LIBPATH:{path}"));
        }
        for library in &self.libraries {
            args.push(format!("/DEFAULTLIB:{}", library.name));
        }
        args.extend(
            self.system_imports
                .iter()
                .map(|import| import.path.to_string_lossy().into_owned()),
        );
        args.extend(self.raw_args.iter().cloned());
        args.push(format!("/OUT:{}", output.to_string_lossy()));
        LinkerInvocation {
            flavor: linker.flavor,
            program: linker.program.clone(),
            args,
        }
    }

    fn macho_invocation(
        &self,
        target: TargetConfig,
        linker: &ResolvedLinker,
        inputs: &IncrementalLinkInputs<PathBuf>,
        output: PathBuf,
    ) -> LinkerInvocation {
        let arch = match target.arch() {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "arm64",
            Arch::X86 => unreachable!("i686 is not a maintained Mach-O target"),
        };
        let version = target
            .minimum_os_version()
            .expect("maintained Mach-O targets have a minimum OS version")
            .to_string();
        let mut args = vec![
            "-arch".to_string(),
            arch.to_string(),
            "-platform_version".to_string(),
            "macos".to_string(),
            version.clone(),
            version,
            "-e".to_string(),
            self.effective_entry(target).to_string(),
            "-pie".to_string(),
            // Keep only the code and data the entry and the retained
            // definitions reach.
            "-dead_strip".to_string(),
        ];
        args.extend(
            inputs
                .as_slice()
                .iter()
                .map(|input| input.object.to_string_lossy().into_owned()),
        );
        args.extend(
            self.static_archives
                .iter()
                .map(|archive| archive.path.to_string_lossy().into_owned()),
        );
        args.extend(
            self.system_imports
                .iter()
                .map(|import| import.path.to_string_lossy().into_owned()),
        );
        if let Some(sysroot) = &self.sysroot {
            args.push("-syslibroot".to_string());
            args.push(sysroot.clone());
        }
        for path in &self.library_paths {
            args.push("-L".to_string());
            args.push(path.clone());
        }
        for rpath in &self.rpaths {
            args.push("-rpath".to_string());
            args.push(rpath.clone());
        }
        for library in &self.libraries {
            args.push("-l".to_string());
            args.push(library.name.clone());
        }
        if target.arch() == Arch::Aarch64 {
            args.push("-adhoc_codesign".to_string());
        }
        args.extend(self.raw_args.iter().cloned());
        args.push("-o".to_string());
        args.push(output.to_string_lossy().into_owned());
        LinkerInvocation {
            flavor: linker.flavor,
            program: linker.program.clone(),
            args,
        }
    }

    // Libraries follow the executable's search mode unless one selects its
    // own; the mode is restored afterwards so trailing inputs are unaffected.
    fn push_gnu_like_libraries(&self, dynamic: bool, args: &mut Vec<String>) {
        let default_flag = if dynamic { "-Bdynamic" } else { "-Bstatic" };
        let flag = |mode| match mode {
            LibraryLinkMode::Default => default_flag,
            LibraryLinkMode::Static => "-Bstatic",
            LibraryLinkMode::Dynamic => "-Bdynamic",
        };
        let mut current = default_flag;
        for library in &self.libraries {
            let wanted = flag(library.mode);
            if wanted != current {
                args.push(wanted.to_string());
                current = wanted;
            }
            args.push("-l".to_string());
            args.push(library.name.clone());
        }
        if current != default_flag {
            args.push(default_flag.to_string());
        }
    }

    fn default_library_paths_for_linker(
        &self,
        target: TargetConfig,
        linker: &ResolvedLinker,
    ) -> Vec<String> {
        match linker.flavor {
            // LLD has no built-in search path; supply the host system's own
            // only when it is the target.
            LinkerFlavor::Lld if self.sysroot.is_none() && TargetConfig::host() == Some(target) => {
                native_linux_library_paths()
            }
            // COFF links name every system library by path, so no platform
            // SDK is searched.
            _ => Vec::new(),
        }
    }
}

// GNU linkers default to their own architecture's emulation; the 32-bit x86
// target is commonly linked by an x86_64 linker.
fn gnu_emulation_for_target(target: TargetConfig) -> Option<&'static str> {
    (target.arch() == Arch::X86).then_some("elf_i386")
}

fn resolved_linker_path(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    let resolved = if path.components().count() > 1 {
        path.to_path_buf()
    } else {
        PathBuf::from(find_program_on_path(program)?)
    };
    resolved.canonicalize().ok()
}

// A direct restore can bypass codegen and its per-object fingerprints.
// Bind both restore paths to the same object layout as fresh emission.
fn native_toolchain(
    domain: FingerprintDomain,
    identity: nia_toolchain::ToolchainIdentityFingerprint,
) -> QueryFingerprintBuilder {
    let mut builder = QueryFingerprintBuilder::new(domain);
    for part in identity.parts() {
        builder.write_u64(part);
    }
    builder.write_str(nia_compat::abi::OBJECT_SECTION_LAYOUT);
    builder
}

fn finish_link_fingerprint(builder: QueryFingerprintBuilder) -> LinkResultFingerprint {
    LinkResultFingerprint::from_parts(builder.finish().parts())
}

fn finish_archive_fingerprint(builder: QueryFingerprintBuilder) -> ArchiveFingerprint {
    ArchiveFingerprint::from_parts(builder.finish().parts())
}

fn write_codegen_unit_key(builder: &mut QueryFingerprintBuilder, key: &CodegenUnitKey) {
    match key {
        CodegenUnitKey::SourceModule {
            source_identity,
            ordinal,
        } => {
            builder.write_u8(0);
            builder.write_str(source_identity.normalized_path());
            builder.write_u64(u64::from(*ordinal));
        }
        CodegenUnitKey::CompilerBuiltins => builder.write_u8(1),
        CodegenUnitKey::LinkageUnit {
            source_identity,
            ordinal,
        } => {
            builder.write_u8(2);
            builder.write_str(source_identity.normalized_path());
            builder.write_u64(u64::from(*ordinal));
        }
    }
}

fn write_optional_string(builder: &mut QueryFingerprintBuilder, value: Option<&str>) {
    match value {
        Some(value) => {
            builder.write_u8(1);
            builder.write_str(value);
        }
        None => builder.write_u8(0),
    }
}

fn write_strings(builder: &mut QueryFingerprintBuilder, values: &[String]) {
    builder.write_u64(values.len() as u64);
    for value in values {
        builder.write_str(value);
    }
}

fn write_executable_form(builder: &mut QueryFingerprintBuilder, form: Option<&ExecutableForm>) {
    match form {
        None => builder.write_u8(0),
        Some(ExecutableForm::StaticPie) => builder.write_u8(1),
        Some(ExecutableForm::Static) => builder.write_u8(2),
        Some(ExecutableForm::Dynamic(Interpreter::Standard)) => builder.write_u8(3),
        Some(ExecutableForm::Dynamic(Interpreter::Path(path))) => {
            builder.write_u8(4);
            builder.write_str(path);
        }
    }
}

const fn linker_flavor_tag(flavor: LinkerFlavor) -> u8 {
    match flavor {
        LinkerFlavor::Gnu => 0,
        LinkerFlavor::Lld => 1,
        LinkerFlavor::SelfHostedElf => 2,
        LinkerFlavor::LldLink => 3,
        LinkerFlavor::Ld64Lld => 4,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedLinker {
    program: String,
    flavor: LinkerFlavor,
    /// Leading arguments that select the flavor of a discovered LLD.
    driver_args: Vec<String>,
}

impl ExecutableLinker {
    fn resolve(&self, target: TargetConfig) -> Result<ResolvedLinker, LinkerConfigError> {
        let flavor = self.flavor_for(target)?;
        if !self.program.is_empty() {
            // An explicit program implements the flavor's contract itself.
            return Ok(ResolvedLinker {
                program: self.program.clone(),
                flavor,
                driver_args: Vec::new(),
            });
        }
        let Some((driver, lld_flavor)) = flavor.lld_driver() else {
            return match flavor {
                LinkerFlavor::Gnu => Ok(ResolvedLinker {
                    program: "ld".to_string(),
                    flavor,
                    driver_args: Vec::new(),
                }),
                _ => Err(LinkerConfigError::UnsupportedFlavor(flavor)),
            };
        };
        // The generic LLD executable accepts a leading `-flavor`. Named
        // drivers select their own protocol from the executable name; in
        // particular, lld-link treats `-flavor` as an input path.
        let program = resolve_lld_program(flavor, driver, self.bundled_program.as_deref())?;
        let driver_args = if flavor == LinkerFlavor::LldLink && is_named_lld_link_driver(&program) {
            Vec::new()
        } else {
            vec!["-flavor".to_string(), lld_flavor.to_string()]
        };
        Ok(ResolvedLinker {
            program,
            flavor,
            driver_args,
        })
    }
}

fn is_named_lld_link_driver(program: &str) -> bool {
    Path::new(program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("lld-link"))
}

/// Inputs to a shared link, including the ELF export policy when required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedLinkPlan {
    /// Process to run after staging any auxiliary inputs.
    pub invocation: LinkerInvocation,
    /// Scratch path and contents of the linker's version script.
    pub version_script: Option<(PathBuf, String)>,
}

/// Fully resolved linker process invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkerInvocation {
    /// Resolved argument dialect, also used to select response file syntax.
    pub flavor: LinkerFlavor,
    /// Linker executable path.
    pub program: String,
    /// Ordered command-line arguments.
    pub args: Vec<String>,
}

/// Failure while resolving a linker, archive tool, or target runtime metadata.
#[derive(Debug)]
pub enum LinkerConfigError {
    /// An explicitly selected archive tool was not found.
    ArchiveToolNotFound {
        /// Requested program name/path.
        program: String,
    },
    /// A filesystem or executable inspection operation failed.
    Io {
        /// Path involved in the operation.
        path: PathBuf,
        /// Underlying I/O error.
        error: io::Error,
    },
    /// A file expected to contain a supported ELF image was malformed.
    InvalidElf {
        /// ELF path.
        path: PathBuf,
    },
    /// The requested linker flavor could not be discovered.
    LinkerNotFound {
        /// Requested command-line flavor.
        flavor: LinkerFlavor,
        /// Program searched for.
        program: String,
    },
    /// The flavor is reserved but has no invocation implementation.
    UnsupportedFlavor(LinkerFlavor),
    /// The flavor links a different object format than the target uses.
    IncompatibleFlavor {
        /// Selected command-line flavor.
        flavor: LinkerFlavor,
        /// Artifact target.
        target: TargetConfig,
    },
    /// An executable form was selected for a target with only one form.
    FormUnavailable {
        /// Selected form.
        form: &'static str,
        /// Artifact target.
        target: TargetConfig,
    },
    /// An option only a dynamic executable can use was given for another form.
    RequiresDynamicExecutable {
        /// Offending option.
        option: &'static str,
        /// Selected form.
        form: &'static str,
    },
    /// The target defines no standard interpreter for a dynamic executable.
    NoStandardInterpreter {
        /// Artifact target.
        target: TargetConfig,
    },
}

impl std::fmt::Display for LinkerConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ArchiveToolNotFound { program } => {
                write!(f, "archive tool `{program}` was not found")
            }
            Self::Io { path, error } => {
                write!(f, "failed to inspect `{}`: {error}", path.display())
            }
            Self::InvalidElf { path } => write!(f, "`{}` is not a valid ELF file", path.display()),
            Self::LinkerNotFound { flavor, program } => {
                write!(f, "linker `{program}` for flavor `{flavor}` was not found")
            }
            Self::UnsupportedFlavor(flavor) => {
                write!(f, "linker flavor `{flavor}` is not implemented")
            }
            Self::IncompatibleFlavor { flavor, target } => write!(
                f,
                "linker flavor `{flavor}` cannot link executables for target `{target}`; \
                 expected `{}`",
                LinkerFlavor::for_target(*target)
            ),
            Self::FormUnavailable { form, target } => write!(
                f,
                "target `{target}` has one executable form; `{form}` cannot be selected"
            ),
            Self::RequiresDynamicExecutable { option, form } => write!(
                f,
                "{option} requires a dynamic executable, but the executable is `{form}`"
            ),
            Self::NoStandardInterpreter { target } => write!(
                f,
                "target `{target}` has no standard interpreter; select one with `--interpreter`"
            ),
        }
    }
}

impl std::error::Error for LinkerConfigError {}

fn resolve_lld_program(
    flavor: LinkerFlavor,
    driver: &str,
    bundled_program: Option<&str>,
) -> Result<String, LinkerConfigError> {
    if let Ok(program) = env::var("NIA_LLD")
        && !program.is_empty()
    {
        return Ok(program);
    }
    if let Some(program) = bundled_program
        && is_executable_file(Path::new(program))
    {
        return Ok(program.to_string());
    }
    find_program_on_path(driver).ok_or_else(|| LinkerConfigError::LinkerNotFound {
        flavor,
        program: driver.to_string(),
    })
}

fn find_program_on_path(program: &str) -> Option<String> {
    let program_path = Path::new(program);
    if program_path.components().count() > 1 {
        return is_executable_file(program_path).then(|| program.to_string());
    }
    // Bare names use the host executable suffix, so a Linux host never
    // selects a foreign `.exe` that happens to be reachable through PATH. A
    // dot does not mean the name has its suffix: `ld.lld` is `ld.lld.exe`.
    let suffixed = (!env::consts::EXE_SUFFIX.is_empty()
        && !program.ends_with(env::consts::EXE_SUFFIX))
    .then(|| format!("{program}{}", env::consts::EXE_SUFFIX));
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        for name in suffixed.iter().map(String::as_str).chain([program]) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.metadata()
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn native_linux_library_paths() -> Vec<String> {
    if env::consts::OS != "linux" {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for path in [
        "/usr/local/lib64",
        "/usr/lib64",
        "/lib64",
        "/usr/local/lib",
        "/usr/lib",
        "/lib",
    ] {
        insert_existing_library_path(&mut paths, path);
    }
    read_ld_so_conf(&mut paths, Path::new("/etc/ld.so.conf"), 0);
    paths
}

fn insert_existing_library_path(paths: &mut Vec<String>, path: &str) {
    let path = path.trim();
    if !path.is_empty() && Path::new(path).is_dir() {
        let path = path.to_string();
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
}

fn read_ld_so_conf(paths: &mut Vec<String>, path: &Path, depth: usize) {
    let mut budget = LdSoConfReadBudget {
        remaining_bytes: MAX_LD_SO_CONF_TOTAL_BYTES,
        remaining_files: MAX_LD_SO_CONF_FILES,
        visited: HashSet::new(),
    };
    read_ld_so_conf_bounded(paths, path, depth, &mut budget);
}

struct LdSoConfReadBudget {
    remaining_bytes: usize,
    remaining_files: usize,
    visited: HashSet<PathBuf>,
}

fn read_ld_so_conf_bounded(
    paths: &mut Vec<String>,
    path: &Path,
    depth: usize,
    budget: &mut LdSoConfReadBudget,
) {
    if depth > 8 {
        return;
    }
    let Ok(canonical_path) = fs::canonicalize(path) else {
        return;
    };
    if budget.remaining_files == 0 || !budget.visited.insert(canonical_path.clone()) {
        return;
    }
    let Ok(mut file) = fs::File::open(&canonical_path) else {
        return;
    };
    let Ok(file_len) = file.metadata().map(|metadata| metadata.len()) else {
        return;
    };
    let allowed = budget.remaining_bytes.min(MAX_LD_SO_CONF_FILE_BYTES);
    if file_len > allowed as u64 {
        return;
    }
    let mut encoded = Vec::with_capacity(usize::try_from(file_len).unwrap_or(allowed));
    if file
        .by_ref()
        .take((allowed + 1) as u64)
        .read_to_end(&mut encoded)
        .is_err()
        || encoded.len() > allowed
    {
        return;
    }
    let Ok(contents) = String::from_utf8(encoded) else {
        return;
    };
    budget.remaining_bytes -= contents.len();
    budget.remaining_files -= 1;
    let base = path.parent().unwrap_or_else(|| Path::new("/"));
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(pattern) = line.strip_prefix("include ") {
            read_ld_so_conf_include(paths, base, pattern.trim(), depth + 1, budget);
        } else {
            insert_existing_library_path(paths, line);
        }
    }
}

fn read_ld_so_conf_include(
    paths: &mut Vec<String>,
    base: &Path,
    pattern: &str,
    depth: usize,
    budget: &mut LdSoConfReadBudget,
) {
    let pattern_path = Path::new(pattern);
    let pattern_path = if pattern_path.is_absolute() {
        pattern_path.to_path_buf()
    } else {
        base.join(pattern_path)
    };
    let Some(parent) = pattern_path.parent() else {
        return;
    };
    let Some(file_pattern) = pattern_path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut matching = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if glob_file_name_matches(file_pattern, file_name) {
            if matching.len() == MAX_LD_SO_CONF_INCLUDE_ENTRIES {
                return;
            }
            matching.push(path);
        }
    }
    matching.sort_unstable();
    for path in matching {
        read_ld_so_conf_bounded(paths, &path, depth, budget);
    }
}

fn glob_file_name_matches(pattern: &str, file_name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Some(star) = pattern.find('*') else {
        return pattern == file_name;
    };
    let prefix = &pattern[..star];
    let suffix = &pattern[star + 1..];
    file_name.starts_with(prefix) && file_name.ends_with(suffix)
}

/// Reads the host executable's ELF interpreter when supported by the host OS.
pub fn native_dynamic_linker() -> Result<Option<String>, LinkerConfigError> {
    #[cfg(target_os = "linux")]
    {
        let path = PathBuf::from("/usr/bin/env");
        match elf_interpreter(&path) {
            Ok(Some(path)) => Ok(Some(path)),
            Ok(None) | Err(LinkerConfigError::InvalidElf { .. }) => Ok(TargetConfig::host()
                .and_then(standard_dynamic_linker_for)
                .map(str::to_string)),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(None)
    }
}

/// Returns the standard glibc dynamic loader of a Linux target.
pub fn standard_dynamic_linker_for(target: TargetConfig) -> Option<&'static str> {
    if target.os() != Os::Linux {
        return None;
    }
    Some(match target.arch() {
        Arch::X86_64 => "/lib64/ld-linux-x86-64.so.2",
        Arch::X86 => "/lib/ld-linux.so.2",
        Arch::Aarch64 => "/lib/ld-linux-aarch64.so.1",
    })
}

// A native link asks the host for its loader, which distributions may
// relocate; a cross link can only use the target's standard path.
fn dynamic_linker_for_target(target: TargetConfig) -> Result<Option<String>, LinkerConfigError> {
    if TargetConfig::host() == Some(target) {
        native_dynamic_linker()
    } else {
        Ok(standard_dynamic_linker_for(target).map(str::to_string))
    }
}

#[cfg(target_os = "linux")]
fn elf_interpreter(path: &Path) -> Result<Option<String>, LinkerConfigError> {
    const EI_CLASS: usize = 4;
    const EI_DATA: usize = 5;
    const ELFCLASS64: u8 = 2;
    const ELFDATA2LSB: u8 = 1;
    const PT_INTERP: u32 = 3;
    const ELF_HEADER_LEN: usize = 64;
    const PROGRAM_HEADER_LEN_64: u64 = 56;
    const MAX_INTERPRETER_BYTES: u64 = 4096;

    let mut file = fs::File::open(path).map_err(|error| LinkerConfigError::Io {
        path: path.to_path_buf(),
        error,
    })?;
    let file_len = file
        .metadata()
        .map_err(|error| LinkerConfigError::Io {
            path: path.to_path_buf(),
            error,
        })?
        .len();
    if file_len < ELF_HEADER_LEN as u64 {
        return Err(invalid_elf(path));
    }
    let mut header = [0; ELF_HEADER_LEN];
    read_elf_bytes(&mut file, path, 0, &mut header)?;
    if &header[0..4] != b"\x7fELF"
        || header[EI_CLASS] != ELFCLASS64
        || header[EI_DATA] != ELFDATA2LSB
    {
        return Err(invalid_elf(path));
    }

    let phoff = read_u64(&header, 32).ok_or_else(|| invalid_elf(path))?;
    let phentsize = u64::from(read_u16(&header, 54).ok_or_else(|| invalid_elf(path))?);
    let phnum = u64::from(read_u16(&header, 56).ok_or_else(|| invalid_elf(path))?);
    if phentsize < PROGRAM_HEADER_LEN_64 {
        return Err(invalid_elf(path));
    }
    let table_len = phentsize
        .checked_mul(phnum)
        .ok_or_else(|| invalid_elf(path))?;
    let table_end = phoff
        .checked_add(table_len)
        .ok_or_else(|| invalid_elf(path))?;
    if table_end > file_len {
        return Err(invalid_elf(path));
    }

    for index in 0..phnum {
        let offset = phoff + index * phentsize;
        let mut program_header = [0; PROGRAM_HEADER_LEN_64 as usize];
        read_elf_bytes(&mut file, path, offset, &mut program_header)?;
        let p_type = read_u32(&program_header, 0).ok_or_else(|| invalid_elf(path))?;
        if p_type != PT_INTERP {
            continue;
        }
        let p_offset = read_u64(&program_header, 8).ok_or_else(|| invalid_elf(path))?;
        let p_filesz = read_u64(&program_header, 32).ok_or_else(|| invalid_elf(path))?;
        let interpreter_end = p_offset
            .checked_add(p_filesz)
            .ok_or_else(|| invalid_elf(path))?;
        if p_filesz > MAX_INTERPRETER_BYTES || interpreter_end > file_len {
            return Err(invalid_elf(path));
        }
        let interpreter_len = usize::try_from(p_filesz).map_err(|_| invalid_elf(path))?;
        let mut interpreter = vec![0; interpreter_len];
        read_elf_bytes(&mut file, path, p_offset, &mut interpreter)?;
        let nul = interpreter
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(interpreter.len());
        interpreter.truncate(nul);
        return String::from_utf8(interpreter)
            .map(Some)
            .map_err(|_| invalid_elf(path));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn invalid_elf(path: &Path) -> LinkerConfigError {
    LinkerConfigError::InvalidElf {
        path: path.to_path_buf(),
    }
}

#[cfg(target_os = "linux")]
fn read_elf_bytes(
    file: &mut fs::File,
    path: &Path,
    offset: u64,
    bytes: &mut [u8],
) -> Result<(), LinkerConfigError> {
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(bytes))
        .map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                invalid_elf(path)
            } else {
                LinkerConfigError::Io {
                    path: path.to_path_buf(),
                    error,
                }
            }
        })
}

#[cfg(target_os = "linux")]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let array = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(array))
}

#[cfg(target_os = "linux")]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let array = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(array))
}

#[cfg(target_os = "linux")]
fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let array = bytes.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(array))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_backend_ir::{CodegenUnitFingerprint, CodegenUnitKey, IncrementalLinkInput};
    use nia_source::SourceIdentity;
    use std::sync::Mutex;

    include!("tests/linker/test_support.rs");

    #[test]
    fn streamed_static_archive_identity_matches_bytes_and_rejects_length_changes() {
        let expected = StaticArchiveLinkInput::from_bytes("root", "support", "lib.a", b"archive");
        let streamed = StaticArchiveLinkInput::from_reader(
            "root",
            "support",
            "lib.a",
            &mut io::Cursor::new(b"archive"),
            7,
        )
        .expect("stream archive identity");
        assert_eq!(streamed, expected);

        let growth = StaticArchiveLinkInput::from_reader(
            "root",
            "support",
            "lib.a",
            &mut io::Cursor::new(b"archive!"),
            7,
        )
        .expect_err("archive growth must be rejected");
        assert_eq!(growth.kind(), io::ErrorKind::InvalidData);

        let truncation = StaticArchiveLinkInput::from_reader(
            "root",
            "support",
            "lib.a",
            &mut io::Cursor::new(b"archive"),
            8,
        )
        .expect_err("archive truncation must be rejected");
        assert_eq!(truncation.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn streamed_file_fingerprint_matches_bytes_across_buffer_boundaries() {
        let bytes = (0..(64 * 1024 * 3 + 17))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let root = nia_test_support::test_dir("streamed-tool-fingerprint");
        let path = fingerprint_linker(&root, &bytes);
        let mut expected = QueryFingerprintBuilder::new(ARCHIVE_TOOL_DOMAIN);
        expected.write_bytes(&bytes);
        let mut streamed = QueryFingerprintBuilder::new(ARCHIVE_TOOL_DOMAIN);

        write_fingerprint_file(&mut streamed, &path).expect("stream tool fingerprint");

        assert_eq!(streamed.finish(), expected.finish());
    }

    #[path = "linker/fingerprint_contracts.rs"]
    mod fingerprint_contracts;

    #[path = "linker/gnu_invocation.rs"]
    mod gnu_invocation;

    #[path = "linker/lld_resolution.rs"]
    mod lld_resolution;

    #[path = "linker/dynamic_linker_contracts.rs"]
    mod dynamic_linker_contracts;

    #[path = "linker/archive_contracts.rs"]
    mod archive_contracts;
}
