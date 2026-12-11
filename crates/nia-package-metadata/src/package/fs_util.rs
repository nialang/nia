use super::*;

pub(super) fn open_regular_file(path: &Path, label: &'static str) -> io::Result<File> {
    let parent_path = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = open_cache_root(parent_path, false)?;
    let name = path
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{label} path has no name"),
            )
        })?;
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
    let file = parent.open_with(name, &options)?.into_std();
    let metadata = file.metadata()?;
    if nia_compat::is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} must be a regular, non-link file"),
        ));
    }
    Ok(file)
}

pub(super) fn regular_file_exists(path: &Path, label: &'static str) -> io::Result<bool> {
    match open_regular_file(path, label) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn open_package_state_lock(path: &Path) -> io::Result<File> {
    let parent_path = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = open_cache_root(parent_path, true)?;
    let name = path
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "package state lock has no name",
            )
        })?;
    let mut options = CapOpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    // Publish the lock inode with one exclusive creator. On Darwin, concurrent
    // directory-relative opens with O_CREAT can report ENOENT for the loser.
    // Open the winner without creation; never unlink or replace a lock inode.
    let file = match parent.open_with(name, &options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            options.create_new(false);
            parent.open_with(name, &options)?
        }
        Err(error) => return Err(error),
    }
    .into_std();
    let metadata = file.metadata()?;
    if nia_compat::is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package state lock must be a regular, non-link file",
        ));
    }
    Ok(file)
}

pub(super) fn canonical_real_directory(path: &Path) -> io::Result<PathBuf> {
    open_cache_root(path, false)?;
    path.canonicalize()
}

pub(super) fn validate_blake3_text(
    value: &str,
    label: &str,
    kind: io::ErrorKind,
) -> io::Result<()> {
    if !value.starts_with("blake3:")
        || value.len() != 71
        || !value[7..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(io::Error::new(
            kind,
            format!("lockfile {label} must be a blake3 digest"),
        ));
    }
    Ok(())
}

pub(super) fn parse_blake3_lock_digest(value: &str) -> io::Result<[u8; 32]> {
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[7 + index * 2..9 + index * 2], 16).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "lockfile digest is invalid")
        })?;
    }
    Ok(digest)
}
