use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::MaintainResult;

/// A coarse ownership label for one first-level storage entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    CargoBuild,
    TestScratch,
    Cache,
    CiEvidence,
    Other,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::CargoBuild => "cargo-build",
            Self::TestScratch => "test-scratch",
            Self::Cache => "cache",
            Self::CiEvidence => "ci-evidence",
            Self::Other => "other",
        }
    }
}

/// Options for the bounded storage inventory.
#[derive(Debug, Clone)]
pub struct Options {
    /// Directory whose immediate children are inspected.
    pub root: PathBuf,
    /// Include age in days in text and JSON output.
    pub include_age: bool,
    /// Include only entries at least this old. Implies `include_age`.
    pub older_than_days: Option<u64>,
    /// Emit JSON instead of the tab-separated text report.
    pub json: bool,
}

impl Options {
    /// Creates an inventory rooted at `target` below the repository.
    pub fn for_repository(repository: &Path) -> Self {
        Self {
            root: repository.join("target"),
            include_age: false,
            older_than_days: None,
            json: false,
        }
    }
}

/// One immediate child of the selected inventory root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub direct_children: Option<usize>,
    pub modified_unix_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_days: Option<u64>,
}

fn classify(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    if lower == "debug"
        || lower == "release"
        || lower == "doc"
        || lower.contains("-pc-")
        || lower.contains("-unknown-")
        || lower.contains("-apple-")
    {
        Kind::CargoBuild
    } else if lower == "scratch" || lower.contains("scratch") {
        Kind::TestScratch
    } else if lower == "cache" || lower.ends_with("-cache") || lower.contains("cache") {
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

fn classify_entry(root: &Path, name: &str) -> Kind {
    if root.file_name().is_some_and(|part| part == "test-scratch") {
        Kind::TestScratch
    } else {
        classify(name)
    }
}

fn unix_seconds(modified: SystemTime) -> Option<u64> {
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

fn age_days(now: SystemTime, modified: SystemTime) -> Option<u64> {
    now.duration_since(modified)
        .ok()
        .map(|age| age.as_secs() / Duration::from_secs(86_400).as_secs())
}

fn direct_children(path: &Path) -> MaintainResult<Option<usize>> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?;
    if !metadata.is_dir() {
        return Ok(None);
    }
    Ok(Some(
        fs::read_dir(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?
            .count(),
    ))
}

fn collect_at(root: &Path, now: SystemTime) -> MaintainResult<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(root)
        .map_err(|error| format!("failed to read inventory root {}: {error}", root.display()))?
    {
        let item = item.map_err(|error| {
            format!(
                "failed to inspect inventory root {}: {error}",
                root.display()
            )
        })?;
        let path = item.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?;
        let modified = metadata.modified().ok();
        let name = item.file_name().to_string_lossy().into_owned();
        entries.push(Entry {
            path,
            name: name.clone(),
            kind: classify_entry(root, &name),
            direct_children: direct_children(&item.path())?,
            modified_unix_seconds: modified.and_then(unix_seconds),
            age_days: modified.and_then(|time| age_days(now, time)),
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

/// Collects a bounded first-level inventory. No descendant files are visited.
pub fn collect(root: &Path) -> MaintainResult<Vec<Entry>> {
    collect_at(root, SystemTime::now())
}

/// Prints a bounded first-level storage inventory.
pub fn run(options: &Options) -> MaintainResult<()> {
    let mut entries = collect(&options.root)?;
    if let Some(limit) = options.older_than_days {
        entries.retain(|entry| entry.age_days.is_some_and(|age| age >= limit));
    }
    let include_age = options.include_age || options.older_than_days.is_some();
    if !include_age {
        for entry in &mut entries {
            entry.age_days = None;
        }
    }
    if options.json {
        let encoded = serde_json::to_string_pretty(&entries)
            .map_err(|error| format!("failed to encode storage inventory: {error}"))?;
        println!("{encoded}");
    } else {
        println!(
            "path\tkind\tdirect_children\tmodified_unix_seconds{}",
            if include_age { "\tage_days" } else { "" }
        );
        for entry in entries {
            let age = if include_age {
                format!(
                    "\t{}",
                    entry
                        .age_days
                        .map_or_else(|| "-".to_owned(), |days| days.to_string())
                )
            } else {
                String::new()
            };
            println!(
                "{}\t{}\t{}\t{}{}",
                entry.path.display(),
                entry.kind.as_str(),
                entry
                    .direct_children
                    .map_or_else(|| "-".to_owned(), |count| count.to_string()),
                entry
                    .modified_unix_seconds
                    .map_or_else(|| "-".to_owned(), |seconds| seconds.to_string()),
                age
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDirectory;

    #[test]
    fn inventory_counts_only_immediate_children_and_classifies_entries() {
        let root = TestDirectory::new("storage");
        fs::create_dir_all(root.path().join("debug/nested/deep")).unwrap();
        fs::create_dir_all(root.path().join("test-scratch/one/two")).unwrap();
        fs::create_dir_all(root.path().join("compiler-cache/entry")).unwrap();
        fs::create_dir_all(root.path().join("darwin-evidence/run")).unwrap();
        fs::write(root.path().join("notes.txt"), "ok").unwrap();

        let entries = collect_at(root.path(), UNIX_EPOCH + Duration::from_secs(172_800)).unwrap();
        let by_name = entries
            .into_iter()
            .map(|entry| (entry.name.clone(), entry))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(by_name["debug"].direct_children, Some(1));
        assert_eq!(by_name["debug"].kind, Kind::CargoBuild);
        assert_eq!(by_name["test-scratch"].kind, Kind::TestScratch);
        assert_eq!(by_name["compiler-cache"].kind, Kind::Cache);
        assert_eq!(by_name["darwin-evidence"].kind, Kind::CiEvidence);
        assert_eq!(by_name["notes.txt"].direct_children, None);
    }

    #[test]
    fn inventory_reports_age_without_descending_into_children() {
        let root = TestDirectory::new("storage-age");
        fs::write(root.path().join("old.txt"), "old").unwrap();
        let entries = collect_at(
            root.path(),
            SystemTime::now() + Duration::from_secs(172_800),
        )
        .unwrap();
        let old = entries
            .iter()
            .find(|entry| entry.name == "old.txt")
            .unwrap();
        assert!(old.age_days.is_some_and(|days| days >= 2));
    }

    #[test]
    fn inventory_marks_children_of_test_scratch_root_as_scratch() {
        let root = TestDirectory::new("storage-root");
        let scratch = root.path().join("test-scratch");
        fs::create_dir_all(scratch.join("old-flat-root")).unwrap();
        let entries = collect_at(&scratch, SystemTime::now()).unwrap();
        assert_eq!(entries[0].kind, Kind::TestScratch);
    }
}
