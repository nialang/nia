use std::collections::HashSet;
use std::fs::Metadata;
use std::path::Path;

use serde::Serialize;

/// A storage layout hint. It conveys neither liveness nor permission to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    CargoBuild,
    CargoBuildIntermediates,
    CargoDependencies,
    CargoIncremental,
    CargoFingerprints,
    CargoExamples,
    CargoCoordination,
    Scratch,
    TestScratch,
    TestProcessScratch,
    TestArtifactCache,
    TestResourceSlots,
    TestCoordination,
    Cache,
    CiEvidence,
    Link,
    Other,
}

impl Kind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::CargoBuild => "cargo-build",
            Self::CargoBuildIntermediates => "cargo-build-intermediates",
            Self::CargoDependencies => "cargo-dependencies",
            Self::CargoIncremental => "cargo-incremental",
            Self::CargoFingerprints => "cargo-fingerprints",
            Self::CargoExamples => "cargo-examples",
            Self::CargoCoordination => "cargo-coordination",
            Self::Scratch => "scratch",
            Self::TestScratch => "test-scratch",
            Self::TestProcessScratch => "test-process-scratch",
            Self::TestArtifactCache => "test-artifact-cache",
            Self::TestResourceSlots => "test-resource-slots",
            Self::TestCoordination => "test-coordination",
            Self::Cache => "cache",
            Self::CiEvidence => "ci-evidence",
            Self::Link => "link",
            Self::Other => "other",
        }
    }
}

const CACHES: &str = "nia_test_artifact_caches";
const SLOTS: &str = "nia_test_resource_slots";

