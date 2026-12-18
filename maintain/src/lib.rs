//! Repository audits, evidence reports, and repeatable maintenance baselines.
pub mod audit;
pub mod baseline;
pub mod report;
pub mod system;

use std::fs;
use std::path::{Path, PathBuf};

/// Result type used by maintenance commands and reports.
pub type MaintainResult<T> = Result<T, String>;

/// Unique temporary directory removed on drop unless explicitly persisted.
pub struct TemporaryDirectory {
    owner: Option<nia_compat::TemporaryDirectory>,
}

impl TemporaryDirectory {
    /// Creates a uniquely named directory below the configured temporary root.
    pub fn new(prefix: &str) -> MaintainResult<Self> {
        let root = nia_compat::configured_temporary_root();
        fs::create_dir_all(&root).map_err(|error| {
            format!(
                "failed to create temporary root {}: {error}",
                root.display()
            )
        })?;
        let owner = nia_compat::TemporaryDirectory::create_in(&root, prefix).map_err(|error| {
            format!(
                "failed to create temporary directory below {}: {error}",
                root.display()
            )
        })?;
        Ok(Self { owner: Some(owner) })
    }

    /// Returns the directory path while this owner remains temporary.
    pub fn path(&self) -> &Path {
        self.owner
            .as_ref()
            .map(nia_compat::TemporaryDirectory::path)
            .expect("temporary directory was persisted")
    }

    /// Transfers ownership of the directory path and disables cleanup on drop.
    pub fn persist(mut self) -> PathBuf {
        let owner = self
            .owner
            .take()
            .expect("temporary directory was persisted");
        let path = owner.path().to_path_buf();
        owner.persist();
        path
    }
}

/// Returns the canonical repository root containing this maintenance crate.
pub fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("nia-maintain must live under the repository root")
}

/// Resolves a relative path against the current process directory.
pub fn absolute_path(path: &Path) -> MaintainResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .map_err(|error| format!("failed to resolve {}: {error}", path.display()))
    }
}

/// Parses a non-negative integer option value with contextual diagnostics.
pub fn parse_usize(value: &str, option: &str) -> MaintainResult<usize> {
    value
        .parse()
        .map_err(|_| format!("{option} requires a non-negative integer, found {value:?}"))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::Path;

    pub struct TestDirectory {
        owner: nia_test_support::TestDir,
    }

    impl TestDirectory {
        pub fn new(name: &str) -> Self {
            Self {
                owner: nia_test_support::test_dir(&format!("nia-maintain-{name}")),
            }
        }

        pub fn path(&self) -> &Path {
            &self.owner
        }

        pub fn write(&self, relative: &str, contents: &str) {
            let path = self.owner.join(relative);
            fs::create_dir_all(path.parent().expect("test file parent"))
                .expect("create test file parent");
            fs::write(path, contents).expect("write test file");
        }
    }

    #[test]
    fn owned_test_directory_is_removed_when_guard_drops() {
        let path = {
            let directory = TestDirectory::new("owner-drop");
            directory.write("nested/value.txt", "owned");
            assert!(directory.path().join("nested/value.txt").is_file());
            directory.path().to_path_buf()
        };
        assert!(!path.exists());
    }

    #[test]
    fn maintenance_temporary_directory_uses_shared_root_and_cleans_up() {
        let configured_root = nia_compat::configured_temporary_root();
        let path = {
            let directory = crate::TemporaryDirectory::new("nia-maintain-contract-")
                .expect("create maintenance temporary directory");
            let path = directory.path().to_path_buf();
            assert!(path.starts_with(configured_root));
            assert!(path.is_dir());
            path
        };
        assert!(!path.exists());
    }

    #[test]
    fn maintenance_temporary_directory_persist_transfers_ownership() {
        let path = crate::TemporaryDirectory::new("nia-maintain-persist-")
            .expect("create maintenance temporary directory")
            .persist();
        assert!(path.is_dir());
        fs::remove_dir_all(path).expect("test removes persisted temporary directory");
    }
}
