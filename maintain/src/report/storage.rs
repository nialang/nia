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
    /// Optional bounds for an opt-in logical-size walk.
    pub measure: Option<Measure>,
}

/// Limits the cost of measuring immediate storage entries.
#[derive(Debug, Clone, Copy)]
pub struct Measure {
    /// Maximum descendant depth below each immediate entry.
    max_depth: usize,
    /// Maximum metadata entries visited across the whole report.
    max_entries: usize,
}

impl Options {
    /// Creates an inventory rooted at `target` below the repository.
    pub fn for_repository(repository: &Path) -> Self {
        Self {
            root: repository.join("target"),
            include_age: false,
            older_than_days: None,
            json: false,
            measure: None,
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
    #[serde(flatten)]
    pub measurement: Option<Measurement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Measurement {
    pub apparent_bytes: u64,
    pub measured_entries: usize,
    pub measurement_complete: bool,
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

const SHALLOW_LIMIT: usize = 100_000;

impl Measure {
    pub fn new(max_depth: usize, max_entries: usize) -> MaintainResult<Self> {
        if max_depth > 64 {
            return Err("--max-depth must not exceed 64".to_owned());
        }
        if !(1..=1_000_000).contains(&max_entries) {
            return Err("--max-entries must be between 1 and 1000000".to_owned());
        }
        Ok(Self {
            max_depth,
            max_entries,
        })
    }
}

fn inspect(path: &Path) -> MaintainResult<fs::Metadata> {
    fs::symlink_metadata(path)
        .map_err(|error| format!("failed to inspect {}: {error}", path.display()))
}

fn children(
    path: &Path,
) -> MaintainResult<impl Iterator<Item = MaintainResult<fs::DirEntry>> + '_> {
    let items = fs::read_dir(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    Ok(items.map(|item| {
        item.map_err(|error| format!("failed to enumerate {}: {error}", path.display()))
    }))
}

// Return an exact direct count only when the entire listing was consumed.
// The caller has already charged this node against the shared budget.
fn visit(
    path: &Path,
    metadata: &fs::Metadata,
    depth: usize,
    remaining: &mut usize,
    total: &mut Measurement,
) -> MaintainResult<Option<usize>> {
    total.measured_entries += 1;
    if nia_compat::is_link_or_reparse_point(metadata) {
        return Ok(None);
    }
    if metadata.is_file() {
        total.apparent_bytes = total
            .apparent_bytes
            .checked_add(metadata.len())
            .ok_or_else(|| format!("file lengths overflow at {}", path.display()))?;
    }
    if !metadata.is_dir() {
        return Ok(None);
    }
    let mut count = 0;
    for child in children(path)? {
        let child = child?;
        if depth == 0 || *remaining == 0 {
            total.measurement_complete = false;
            return Ok(None);
        }
        *remaining -= 1;
        count += 1;
        let child = child.path();
        visit(&child, &inspect(&child)?, depth - 1, remaining, total)?;
    }
    Ok(Some(count))
}

fn shallow_count(
    path: &Path,
    metadata: &fs::Metadata,
    remaining: &mut usize,
) -> MaintainResult<Option<usize>> {
    if !metadata.is_dir() || nia_compat::is_link_or_reparse_point(metadata) {
        return Ok(None);
    }
    let mut count = 0;
    for child in children(path)? {
        child?;
        if *remaining == 0 {
            return Ok(None);
        }
        *remaining -= 1;
        count += 1;
    }
    Ok(Some(count))
}

fn collect_at(options: &Options, now: SystemTime) -> MaintainResult<Vec<Entry>> {
    let root = &options.root;
    if nia_compat::is_link_or_reparse_point(&inspect(root)?) {
        return Err(format!(
            "inventory root is a link or reparse point: {}",
            root.display()
        ));
    }
    // Reserve one visit per top-level entry before spending any on descendants.
    let mut remaining = options
        .measure
        .map_or(SHALLOW_LIMIT, |limits| limits.max_entries);
    let mut paths = Vec::new();
    for item in children(root)? {
        let item = item?;
        remaining = remaining.checked_sub(1).ok_or_else(||
            "inventory root exceeds the entry budget, narrow --root or raise --max-entries with --measure-bytes".to_owned())?;
        paths.push(item.path());
    }
    paths.sort();
    let mut entries = Vec::new();
    for path in paths {
        let metadata = inspect(&path)?;
        let modified = metadata.modified().ok();
        let age = modified.and_then(|time| age_days(now, time));
        if let Some(limit) = options.older_than_days
            && age.is_none_or(|days| days < limit)
        {
            continue;
        }
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let (direct_children, measurement) = if let Some(limits) = options.measure {
            let mut total = Measurement {
                apparent_bytes: 0,
                measured_entries: 0,
                measurement_complete: true,
            };
            let count = visit(
                &path,
                &metadata,
                limits.max_depth,
                &mut remaining,
                &mut total,
            )?;
            (count, Some(total))
        } else {
            (shallow_count(&path, &metadata, &mut remaining)?, None)
        };
        entries.push(Entry {
            path,
            kind: classify_entry(root, &name),
            name,
            direct_children,
            modified_unix_seconds: modified.and_then(unix_seconds),
            age_days: if options.include_age || options.older_than_days.is_some() {
                age
            } else {
                None
            },
            measurement,
        });
    }
    Ok(entries)
}

/// Prints a bounded first-level storage inventory.
pub fn run(options: &Options) -> MaintainResult<()> {
    let entries = collect_at(options, SystemTime::now())?;
    let include_age = options.include_age || options.older_than_days.is_some();
    if options.json {
        let encoded = serde_json::to_string_pretty(&entries)
            .map_err(|error| format!("failed to encode storage inventory: {error}"))?;
        println!("{encoded}");
    } else {
        println!(
            "path\tkind\tdirect_children\tmodified_unix_seconds{}{}",
            if include_age { "\tage_days" } else { "" },
            if options.measure.is_some() {
                "\tapparent_bytes\tmeasured_entries\tmeasurement_complete"
            } else {
                ""
            }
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
            let measured = entry.measurement.map_or_else(String::new, |m| {
                format!(
                    "\t{}\t{}\t{}",
                    m.apparent_bytes, m.measured_entries, m.measurement_complete
                )
            });
            println!(
                "{}\t{}\t{}\t{}{}{}",
                entry.path.display(),
                entry.kind.as_str(),
                entry
                    .direct_children
                    .map_or_else(|| "-".to_owned(), |count| count.to_string()),
                entry
                    .modified_unix_seconds
                    .map_or_else(|| "-".to_owned(), |seconds| seconds.to_string()),
                age,
                measured
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDirectory;

    fn options(root: &Path) -> Options {
        Options {
            root: root.to_path_buf(),
            include_age: true,
            ..Options::for_repository(root)
        }
    }

    #[test]
    fn inventory_counts_only_immediate_children_and_classifies_entries() {
        let root = TestDirectory::new("storage");
        fs::create_dir_all(root.path().join("debug/nested/deep")).unwrap();
        fs::create_dir_all(root.path().join("test-scratch/one/two")).unwrap();
        fs::create_dir_all(root.path().join("compiler-cache/entry")).unwrap();
        fs::create_dir_all(root.path().join("darwin-evidence/run")).unwrap();
        fs::write(root.path().join("notes.txt"), "ok").unwrap();

        let entries = collect_at(
            &options(root.path()),
            UNIX_EPOCH + Duration::from_secs(172_800),
        )
        .unwrap();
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
            &options(root.path()),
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
        let entries = collect_at(&options(&scratch), SystemTime::now()).unwrap();
        assert_eq!(entries[0].kind, Kind::TestScratch);
    }

    #[test]
    fn bounded_measurement_sums_file_lengths_within_depth() {
        let root = TestDirectory::new("storage-measure");
        let tree = root.path().join("tree");
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::write(tree.join("small.txt"), b"12345").unwrap();
        fs::write(tree.join("nested/large.txt"), b"1234567").unwrap();
        let measure = |depth, budget| {
            let mut opts = options(root.path());
            opts.measure = Some(Measure::new(depth, budget).unwrap());
            collect_at(&opts, SystemTime::now()).unwrap().remove(0)
        };
        let full = measure(2, 4);
        assert_eq!(full.direct_children, Some(2));
        assert_eq!(
            full.measurement,
            Some(Measurement {
                apparent_bytes: 12,
                measured_entries: 4,
                measurement_complete: true
            })
        );
        let partial = measure(1, 10);
        assert_eq!(partial.direct_children, Some(2));
        assert_eq!(
            partial.measurement,
            Some(Measurement {
                apparent_bytes: 5,
                measured_entries: 3,
                measurement_complete: false
            })
        );
        let top = measure(0, 1);
        assert_eq!(top.direct_children, None);
        assert!(!top.measurement.unwrap().measurement_complete);
    }
}