fn hex(name: &str, digits: usize) -> bool {
    name.len() == digits
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn workspace(name: &str) -> bool {
    name.strip_prefix("workspace-")
        .is_some_and(|key| hex(key, 16))
}

fn namespace(name: &str) -> bool {
    name.strip_prefix("nia-").is_some_and(|key| hex(key, 16))
}

fn pool(name: &str) -> bool {
    matches!(name, "compiler" | "runtime" | "memory")
}

enum Root {
    General,
    Scratch,
    Processes,
    Caches,
    Generations,
    Slots,
    Pools,
    Locks,
}

pub(super) struct Layout {
    root: Root,
    leases: HashSet<String>,
    cargo: CargoMarkers,
}

// Cargo can separate build intermediates from final artifacts. A new build
// directory since Cargo 1.100 need not contain a top-level .fingerprint.
#[derive(Default)]
struct CargoMarkers {
    general_lock: bool,
    build_lock: bool,
    artifact_lock: bool,
    fingerprints: bool,
    build: bool,
    examples: bool,
}

impl CargoMarkers {
    fn observe(&mut self, name: &str, metadata: &Metadata) {
        if metadata.is_file() {
            self.general_lock |= name == ".cargo-lock";
            self.build_lock |= name == ".cargo-build-lock";
            self.artifact_lock |= name == ".cargo-artifact-lock";
        } else if metadata.is_dir() {
            self.fingerprints |= name == ".fingerprint";
            self.build |= name == "build";
            self.examples |= name == "examples";
        }
    }

    fn kind(&self, name: &str, directory: bool) -> Option<Kind> {
        // A split artifact root can have both the artifact and general
        // locks. Only fall back to the general lock for an unsplit layout.
        let fingerprint_layout =
            self.fingerprints && (self.build_lock || (self.general_lock && !self.artifact_lock));
        let build = fingerprint_layout || (self.build_lock && self.build);
        let artifacts = self.artifact_lock && self.examples;
        match (directory, name) {
            (true, "build") if build => Some(Kind::CargoBuildIntermediates),
            (true, "deps") if build => Some(Kind::CargoDependencies),
            (true, "incremental") if build => Some(Kind::CargoIncremental),
            (true, ".fingerprint") if fingerprint_layout => Some(Kind::CargoFingerprints),
            (true, "examples") if artifacts || fingerprint_layout => Some(Kind::CargoExamples),
            (false, ".cargo-build-lock") if build => Some(Kind::CargoCoordination),
            (false, ".cargo-artifact-lock") if artifacts => Some(Kind::CargoCoordination),
            (false, ".cargo-lock") if build || artifacts => Some(Kind::CargoCoordination),
            _ => None,
        }
    }
}

impl Layout {
    pub(super) fn new(path: &Path) -> Self {
        let mut parts = path
            .iter()
            .rev()
            .map(|part| part.to_str().unwrap_or_default());
        let name = parts.next().unwrap_or_default();
        let parent = parts.next().unwrap_or_default();
        let root = match name {
            CACHES => Root::Caches,
            SLOTS => Root::Slots,
            "test-scratch" => Root::Scratch,
            _ if namespace(name) => Root::Processes,
            _ if workspace(name) && parent == CACHES => Root::Generations,
            _ if workspace(name) && parent == SLOTS => Root::Pools,
            _ if pool(name) && workspace(parent) && parts.next() == Some(SLOTS) => Root::Locks,
            _ => Root::General,
        };
        Self {
            root,
            leases: HashSet::new(),
            cargo: CargoMarkers::default(),
        }
    }

    fn valid_stem(&self, name: &str) -> bool {
        match self.root {
            Root::Processes => name.strip_prefix("process-").is_some_and(|pid| {
                pid.parse::<std::num::NonZeroU32>()
                    .is_ok_and(|n| n.to_string() == pid)
            }),
            Root::Generations => hex(name, 64),
            _ => false,
        }
    }

    // Observe profile markers and leases before age filtering. Never open a lock or spend an
    // extra metadata visit on a sibling outside the budget.
    pub(super) fn observe(&mut self, name: &str, metadata: &Metadata) -> Kind {
        if nia_compat::is_link_or_reparse_point(metadata) {
            return Kind::Link;
        }
        if matches!(self.root, Root::General) {
            self.cargo.observe(name, metadata);
        }
        if metadata.is_file() {
            if matches!(self.root, Root::Processes | Root::Generations) {
                if name == "registry.lock" {
                    return Kind::TestCoordination;
                }
                if let Some(stem) = name.strip_suffix(".lease")
                    && self.valid_stem(stem)
                {
                    self.leases.insert(stem.to_owned());
                    return Kind::TestCoordination;
                }
            }
            if matches!(self.root, Root::Locks)
                && name
                    .strip_suffix(".lock")
                    .is_some_and(|s| s.parse::<usize>().is_ok_and(|n| n.to_string() == s))
            {
                return Kind::TestCoordination;
            }
        }
        if metadata.is_dir() {
            match self.root {
                Root::General | Root::Scratch => match name {
                    CACHES => return Kind::TestArtifactCache,
                    SLOTS => return Kind::TestResourceSlots,
                    _ if namespace(name) => return Kind::TestProcessScratch,
                    _ => {}
                },
                Root::Caches if workspace(name) => return Kind::TestArtifactCache,
                Root::Slots if workspace(name) => return Kind::TestResourceSlots,
                Root::Pools if pool(name) => return Kind::TestResourceSlots,
                _ => {}
            }
        }
        match self.root {
            Root::Scratch => Kind::TestScratch,
            Root::General => general(name, metadata.is_dir()),
            _ => Kind::Other,
        }
    }

    pub(super) fn sibling_kind(&self, name: &str, directory: bool) -> Option<Kind> {
        if matches!(self.root, Root::General) {
            return self.cargo.kind(name, directory);
        }
        if !directory || !self.leases.contains(name) {
            return None;
        }
        match self.root {
            Root::Processes => Some(Kind::TestProcessScratch),
            Root::Generations => Some(Kind::TestArtifactCache),
            _ => None,
        }
    }
}

fn general(name: &str, directory: bool) -> Kind {
    let lower = name.to_ascii_lowercase();
    if directory
        && (matches!(lower.as_str(), "debug" | "release" | "doc")
            || lower.contains("-pc-")
            || lower.contains("-unknown-")
            || lower.contains("-apple-"))
    {
        Kind::CargoBuild
    } else if directory && (lower == "test-scratch" || lower.starts_with("test-scratch-")) {
        Kind::TestScratch
    } else if directory && lower == "scratch" {
        Kind::Scratch
    } else if lower.contains("cache") && !lower.starts_with("nia_test_") {
        Kind::Cache
    } else if lower.contains("evidence")
        || lower.contains("governance")
        || lower.contains("workflow")
        || lower.starts_with("gh-run-")
    {
        Kind::CiEvidence
    } else {
        Kind::Other
    }
}
