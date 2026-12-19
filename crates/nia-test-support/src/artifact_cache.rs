// SPDX-License-Identifier: GPL-3.0-or-later
//! Process-lifetime compiler fixture and shared artifact cache generations.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

use super::{
    FileLock, lock_registry, nia_command_with_resource_root, workspace_root, workspace_temp_root,
};
use nia_compat::{cache_namespace::open_existing_lease, is_link_or_reparse_point};

/// One immutable compiler image per test suite. Keep this in a static LazyLock
/// so the image is read once and the lease outlives every returned command.
pub struct TestCompiler {
    program: PathBuf,
    root: PathBuf,
    _lease: FileLock,
}

impl TestCompiler {
    /// Bind the compiler built by Cargo before issuing any commands.
    pub fn new(program: impl AsRef<Path>) -> Self {
        let program = program.as_ref();
        Self::open(program, &workspace_temp_root("nia_test_artifact_caches"))
            .unwrap_or_else(|error| panic!("prepare test compiler {}: {error}", program.display()))
    }

    fn open(program: &Path, base: &Path) -> io::Result<Self> {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(File::open(program)?)?;
        let digest = hasher.finalize().to_hex();
        let root = base.join(digest.as_str());
        let _registry = lock_registry(base)?;
        let lease_path = root.with_extension("lease");
        let exists = directory_exists(&root)?;
        let lease = match fs::symlink_metadata(&lease_path) {
            Ok(metadata) if metadata.is_file() && !is_link_or_reparse_point(&metadata) => {
                open_existing_lease(&lease_path)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && exists => {
                return Err(io::Error::other(format!(
                    "refusing to adopt unleased cache {}",
                    root.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => File::create_new(&lease_path)?,
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "invalid cache lease {}",
                    lease_path.display()
                )));
            }
        };
        // Publish the lease first. An interruption can leave an orphan lease,
        // but never an unowned directory that pruning would have to adopt.
        let lease = FileLock::shared(lease)?;
        lease.set_modified(SystemTime::now())?;
        if !exists {
            fs::create_dir(&root)?;
        }
        prune(base, &root)?;
        Ok(Self {
            program: program.to_owned(),
            root,
            _lease: lease,
        })
    }

    /// Use this checkout's resources and the leased runner and product caches.
    pub fn command(&'static self) -> Command {
        let mut command =
            nia_command_with_resource_root(&self.program, workspace_root().join("lib"));
        command.env("NIA_TEST_SHARED_ARTIFACT_CACHE", &self.root);
        command
    }
}

fn directory_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_link_or_reparse_point(&metadata) => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "invalid cache directory {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

// Called under the registry lock. Only a regular, canonical sibling lease can
// authorize deletion. Keep the newest inactive generation in addition to all
// live ones. Ties in filesystem timestamps use digest order.
fn prune(base: &Path, current: &Path) -> io::Result<()> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(base)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(digest) = name.to_str().and_then(|name| name.strip_suffix(".lease")) else {
            continue;
        };
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            continue;
        }
        let root = base.join(digest);
        if root == current {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.is_file()
            && !is_link_or_reparse_point(&metadata)
            && let Ok(time) = metadata.modified()
        {
            candidates.push((time, root));
        }
    }
    candidates.sort_unstable();
    let mut retained = false;
    for (_, root) in candidates.into_iter().rev() {
        if let Err(error) = retire(&root, &mut retained) {
            eprintln!(
                "warning: cannot reclaim test cache {}: {error}",
                root.display()
            );
        }
    }
    Ok(())
}

