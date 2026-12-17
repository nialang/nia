use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt,
    fs::File,
    io::{self, Cursor, Read, Write},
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

/// Owns a package-cache staging directory through the capability directory
/// that created it, so cleanup never needs to resolve an ambient path.
pub(crate) struct StagingDirectory {
    parent: Dir,
    name: String,
    armed: bool,
}

impl StagingDirectory {
    pub(crate) fn create(parent: &Dir, prefix: &str) -> io::Result<Self> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let owned_parent = parent.try_clone()?;
        for _ in 0..128 {
            let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!(".{prefix}-{}-{sequence}.tmp", std::process::id());
            match parent.create_dir(&name) {
                Ok(()) => {
                    return Ok(Self {
                        parent: owned_parent,
                        name,
                        armed: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate package staging directory",
        ))
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Transfers the owned directory into its published destination.
    pub(crate) fn rename_to(&mut self, destination_name: &OsStr) -> io::Result<()> {
        self.parent
            .rename(&self.name, &self.parent, destination_name)?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut delay = std::time::Duration::from_millis(10);
        for attempt in 0..5 {
            match self.parent.remove_dir_all(&self.name) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(error) => {
                    eprintln!(
                        "warning: could not remove package staging directory `{}`: {error}",
                        self.name
                    );
                }
            }
        }
    }
}

/// Owns a single package-cache staging file through its creating directory
/// capability so publication and cleanup remain relative to that capability.
pub(crate) struct StagingFile {
    parent: Dir,
    name: String,
    file: Option<cap_std::fs::File>,
    armed: bool,
}

impl StagingFile {
    pub(crate) fn create(parent: &Dir, prefix: &str) -> io::Result<Self> {
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "package staging file prefix is invalid",
            ));
        }
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let owned_parent = parent.try_clone()?;
        for _ in 0..128 {
            let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!(".{prefix}-{}-{sequence}.tmp", std::process::id());
            let mut options = CapOpenOptions::new();
            options.write(true).create_new(true);
            match parent.open_with(&name, &options) {
                Ok(file) => {
                    return Ok(Self {
                        parent: owned_parent,
                        name,
                        file: Some(file),
                        armed: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate package staging file",
        ))
    }

    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("package staging file is closed"))?
            .write_all(bytes)
    }

    pub(crate) fn sync_all(&mut self) -> io::Result<()> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("package staging file is closed"))?
            .sync_all()
    }

    pub(crate) fn publish_to(&mut self, destination: &OsStr) -> io::Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        self.parent.rename(&self.name, &self.parent, destination)?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.armed {
            return;
        }
        let mut delay = std::time::Duration::from_millis(10);
        for attempt in 0..5 {
            match self.parent.remove_file(&self.name) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(error) => {
                    eprintln!(
                        "warning: could not remove package staging file `{}`: {error}",
                        self.name
                    );
                }
            }
        }
    }
}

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
