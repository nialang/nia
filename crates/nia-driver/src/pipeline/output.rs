// SPDX-License-Identifier: GPL-3.0-or-later
//! Filesystem publication primitives for driver-produced artifacts.

use std::{
    env, fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt as _;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;

const FILE_STREAM_BYTES: usize = 64 * 1024;

/// Creates a directory path without following a symbolic link or reparse
/// point in any existing or newly-created component.
pub(crate) fn ensure_output_directory(path: &Path) -> io::Result<()> {
    nia_compat::create_real_directory(path)
}

pub(super) fn write_output_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_output_directory(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    #[cfg(windows)]
    {
        options.share_mode(
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
        );
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(windows)]
    let is_reparse = metadata.file_attributes()
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0;
    #[cfg(not(windows))]
    let is_reparse = false;
    if !metadata.is_file() || metadata.file_type().is_symlink() || is_reparse {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "output must be a regular, non-link file",
        ));
    }
    file.write_all(bytes)
}

/// Copies one tool-produced file into a sibling staging file before replacing
/// the destination. The opened source length is enforced across the stream, so
/// arbitrarily large archives do not require a coordinator-sized allocation
/// and a failed or truncated copy cannot damage an existing output.
pub(super) fn install_streamed_output(source: &Path, output: &Path) -> io::Result<()> {
    let mut source_file = fs::File::open(source)?;
    let metadata = source_file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "tool output must be a regular file",
        ));
    }
    let length = metadata.len();
    let parent = output
        .parent()
        .ok_or_else(|| io::Error::other("invalid driver output path"))?;
    if !parent.as_os_str().is_empty() {
        ensure_output_directory(parent)?;
    }
    let mut staged = nia_compat::TemporaryFile::create_in(parent, "nia-output-stage", "tmp")?;
    let staged_path = staged.path().to_owned();
    let mut buffer = [0; FILE_STREAM_BYTES];
    let mut remaining = length;
    while remaining != 0 {
        let chunk_len = crate::stream_chunk_len(remaining, buffer.len());
        source_file.read_exact(&mut buffer[..chunk_len])?;
        staged.write_all(&buffer[..chunk_len])?;
        remaining -= chunk_len as u64;
    }
    let mut trailing = [0; 1];
    if source_file.read(&mut trailing)? != 0 || source_file.metadata()?.len() != length {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "tool output changed length while it was installed",
        ));
    }
    staged.sync_all()?;
    staged.close()?;
    nia_compat::replace_path(staged_path, output)
}

/// Names the file that holds the `index`th object of a program, after the
/// source file of its codegen unit. Object directories, link inputs, and
/// archive members all use this name, so it depends only on stable inputs.
pub(super) fn object_file_name(index: usize, key: &nia_codegen_llvm::CodegenUnitKey) -> String {
    let unit = match key {
        nia_codegen_llvm::CodegenUnitKey::SourceModule {
            source_identity, ..
        }
        | nia_codegen_llvm::CodegenUnitKey::LinkageUnit {
            source_identity, ..
        } => Path::new(source_identity.normalized_path())
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("module"),
        nia_codegen_llvm::CodegenUnitKey::CompilerBuiltins => "nia_compiler_builtins",
    };
    let clean = unit
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("{index:04}_{clean}.o")
}

#[derive(Debug)]
pub(super) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(super) fn new(prefix: &str) -> io::Result<Self> {
        const ATTEMPTS: usize = 128;
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for _ in 0..ATTEMPTS {
            let path = env::temp_dir().join(format!(
                "{prefix}_{}_{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            match Self::create_at(path) {
                Ok(owner) => return Ok(owner),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique temporary directory name",
        ))
    }

    fn create_at(path: PathBuf) -> io::Result<Self> {
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let mut delay = std::time::Duration::from_millis(10);
        for attempt in 0..5 {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => {
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(error) => {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "warning: could not remove Nia temporary directory {}: {error}",
                        self.path.display()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_test_support::{TestDir, test_dir};

    fn output_test_dir(name: &str) -> TestDir {
        test_dir(&format!("driver-output-{name}"))
    }

    #[test]
    fn production_temp_dir_is_created_exclusively_and_removed_by_its_owner() {
        let root = output_test_dir("production-temp-dir");
        let first_path = root.join("first");
        let second_path = root.join("second");
        fs::create_dir(&second_path).unwrap();

        let first = TempDir::create_at(first_path.clone()).unwrap();
        let error = TempDir::create_at(second_path.clone())
            .expect_err("an existing directory cannot be adopted");

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        drop(first);
        assert!(!first_path.exists());
        assert!(second_path.is_dir());
    }

    #[test]
    fn large_tool_output_is_streamed_and_atomically_installed() {
        let root = output_test_dir("streamed-output");
        let source = root.join("source.a");
        let output = root.join("nested/output.a");
        let payload = vec![0x6b; FILE_STREAM_BYTES * 5 + 29];
        fs::write(&source, &payload).expect("write source");

        install_streamed_output(&source, &output).expect("install output");

        assert_eq!(fs::read(output).expect("read output"), payload);
    }

    #[test]
    fn missing_tool_output_preserves_existing_destination() {
        let root = output_test_dir("missing-output");
        let output = root.join("output.a");
        fs::write(&output, b"existing").expect("write existing output");

        let error = install_streamed_output(&root.join("missing.a"), &output)
            .expect_err("missing source must fail");

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read(output).expect("read existing output"), b"existing");
    }

    #[test]
    fn failed_output_replacement_reclaims_the_staging_file() {
        let root = output_test_dir("failed-output-replacement");
        let source = root.join("source.a");
        let output = root.join("output.a");
        fs::write(&source, b"new archive").expect("write source");
        fs::create_dir(&output).expect("create incompatible destination");

        assert!(install_streamed_output(&source, &output).is_err());

        assert!(
            output.is_dir(),
            "failed publication must preserve destination"
        );
        let entries = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 2, "staging file must be reclaimed");
    }

    #[cfg(unix)]
    #[test]
    fn output_directory_rejects_intermediate_symlink() {
        use std::os::unix::fs::symlink;

        let root = output_test_dir("symlink-directory");
        let outside = root.join("outside");
        fs::create_dir(&outside).expect("create outside directory");
        let redirected = root.join("redirected");
        symlink(&outside, &redirected).expect("create directory symlink");

        let error = ensure_output_directory(&redirected.join("nested"))
            .expect_err("redirected output directory must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!outside.join("nested").exists());
    }

    #[cfg(unix)]
    #[test]
    fn output_file_rejects_final_symlink() {
        use std::os::unix::fs::symlink;

        let root = output_test_dir("symlink-file");
        let outside = root.join("outside");
        fs::write(&outside, b"preserved").expect("write outside file");
        let redirected = root.join("redirected");
        symlink(&outside, &redirected).expect("create file symlink");

        let error = write_output_file(&redirected, b"replacement")
            .expect_err("redirected output file must be rejected");
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::Other | io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
            ) || error.raw_os_error() == Some(libc::ELOOP)
        );
        assert_eq!(fs::read(&outside).expect("read outside file"), b"preserved");
    }
}
