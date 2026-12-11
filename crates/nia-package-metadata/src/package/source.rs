use super::fs_util::*;
use super::*;

impl Default for PackageSourceSelection {
    fn default() -> Self {
        Self {
            source_roots: vec![".".into()],
            excludes: Vec::new(),
        }
    }
}

/// Computes a deterministic source identity from a package directory.
///
/// `target`, cache, temporary, VCS, and installation directories are excluded
/// by default. Symlinks and non-regular files are ignored rather than
/// following host-specific targets into the package identity.
pub fn package_source_identity(
    root: &Path,
    package: PackageId,
) -> io::Result<PackageSourceIdentity> {
    package_source_identity_with_selection(root, package, &PackageSourceSelection::default())
}

/// Computes a source identity using explicit relative roots and exclusions.
pub fn package_source_identity_with_selection(
    root: &Path,
    package: PackageId,
    selection: &PackageSourceSelection,
) -> io::Result<PackageSourceIdentity> {
    let root = canonical_real_directory(root)?;
    let mut selected_roots = selection
        .source_roots
        .iter()
        .map(|value| validate_selection_path(value))
        .collect::<io::Result<Vec<_>>>()?;
    selected_roots.sort();
    selected_roots.dedup();
    if selected_roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "package has no source roots",
        ));
    }
    let mut excludes = selection
        .excludes
        .iter()
        .map(|value| validate_selection_path(value))
        .collect::<io::Result<BTreeSet<_>>>()?;
    if regular_file_exists(&root.join("nia.toml"), "package manifest")?
        && read_raw_manifest(&root)?.workspace.is_some()
    {
        let workspace = WorkspaceManifest::read(&root)?;
        for member in workspace.members {
            if member != "." {
                excludes.insert(validate_selection_path(&member)?);
            }
        }
    }
    let root_directory = open_cache_root(&root, false)?;
    let mut files = Vec::new();
    let mut seen_files = BTreeSet::new();
    for source_root in &selected_roots {
        let Some(directory) = open_selected_source_root(&root_directory, source_root)? else {
            continue;
        };
        collect_source_files(
            &directory,
            if source_root == "." { "" } else { source_root },
            &excludes,
            &mut files,
            &mut seen_files,
        )?;
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files.dedup_by(|left, right| left.path == right.path);
    let mut encoded = Vec::new();
    encoded.extend_from_slice(PACKAGE_SOURCE_DOMAIN.as_str().as_bytes());
    encoded.extend_from_slice(b"\0\x01");
    encoded.extend_from_slice(package.canonical_text().as_bytes());
    encoded.push(0);
    encoded.extend_from_slice(&(selected_roots.len() as u64).to_le_bytes());
    for source_root in &selected_roots {
        encoded.extend_from_slice(&(source_root.len() as u64).to_le_bytes());
        encoded.extend_from_slice(source_root.as_bytes());
    }
    encoded.extend_from_slice(&(excludes.len() as u64).to_le_bytes());
    for exclude in &excludes {
        encoded.extend_from_slice(&(exclude.len() as u64).to_le_bytes());
        encoded.extend_from_slice(exclude.as_bytes());
    }
    for file in &files {
        encoded.extend_from_slice(&(file.path.len() as u64).to_le_bytes());
        encoded.extend_from_slice(file.path.as_bytes());
        encoded.extend_from_slice(&file.byte_len.to_le_bytes());
        encoded.extend_from_slice(&file.fingerprint);
    }
    Ok(PackageSourceIdentity {
        package,
        source_fingerprint: *blake3::hash(&encoded).as_bytes(),
        files,
    })
}

pub(super) fn open_selected_source_root(root: &Dir, source_root: &str) -> io::Result<Option<Dir>> {
    if source_root == "." {
        return root.try_clone().map(Some);
    }
    let mut directory = root.try_clone()?;
    for component in Path::new(source_root).components() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let metadata = match directory.symlink_metadata(name) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(error),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            return Ok(None);
        }
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "package source root must be a directory",
            ));
        }
        let name = name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "package source selection paths must be valid UTF-8",
            )
        })?;
        directory = match open_cache_directory(&directory, name, false) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(None),
            Err(error) => return Err(error),
        };
    }
    Ok(Some(directory))
}