fn retire(root: &Path, retained: &mut bool) -> io::Result<()> {
    let path = root.with_extension("lease");
    let Some(lease) = FileLock::try_exclusive(open_existing_lease(&path)?)? else {
        return Ok(());
    };
    if directory_exists(root)? {
        if !*retained {
            *retained = true;
            return Ok(());
        }
        fs::remove_dir_all(root)?;
    }
    drop(lease);
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{prepare_command, test_dir, tests::TestProcess};
    use std::{
        process::Stdio,
        thread,
        time::{Duration, Instant, UNIX_EPOCH},
    };

    #[test]
    fn compiler_cache_separates_equal_metadata_and_reuses_identical_bytes() {
        let fixture = test_dir("compiler-cache-identity");
        let compiler = fixture.join("compiler");
        let base = fixture.join("cache");
        let stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let prepare = |contents: &[u8], time| {
            fs::write(&compiler, contents).unwrap();
            File::options()
                .write(true)
                .open(&compiler)
                .unwrap()
                .set_modified(time)
                .unwrap();
            TestCompiler::open(&compiler, &base).unwrap().root
        };
        assert!(TestCompiler::open(&compiler, &base).is_err());
        assert!(!base.exists());
        let first = prepare(b"first", stamp);
        let second = prepare(b"other", stamp);
        assert_ne!(first, second);
        assert_eq!(first, prepare(b"first", stamp + Duration::from_secs(2)));
    }

    // Order registrations explicitly even on coarse timestamp filesystems.
    fn stamp(image: u8) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 10 * u64::from(image))
    }

    fn generation(base: &Path, i: u8) -> PathBuf {
        let root = base.join(blake3::hash(&[i]).to_hex().as_str());
        fs::create_dir(&root).unwrap();
        File::create_new(root.with_extension("lease"))
            .unwrap()
            .set_modified(stamp(i))
            .unwrap();
        root
    }

    #[test]
    fn duplicated_descriptor_does_not_extend_a_compiler_registration() {
        let base = test_dir("cache-duplicated-descriptor");
        let compiler = base.join("compiler");
        fs::write(&compiler, [1]).unwrap();
        let first = TestCompiler::open(&compiler, &base).unwrap();
        let second = TestCompiler::open(&compiler, &base).unwrap();
        // Model a concurrent spawn holding a duplicate until exec. A
        // separate registration must still protect the same generation.
        let duplicate = first._lease.duplicate().unwrap();
        let stale = first.root.clone();
        first._lease.set_modified(stamp(1)).unwrap();
        drop(first);
        let recent = generation(&base, 2);
        let current = generation(&base, 3);
        let _registry = lock_registry(&base).unwrap();
        prune(&base, &current).unwrap();
        assert!(stale.is_dir());
        drop(second);
        prune(&base, &current).unwrap();
        assert!(!stale.try_exists().unwrap());
        assert!(recent.is_dir());
        drop(duplicate);
        assert!(!stale.with_extension("lease").try_exists().unwrap());
    }

    #[test]
    fn pruning_counts_only_inactive_owned_generations() {
        let base = test_dir("cache-retention");
        let active = generation(&base, 9);
        let lease = File::open(active.with_extension("lease")).unwrap();
        let _lease = FileLock::shared(lease).unwrap();
        let recent = generation(&base, 8);
        let stale = generation(&base, 7);
        let unowned = generation(&base, 6);
        fs::remove_file(unowned.with_extension("lease")).unwrap();
        let malformed = generation(&base, 5);
        fs::remove_file(malformed.with_extension("lease")).unwrap();
        fs::create_dir(malformed.with_extension("lease")).unwrap();
        let orphan = generation(&base, 10);
        fs::remove_dir(&orphan).unwrap();
        let compiler = base.join("compiler");
        fs::write(&compiler, [6]).unwrap();
        assert!(TestCompiler::open(&compiler, &base).is_err());
        assert!(!unowned.with_extension("lease").exists());
        fs::write(&compiler, [0]).unwrap();
        let current = TestCompiler::open(&compiler, &base).unwrap();
        assert!(current.root.exists());
        assert!(recent.exists());
        assert!(active.exists());
        assert!(unowned.exists());
        assert!(malformed.exists());
        assert!(!stale.exists());
        assert!(!stale.with_extension("lease").exists());
        assert!(!orphan.with_extension("lease").exists());
    }

    #[cfg(unix)]
    #[test]
    fn cache_registration_and_pruning_skip_links() {
        use std::os::unix::fs::symlink;
        let base = test_dir("cache-links");
        let outside = test_dir("outside");
        let compiler = base.join("compiler");
        let linked = generation(&base, 1);
        fs::remove_dir(&linked).unwrap();
        symlink(&*outside, &linked).unwrap();
        let lease = generation(&base, 2).with_extension("lease");
        fs::remove_file(&lease).unwrap();
        symlink(outside.join("absent"), &lease).unwrap();
        generation(&base, 3);
        for i in [1u8, 2] {
            fs::write(&compiler, [i]).unwrap();
            assert!(TestCompiler::open(&compiler, &base).is_err());
        }
        fs::write(&compiler, [4]).unwrap();
        TestCompiler::open(&compiler, &base).unwrap();
        assert!(linked.is_symlink());
        assert!(lease.is_symlink());
        assert!(!outside.join("absent").exists());
    }

    #[test]
    fn failed_retirement_preserves_the_lease_for_retry() {
        let base = test_dir("cache-retry");
        let blocked = generation(&base, 1);
        let lease = blocked.with_extension("lease");
        fs::remove_dir(&blocked).unwrap();
        fs::write(&blocked, b"unexpected file").unwrap();
        let recent = generation(&base, 2);
        let compiler = base.join("compiler");
        fs::write(&compiler, [0]).unwrap();
        let current = TestCompiler::open(&compiler, &base).unwrap();
        assert!(lease.is_file());
        assert_eq!(fs::read(&blocked).unwrap(), b"unexpected file");
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        TestCompiler::open(&compiler, &base).unwrap();
        assert!(!blocked.exists());
        assert!(!lease.exists());
        assert!(current.root.exists());
        assert!(recent.exists());
    }

    #[test]
    fn artifact_cache_pruning_respects_cross_process_leases() {
        const CHILD: &str = "NIA_TEST_CACHE_WORKER";
        if let Some(path) = std::env::var_os(CHILD) {
            let base = PathBuf::from(path);
            let _compiler = TestCompiler::open(&base.join("compiler"), &base).unwrap();
            fs::write(base.join("ready"), []).unwrap();
            thread::sleep(Duration::from_secs(30));
            panic!("cache worker was never terminated");
        }
        let base = test_dir("cache-cross-process");
        let compiler = base.join("compiler");
        fs::write(&compiler, [1]).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "artifact_cache::tests::artifact_cache_pruning_respects_cross_process_leases",
            ])
            .env(CHILD, &base)
            .stdout(Stdio::null());
        prepare_command(&mut command);
        let mut child = TestProcess(command.spawn().unwrap());
        let started = Instant::now();
        while !base.join("ready").exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(child.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(10));
        }
        let active = {
            let registration = TestCompiler::open(&compiler, &base).unwrap();
            registration._lease.set_modified(stamp(1)).unwrap();
            registration.root
        };
        fs::write(active.join("product"), [1]).unwrap();
        let other = base.join("other");
        let mut previous: Option<PathBuf> = None;
        let mut stale: Option<PathBuf> = None;
        for image in 2..=34 {
            fs::write(&other, [image]).unwrap();
            let current = TestCompiler::open(&other, &base).unwrap();
            assert_eq!(fs::read(active.join("product")).unwrap(), [1]);
            assert!(child.0.try_wait().unwrap().is_none());
            assert!(current.root.with_extension("lease").is_file());
            fs::write(current.root.join("product"), [image]).unwrap();
            current._lease.set_modified(stamp(image)).unwrap();
            if let Some(root) = stale {
                assert!(!root.try_exists().unwrap());
                assert!(!root.with_extension("lease").try_exists().unwrap());
            }
            if let Some(root) = &previous {
                assert_eq!(fs::read(root.join("product")).unwrap(), [image - 1]);
                assert!(root.with_extension("lease").is_file());
            }
            stale = previous.replace(current.root);
        }
        drop(child); // Forced exit must release the shared OS lease without Drop.
        let current = TestCompiler::open(&other, &base).unwrap();
        assert_eq!(fs::read(current.root.join("product")).unwrap(), [34]);
        assert_eq!(fs::read(stale.unwrap().join("product")).unwrap(), [33]);
        assert!(!active.try_exists().unwrap());
        assert!(!active.with_extension("lease").try_exists().unwrap());
    }
}
