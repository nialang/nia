use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt,
    fs::File,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    str::FromStr,
};

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};
use nia_compat::{COMPILER_VERSION, PROTOCOL_EPOCH as NIA_PROTOCOL_EPOCH};
use nia_git::checkout_source;
use nia_query::FingerprintDomain;
use registry::{
    RegistryFetch, open_cache_directory, open_cache_root, sync_open_directory, write_atomic_path,
};
use semver::Version;
use serde::{Deserialize, Serialize};

#[path = "registry.rs"]
mod registry;
pub use registry::{
    RegistryArchiveEntry, RegistryArchiveEntryKind, RegistryCache, RegistryClient,
    RegistryEndpoint, RegistryIndex, RegistryIndexPackage, decode_registry_archive,
    extract_registry_archive,
};

/// Protocol epoch for stable compiler-owned metadata.
pub const PROTOCOL_EPOCH: u32 = NIA_PROTOCOL_EPOCH;
/// Maximum accepted stable metadata payload size.
pub const MAX_STABLE_METADATA_BYTES: usize = 64 * 1024 * 1024;
/// Directory under a state root that holds all of its build state.
pub const BUILD_DIR: &str = "build";
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_ITEMS: usize = 1_000_000;
const MAX_SOURCE_FILES: usize = MAX_ITEMS;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_MANIFEST_ENTRIES: usize = 1024;
const MAX_DEFINITION_DEPTH: usize = 256;
const PACKAGE_GRAPH_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.toml.graph");
const PACKAGE_SOURCE_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.toml.source");
const TYPE_GRAPH_MAGIC: &[u8; 8] = b"NIATYP\0\0";
const TYPE_GRAPH_SCHEMA: u32 = PROTOCOL_EPOCH;

#[path = "package/identity.rs"]
mod identity;
pub use identity::*;

#[path = "package/types.rs"]
mod types;
pub use types::*;

#[path = "package/fs_util.rs"]
mod fs_util;
#[path = "package/lock.rs"]
mod lock;
pub use lock::{
    LOCKFILE_VERSION, LockPolicy, LockUpdate, LockUpdateKind, LockedPackage, LockedSource,
    PackageLock, update_lock,
};
#[path = "package/graph.rs"]
mod graph;
#[path = "package/manifest.rs"]
mod manifest;
pub use manifest::*;
#[path = "package/source.rs"]
mod source;
pub use source::*;
#[path = "package/stable.rs"]
mod stable;
pub use stable::*;

#[cfg(test)]
#[path = "package/tests.rs"]
mod tests;
