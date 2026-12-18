// SPDX-License-Identifier: GPL-3.0-or-later
//! Filesystem boundaries and coordination for persistent cache namespaces.

use std::{
    fs, io,
    path::{Component, Path},
};

/// Creates missing cache directories and validates every component below the root.
pub fn ensure_cache_directory(root: &Path, directory: &Path) -> io::Result<()> {
    walk(root, directory, true)
}

/// Validates an existing cache namespace. Missing directories stay a cache miss.
pub fn validate_cache_namespace(root: &Path, directory: &Path) -> io::Result<()> {
    walk(root, directory, false)
}

fn walk(root: &Path, directory: &Path, create: bool) -> io::Result<()> {
    let relative = directory.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache directory is outside its root",
        )
    })?;
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache directory contains a non-normal component",
        ));
    }
    let mut current = root.to_path_buf();
    ensure_component(&current, create, || fs::create_dir_all(&current))?;
    for component in relative.components() {
        current.push(component);
        ensure_component(&current, create, || fs::create_dir(&current))?;
    }
    Ok(())
}

/// Opens an existing cache record without following a link at the leaf.
/// Callers validate the namespace relative to their cache root.
pub fn open_cache_file(path: &Path) -> io::Result<fs::File> {
    open_regular(path, fs::OpenOptions::new().read(true))
}

/// Opens a reusable coordination file without truncating it or following links.
pub fn open_cache_lock(path: &Path) -> io::Result<fs::File> {
    open_regular(
        path,
        fs::OpenOptions::new().read(true).write(true).create(true),
    )
}

/// Opens an existing lease for locking. Never recreate missing evidence of ownership.
pub fn open_existing_lease(path: &Path) -> io::Result<fs::File> {
    open_regular(path, fs::OpenOptions::new().read(true).write(true))
}

fn open_regular(path: &Path, options: &mut fs::OpenOptions) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || crate::is_link_or_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cache entry must be a regular, non-link file",
        ));
    }
    Ok(file)
}

/// Serializes mutations of a frontend record within a validated product directory.
/// The first hexadecimal digit of the key selects one of 16 stable lock files.
/// Hold one stripe at a time. Never remove a stripe while the cache is in use.
pub fn lock_frontend_entry(path: &Path) -> io::Result<fs::File> {
    let file = open_cache_lock(&stripe_path(path)?)?;
    file.lock()?;
    Ok(file)
}

fn stripe_path(path: &Path) -> io::Result<std::path::PathBuf> {
    let first = path
        .file_name()
        .and_then(|name| name.as_encoded_bytes().first())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing cache filename"))?;
    // Record keys are lowercase hex. Keep non-key filenames in the first
    // stripe so even unexpected names cannot allocate unbounded lock files.
    let stripe = char::from(*first).to_digit(16).unwrap_or(0);
    Ok(path.with_file_name(format!("mutation-{stripe:x}.lock")))
}

fn ensure_component(
    path: &Path,
    create: bool,
    create_directory: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match create_directory() {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            fs::symlink_metadata(path)?
        }
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() || crate::is_link_or_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cache namespace must contain real directories",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_test_support::test_dir;

    #[test]
    fn cache_locks_serialize_colliding_keys_and_release_on_drop() {
        let root = test_dir("cache-stripes");
        let path = root.join("a000.bin");
        let guard = lock_frontend_entry(&path).unwrap();
        let collision = stripe_path(&root.join("afff.bin")).unwrap();
        let contender = open_cache_lock(&collision).unwrap();
        assert!(matches!(
            contender.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        let independent = open_cache_lock(&stripe_path(&root.join("b000.bin")).unwrap()).unwrap();
        independent.try_lock().unwrap();
        drop(guard);
        contender.try_lock().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_files_and_mutation_locks_reject_links() {
        use std::os::unix::fs::symlink;
        let root = test_dir("cache-links");
        let path = root.join("a000.bin");
        let target = root.join("target");
        fs::write(&target, b"record").unwrap();
        symlink(&target, &path).unwrap();
        symlink(&target, stripe_path(&path).unwrap()).unwrap();
        assert!(open_cache_file(&path).is_err());
        assert!(open_existing_lease(&path).is_err());
        assert!(lock_frontend_entry(&path).is_err());
    }

    #[test]
    fn opening_a_lease_preserves_existing_contents_and_never_creates_it() {
        let root = test_dir("existing-lease");
        let lease = root.join("owner.lease");
        assert_eq!(
            open_existing_lease(&lease).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!lease.exists());
        fs::write(&lease, b"owner").unwrap();
        let guard = open_existing_lease(&lease).unwrap();
        guard.try_lock().unwrap();
        drop(guard);
        assert_eq!(fs::read(lease).unwrap(), b"owner");
    }

    #[cfg(unix)]
    #[test]
    fn namespace_rejects_intermediate_symlink() {
        use std::os::unix::fs::symlink;
        let root = test_dir("cache-namespace");
        let outside = test_dir("cache-namespace-outside");
        symlink(&outside, root.join("artifacts")).unwrap();
        let error = ensure_cache_directory(&root, &root.join("artifacts/frontend")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!outside.join("frontend").exists());
    }
}
