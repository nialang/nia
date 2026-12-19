use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::MaintainResult;

mod cargo;
mod layout;
pub use layout::Kind;
use layout::Layout;

/// Options for the bounded storage inventory.
#[derive(Debug, Clone)]
pub struct Options {
    /// Directory whose immediate children are inspected.
    pub root: PathBuf,
    /// Focus the descendant budget on this exact immediate child.
    pub entry: Option<String>,
    /// Aggregate immediate members under one selected Cargo directory.
    pub group_cargo: bool,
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
    max_descendants: Option<usize>,
}

impl Options {
    /// Creates an inventory rooted at `target` below the repository.
    pub fn for_repository(repository: &Path) -> Self {
        Self {
            root: repository.join("target"),
            entry: None,
            group_cargo: false,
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
    pub measurement_status: &'static str,
}

#[derive(Default)]
struct Walk {
    apparent_bytes: u64,
    measured_entries: usize,
    depth_limited: bool,
    entry_limited: bool,
}

impl Walk {
    fn finish(self, capped: bool) -> Measurement {
        Measurement {
            apparent_bytes: self.apparent_bytes,
            measured_entries: self.measured_entries,
            measurement_complete: !self.depth_limited && !self.entry_limited,
            measurement_status: match (self.depth_limited, self.entry_limited) {
                (false, false) => "complete",
                (true, false) => "depth-limit",
                (true, true) if capped => "depth-and-descendant-limit",
                (false, true) if capped => "descendant-limit",
                (false, true) if self.measured_entries == 1 => "skipped-entry-limit",
                (false, true) => "entry-limit",
                (true, true) => "depth-and-entry-limit",
            },
        }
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
            max_descendants: None,
        })
    }

    /// Limit each row separately, within the report's shared budget.
    pub fn with_descendant_limit(mut self, cap: usize) -> MaintainResult<Self> {
        if cap == 0 {
            return Err("--max-descendants must be positive".to_owned());
        }
        self.max_descendants = Some(cap);
        Ok(self)
    }

