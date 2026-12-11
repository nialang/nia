use super::*;

/// Local package source identity used by build and package caches.
///
/// The identity covers only declared package content. Paths are stored as
/// normalized relative names, so moving a checkout does not change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSourceIdentity {
    /// Stable package identity independent of the checkout location.
    pub package: PackageId,
    /// BLAKE3 fingerprint of the canonical source manifest.
    pub source_fingerprint: [u8; 32],
    /// Files included in the source manifest, sorted by relative path.
    pub files: Vec<PackageSourceFile>,
}

/// One regular file included in a package source identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSourceFile {
    /// Slash-separated path relative to the package root.
    pub path: String,
    /// File length in bytes.
    pub byte_len: u64,
    /// BLAKE3 content fingerprint.
    pub fingerprint: [u8; 32],
}

/// Local package source-selection rules applied before fingerprinting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSourceSelection {
    /// Relative directories included in the package content identity.
    pub source_roots: Vec<String>,
    /// Relative paths excluded from the package content identity.
    pub excludes: Vec<String>,
}

/// Dependency scope used by package resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DependencyScope {
    Build,
    Runtime,
    Development,
    Optional,
    Lazy,
}

/// Where a dependency is obtained from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySource {
    Path(String),
    Git {
        url: String,
        rev: Option<String>,
        tag: Option<String>,
        branch: Option<String>,
    },
    Registry {
        registry: String,
        package: RegistryPackageName,
        requirement: PackageVersionRequirement,
    },
}

/// A package dependency and the compilation environment that can use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDependency {
    pub name: String,
    pub source: DependencySource,
    pub scope: DependencyScope,
}

/// Whether a declared artifact is an ordinary executable or a test suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ArtifactKind {
    /// `[[executable]]`: built by step `<name>`, run by step `run-<name>`.
    Executable,
    /// `[[test]]`: a test suite run by step `<name>` and by step `test`.
    Test,
}

/// Runtime an executable or test suite links, as `nia.toml` spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ArtifactRuntime {
    /// The toolchain's freestanding startup, the default.
    Freestanding,
    /// No startup code; the program supplies its own entry symbol.
    Bare,
}

/// One `[[executable]]` or `[[test]]` entry of a package manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestArtifact {
    pub kind: ArtifactKind,
    /// Stable artifact name, also the name of the step that builds it.
    pub name: String,
    /// Root module file, relative to the package root.
    pub path: String,
    pub runtime: ArtifactRuntime,
}

/// Settings a manifest declares for one build profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProfileSettings {
    /// CPU level of artifacts built for the invocation's artifact target that
    /// select none themselves. A named level applies only to targets of its
    /// architecture, and `native` is never a manifest value.
    pub cpu: Option<nia_target::CpuLevel>,
}

/// The `[profile.debug]` and `[profile.release]` tables of a manifest.
///
/// Only the profiles of the package a build starts from apply, which are
/// those of its workspace root when it belongs to a workspace. A
/// dependency's profiles never affect the build that uses it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildProfiles {
    /// Settings for `--debug` builds, the default profile.
    pub debug: ProfileSettings,
    /// Settings for `--release` builds.
    pub release: ProfileSettings,
}

/// Declarative local package manifest used to name and select package content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    /// Stable package namespace/name identity.
    pub package: PackageId,
    /// Exact compiler protocol epoch required by this package.
    pub protocol_epoch: Option<u32>,
    /// Module file exported by this package, when it defines a library entry.
    pub library_path: Option<String>,
    /// Executables and test suites, in declaration order.
    pub artifacts: Vec<ManifestArtifact>,
    /// Source selection rules.
    pub source: PackageSourceSelection,
    /// Dependencies selected for this package.
    pub dependencies: Vec<PackageDependency>,
    /// Profiles governing a build that starts at this package: its own, or
    /// its workspace root's when it is a workspace member.
    pub profiles: BuildProfiles,
}

/// Workspace membership and shared declarations from a workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceManifest {
    pub root: PathBuf,
    pub members: Vec<String>,
    pub default_members: Option<Vec<String>>,
    pub exclude: Vec<String>,
    pub package: WorkspacePackageFields,
    pub dependencies: BTreeMap<String, DependencySource>,
    pub profiles: BuildProfiles,
}

/// One validated package selected from a workspace member list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMember {
    pub name: String,
    pub root: PathBuf,
}

/// Package identity fields available for explicit member inheritance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspacePackageFields {
    pub namespace: Option<String>,
    pub version: Option<String>,
    pub protocol_epoch: Option<u32>,
}

/// Resolves local path dependencies without loading their source modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageGraphNode {
    pub manifest: PackageManifest,
    /// Stable dependency-qualified node name, not a filesystem path.
    pub root: String,
    pub source_fingerprint: [u8; 32],
}

/// A bounded package graph assembled from local manifests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageGraph {
    pub nodes: Vec<PackageGraphNode>,
    /// Declared edges and their actual resolver-selected targets.
    pub dependencies: Vec<PackageDependencyReport>,
}

/// A stable summary of package-graph selection decisions.
///
/// The package graph is intentionally resolved without loading source
/// modules. This report lets callers explain which package roots were
/// actually selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageGraphReport {
    /// Package nodes selected by the resolver, in canonical root order.
    pub resolved: Vec<PackageGraphNode>,
    /// Declared dependencies from every resolved package, including the
    /// development dependencies of non-root packages, which are not resolved.
    pub declared: Vec<PackageDependencyReport>,
}

/// One declared dependency and whether its target entered the selected graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDependencyReport {
    /// Package root that owns the declaration.
    pub owner_root: String,
    /// Original dependency declaration.
    pub dependency: PackageDependency,
    /// Canonical package root selected for this dependency, when resolved.
    pub resolved_root: Option<String>,
    /// Canonical checkout path when the declared target currently exists.
    ///
    /// This is invocation-local evidence used to match build-plan package
    /// roots back to manifest dependency declarations. It is not part of package
    /// identity and may be present even when the dependency was filtered.
    pub source_root: Option<std::path::PathBuf>,
}