pub(super) fn validate_selection_path(value: &str) -> io::Result<String> {
    let path = Path::new(value);
    if value.is_empty() || path.is_absolute() || value.contains(':') || value.contains('\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "package source selection paths must be normalized relative paths",
        ));
    }
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(component) => {
                let component = component.to_str().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "package source selection paths must be valid UTF-8",
                    )
                })?;
                components.push(component);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "package source selection paths must be normalized relative paths",
                ));
            }
        }
    }
    if components.is_empty() {
        Ok(".".into())
    } else {
        Ok(components.join("/"))
    }
}

pub(super) fn collect_source_files(
    directory: &Dir,
    prefix: &str,
    excludes: &BTreeSet<String>,
    files: &mut Vec<PackageSourceFile>,
    seen_files: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut pending = vec![(directory.try_clone()?, prefix.to_owned())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in directory.entries()? {
            let entry = entry?;
            let entry_name = entry.file_name();
            let entry_name_text = entry_name.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "package source paths must be valid UTF-8",
                )
            })?;
            let name = if prefix.is_empty() {
                entry_name_text.to_owned()
            } else {
                format!("{prefix}/{entry_name_text}")
            };
            let relative = Path::new(&name);
            if is_excluded_source_entry(relative)
                || excludes
                    .iter()
                    .any(|exclude| name == *exclude || name.starts_with(&format!("{exclude}/")))
            {
                continue;
            }
            let metadata = directory.symlink_metadata(&entry_name)?;
            if metadata.is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                let child = match open_cache_directory(&directory, entry_name_text, false) {
                    Ok(child) => child,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => continue,
                    Err(error) => {
                        let current = directory.symlink_metadata(&entry_name)?;
                        if current.is_symlink() {
                            continue;
                        }
                        return Err(error);
                    }
                };
                pending.push((child, name));
            } else if metadata.is_file() {
                if !seen_files.insert(name.clone()) {
                    continue;
                }
                if files.len() >= MAX_SOURCE_FILES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "package source contains too many files",
                    ));
                }
                let Some(file) = open_source_file(&directory, &entry_name)? else {
                    continue;
                };
                let (byte_len, fingerprint) = fingerprint_source_file(file)?;
                files.push(PackageSourceFile {
                    path: name,
                    byte_len,
                    fingerprint,
                });
            }
        }
    }
    Ok(())
}

pub(super) fn open_source_file(directory: &Dir, name: &OsStr) -> io::Result<Option<File>> {
    let mut options = CapOpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let file = match directory.open_with(name, &options) {
        Ok(file) => file.into_std(),
        Err(error) => {
            if let Ok(metadata) = directory.symlink_metadata(name)
                && metadata.is_symlink()
            {
                return Ok(None);
            }
            return Err(error);
        }
    };
    let metadata = file.metadata()?;
    if nia_compat::is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Ok(None);
    }
    Ok(Some(file))
}

pub(super) fn fingerprint_source_file(mut file: File) -> io::Result<(u64, [u8; 32])> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0; 64 * 1024];
    let mut byte_len = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        byte_len = byte_len.checked_add(read as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "source file is too large")
        })?;
        hasher.update(&buffer[..read]);
    }
    Ok((byte_len, *hasher.finalize().as_bytes()))
}

/// Whether a package-relative entry is skipped by default.
///
/// VCS metadata and lock files are never package content. Nia's `build/` and
/// other tools' output directories are skipped only directly under the
/// package root: a nested `build/` or `target/` can hold child modules, which
/// the identity must cover because they are compiled. A selected source root
/// is never itself checked, so `roots = ["build"]` still selects that tree.
/// Whether a package-relative directory entry is excluded from source scans.
pub fn is_excluded_source_entry(relative: &Path) -> bool {
    static EXCLUDED_ANYWHERE: &[&str] = &[".git", "nia.lock"];
    static EXCLUDED_AT_ROOT: &[&str] = &["target", "build", "dist"];
    let Some(name) = relative.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    EXCLUDED_ANYWHERE.contains(&name.as_ref())
        || (relative.components().count() == 1 && EXCLUDED_AT_ROOT.contains(&name.as_ref()))
}