    fn row(
        self,
        path: &Path,
        metadata: &fs::Metadata,
        remaining: &mut usize,
        observe: impl FnMut(&Path, &fs::Metadata),
    ) -> MaintainResult<(Option<usize>, Measurement)> {
        let allowance = self.max_descendants.unwrap_or(*remaining).min(*remaining);
        let mut left = allowance;
        let mut total = Walk::default();
        let count = visit_with_children(
            path,
            metadata,
            self.max_depth,
            &mut left,
            &mut total,
            observe,
        )?;
        let capped = allowance < *remaining;
        *remaining -= allowance - left;
        Ok((count, total.finish(capped)))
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

// The top-level listing has already been reserved. Never start a new
// directory listing without a visit left to spend on its first child.
fn count_children(
    path: &Path,
    remaining: &mut usize,
    mut on_child: impl FnMut(fs::DirEntry, &mut usize) -> MaintainResult<()>,
) -> MaintainResult<Option<usize>> {
    if *remaining == 0 {
        return Ok(None);
    }
    let mut count = 0;
    for child in children(path)? {
        if *remaining == 0 {
            return Ok(None);
        }
        *remaining -= 1;
        count += 1;
        on_child(child?, remaining)?;
    }
    Ok(Some(count))
}

// The caller has already charged this node against the shared budget.
fn visit(
    path: &Path,
    metadata: &fs::Metadata,
    depth: usize,
    remaining: &mut usize,
    total: &mut Walk,
) -> MaintainResult<Option<usize>> {
    visit_with_children(path, metadata, depth, remaining, total, |_, _| {})
}

fn visit_with_children(
    path: &Path,
    metadata: &fs::Metadata,
    depth: usize,
    remaining: &mut usize,
    total: &mut Walk,
    mut observe: impl FnMut(&Path, &fs::Metadata),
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
    if depth == 0 {
        total.depth_limited = true;
        return Ok(None);
    }
    let count = count_children(path, remaining, |child, remaining| {
        let child = child.path();
        let metadata = inspect(&child)?;
        observe(&child, &metadata);
        visit(&child, &metadata, depth - 1, remaining, total)?;
        Ok(())
    })?;
    if count.is_none() {
        total.entry_limited = true;
    }
    Ok(count)
}

fn shallow_count(
    path: &Path,
    metadata: &fs::Metadata,
    remaining: &mut usize,
) -> MaintainResult<Option<usize>> {
    if !metadata.is_dir() || nia_compat::is_link_or_reparse_point(metadata) {
        return Ok(None);
    }
    count_children(path, remaining, |_, _| Ok(()))
}

// Reserve a whole level before spending any visits on its descendants.
fn reserve_level(root: &Path, remaining: &mut usize) -> MaintainResult<Vec<PathBuf>> {
    if *remaining == 0 {
        return Err("no budget to list directory, raise --max-entries".to_owned());
    }
    let mut paths = Vec::new();
    for item in children(root)? {
        let item = item?;
        *remaining = remaining.checked_sub(1).ok_or_else(||
            "inventory root exceeds the entry budget, narrow --root or raise --max-entries with --measure-bytes".to_owned())?;
        paths.push(item.path());
    }
    paths.sort();
    Ok(paths)
}

fn inventory_root(options: &Options, remaining: &mut usize) -> MaintainResult<Vec<PathBuf>> {
    let root = &options.root;
    if nia_compat::is_link_or_reparse_point(&inspect(root)?) {
        return Err(format!(
            "inventory root is a link or reparse point: {}",
            root.display()
        ));
    }
    let paths = reserve_level(root, remaining)?;
    if let Some(selected) = options.entry.as_deref()
        && !paths
            .iter()
            .any(|path| path.file_name() == Some(selected.as_ref()))
    {
        return Err(format!(
            "--entry {selected:?} not found under {}",
            root.display()
        ));
    }
    Ok(paths)
}

fn collect_at(options: &Options, now: SystemTime) -> MaintainResult<Vec<Entry>> {
    let mut remaining = options
        .measure
        .map_or(SHALLOW_LIMIT, |limits| limits.max_entries);
    let paths = inventory_root(options, &mut remaining)?;
    let mut entries = Vec::new();
    let mut layout = Layout::new(&options.root);
    let mut pending = Vec::new();
    for path in paths {
        let metadata = inspect(&path)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let kind = layout.observe(&name, &metadata);
        if let Some(selected) = options.entry.as_deref()
            && path.file_name() != Some(selected.as_ref())
        {
            continue;
        }
        let modified = metadata.modified().ok();
        let age = modified.and_then(|time| age_days(now, time));
        if let Some(limit) = options.older_than_days
            && age.is_none_or(|days| days < limit)
        {
            continue;
        }
        let (direct_children, measurement) = if let Some(limits) = options.measure {
            let (count, total) = limits.row(&path, &metadata, &mut remaining, |_, _| {})?;
            (count, Some(total))
        } else {
            (shallow_count(&path, &metadata, &mut remaining)?, None)
        };
        if kind == Kind::Other && (metadata.is_dir() || metadata.is_file()) {
            pending.push((entries.len(), metadata.is_dir()));
        }
        entries.push(Entry {
            name: name.into_owned(),
            path,
            kind,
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
    for (index, directory) in pending {
        let entry = &mut entries[index];
        if let Some(kind) = layout.sibling_kind(&entry.name, directory) {
            entry.kind = kind;
        }
    }
    Ok(entries)
}

/// Prints a bounded first-level storage inventory.
pub fn run(options: &Options) -> MaintainResult<()> {
    if options.group_cargo {
        return cargo::run(options);
    }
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
                "\tapparent_bytes\tmeasured_entries\tmeasurement_complete\tmeasurement_status"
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
                    "\t{}\t{}\t{}\t{}",
                    m.apparent_bytes,
                    m.measured_entries,
                    m.measurement_complete,
                    m.measurement_status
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
        let modified = inspect(&root.path().join("old.txt"))
            .unwrap()
            .modified()
            .unwrap();
        let entries = collect_at(
            &options(root.path()),
            modified + Duration::from_secs(172_800),
        )
        .unwrap();
        let old = entries
            .iter()
            .find(|entry| entry.name == "old.txt")
            .unwrap();
        assert_eq!(old.age_days, Some(2));
    }

    #[test]
    fn filtering_out_newer_markers_preserves_directory_roles() {
        let fixture = TestDirectory::new("storage-marker-age");
        let digest = "a".repeat(64);
        for (directory, name, marker, expected) in [
            (
                "debug",
                "deps",
                ".cargo-build-lock".to_owned(),
                Kind::CargoDependencies,
            ),
            (
                "nia-0123456789abcdef",
                "process-42",
                "process-42.lease".to_owned(),
                Kind::TestProcessScratch,
            ),
            (
                "nia_test_artifact_caches/workspace-0123456789abcdef",
                digest.as_str(),
                format!("{digest}.lease"),
                Kind::TestArtifactCache,
            ),
        ] {
            let root = fixture.path().join(directory);
            let data = root.join(name);
            fs::create_dir_all(&data).unwrap();
            if name == "deps" {
                fs::create_dir(root.join("build")).unwrap();
            }
            let reference = inspect(&data).unwrap().modified().unwrap();
            fs::File::create(root.join(&marker))
                .unwrap()
                .set_modified(reference + Duration::from_secs(86400))
                .unwrap();
            let mut opts = options(&root);
            opts.older_than_days = Some(0);
            let rows = collect_at(&opts, reference).unwrap();
            assert!(!rows.iter().any(|entry| entry.name == marker));
            let entry = rows.iter().find(|entry| entry.name == name).unwrap();
            assert_eq!(entry.kind, expected);
            assert_eq!(entry.age_days, Some(0));
        }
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
    fn exhausted_walk_never_opens_an_unvisited_directory() {
        let fixture = TestDirectory::new("storage-limit");
        let path = fixture.path().join("gone");
        fs::create_dir(&path).unwrap();
        let metadata = inspect(&path).unwrap();
        fs::remove_dir(&path).unwrap();
        // A directory could be gone or inaccessible by the time traversal
        // reaches it. No I/O is permitted past either limit.
        assert_eq!(shallow_count(&path, &metadata, &mut 0).unwrap(), None);
        for (depth, mut remaining) in [(0, 3), (2, 0)] {
            let mut total = Walk::default();
            assert_eq!(
                visit(&path, &metadata, depth, &mut remaining, &mut total).unwrap(),
                None
            );
            assert_eq!(total.measured_entries, 1);
            assert!(!total.finish(false).measurement_complete);
        }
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
                measurement_complete: true,
                measurement_status: "complete",
            })
        );
        let partial = measure(1, 10);
        assert_eq!(partial.direct_children, Some(2));
        assert_eq!(
            partial.measurement,
            Some(Measurement {
                apparent_bytes: 5,
                measured_entries: 3,
                measurement_complete: false,
                measurement_status: "depth-limit",
            })
        );
        let top = measure(0, 1);
        assert_eq!(top.direct_children, None);
        assert!(!top.measurement.unwrap().measurement_complete);
    }
}
