// SPDX-License-Identifier: GPL-3.0-or-later
//! Directory boundaries for persistent cache namespaces.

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
