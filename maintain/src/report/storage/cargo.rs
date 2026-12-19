//! Read-only aggregation of Cargo filename hints within the inventory budget.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::path::Path;

use serde::Serialize;

use super::{Kind, Layout, Options, inspect, inventory_root, reserve_level};
use crate::MaintainResult;

#[derive(Serialize)]
struct Group {
    stem: Option<String>,
    members: usize,
    distinct_hashes: Option<usize>,
    incomplete_members: usize,
    apparent_bytes: u64,
    measured_entries: usize,
    measurement_complete: bool,
}

fn hex_hash(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn hashed_stem(name: &str) -> Option<(&str, &str)> {
    let (stem, hash) = name.rsplit_once('-')?;
    hex_hash(hash).then_some((stem, hash))
}

fn dependency(name: &str) -> Option<(&str, &str)> {
    if let Some(object) = name.strip_suffix(".rcgu.o") {
        // A rustc codegen unit repeats the target name and carries a
        // separate codegen hash. Only the first hash identifies the unit.
        let (target, rest) = object.split_once('.')?;
        let (stem, hash) = hashed_stem(target)?;
        let (repeated, rest) = rest.split_once('.')?;
        let (codegen, index) = rest.split_once("-cgu.")?;
        return (stem == repeated
            && hex_hash(codegen)
            && !index.is_empty()
            && index.bytes().all(|b| b.is_ascii_digit()))
        .then_some((stem, hash));
    }
    let (file, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    match ext {
        "rlib" | "rmeta" | "so" | "dylib" => hashed_stem(file.strip_prefix("lib")?),
        "" | "exe" | "pdb" | "dll" | "d" => hashed_stem(file),
        _ => None,
    }
}

fn stem<'a>(
    kind: Kind,
    name: &'a str,
    metadata: &Metadata,
    nested_hashes: &[String],
    direct_children: Option<usize>,
) -> Option<(&'a str, Option<&'a str>)> {
    if nia_compat::is_link_or_reparse_point(metadata) {
        return None;
    }
    let (stem, hash) = match kind {
        Kind::CargoIncremental if metadata.is_dir() => {
            let (stem, hash) = name.rsplit_once('-')?;
            (hash.len() == 13
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
            .then_some((stem, Some(hash)))?
        }
        Kind::CargoBuildIntermediates if metadata.is_dir() => {
            // Cargo 1.100 stores units under a named parent. Older build
            // script directories include the unit hash in their own name.
            if nested_hashes.is_empty() {
                // A package name can itself end in a hash-like suffix.
                // Rule out unseen nested units before stripping it.
                direct_children?;
                let (stem, hash) = hashed_stem(name)?;
                (stem, Some(hash))
            } else {
                (name, None)
            }
        }
        Kind::CargoDependencies if metadata.is_file() => {
            let (stem, hash) = dependency(name)?;
            (stem, Some(hash))
        }
        _ => return None,
    };
    (!stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some((stem, hash))
}

fn collect(options: &Options) -> MaintainResult<Vec<Group>> {
    let mut limits = options
        .measure
        .ok_or("--group-cargo requires --measure-bytes")?;
    limits.max_depth = limits
        .max_depth
        .checked_sub(1)
        .ok_or("--group-cargo requires --max-depth of at least 1")?;
    if options.include_age || options.older_than_days.is_some() {
        return Err("--group-cargo cannot filter or display individual ages".into());
    }
    let selected = options
        .entry
        .as_deref()
        .ok_or("--group-cargo requires --entry build, incremental or deps")?;
    let mut remaining = limits.max_entries;
    let mut layout = Layout::new(&options.root);
    let mut directory = None;
    for path in inventory_root(options, &mut remaining)? {
        let metadata = inspect(&path)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let kind = layout.observe(name, &metadata);
        if name == selected && metadata.is_dir() && kind != Kind::Link {
            directory = Some(path);
        }
    }
    let Some(
        kind @ (Kind::CargoBuildIntermediates | Kind::CargoDependencies | Kind::CargoIncremental),
    ) = layout.sibling_kind(selected, true)
    else {
        return Err(
            "--group-cargo requires build, incremental or deps in a recognized Cargo profile"
                .into(),
        );
    };
    let directory = directory.ok_or("--group-cargo requires a real directory")?;
    let mut groups = BTreeMap::new();
    for path in reserve_level(&directory, &mut remaining)? {
        let metadata = inspect(&path)?;
        let mut children = Vec::new();
        let (direct_children, measurement) =
            limits.row(&path, &metadata, &mut remaining, |child: &Path, meta| {
                if kind == Kind::CargoBuildIntermediates
                    && meta.is_dir()
                    && !nia_compat::is_link_or_reparse_point(meta)
                    && let Some(hash) = child.file_name().and_then(|s| s.to_str())
                    && hex_hash(hash)
                {
                    children.push(hash.to_owned());
                }
            })?;
        let (name, hash) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| stem(kind, s, &metadata, &children, direct_children))
            .map_or((None, None), |(name, hash)| (Some(name.to_owned()), hash));
        let (group, seen) = groups.entry(name.clone()).or_insert_with(|| {
            (
                Group {
                    stem: name,
                    members: 0,
                    distinct_hashes: None,
                    incomplete_members: 0,
                    apparent_bytes: 0,
                    measured_entries: 0,
                    measurement_complete: true,
                },
                BTreeSet::new(),
            )
        });
        if group.stem.is_some() {
            seen.extend(children);
            if let Some(hash) = hash {
                seen.insert(hash.to_owned());
            }
            group.distinct_hashes = Some(seen.len());
        }
        group.members += 1;
        group.measured_entries += measurement.measured_entries;
        group.incomplete_members += usize::from(!measurement.measurement_complete);
        group.measurement_complete &= measurement.measurement_complete;
        group.apparent_bytes = group
            .apparent_bytes
            .checked_add(measurement.apparent_bytes)
            .ok_or("Cargo group size overflow")?;
    }
    let mut groups: Vec<_> = groups.into_values().map(|(group, _)| group).collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.apparent_bytes));
    Ok(groups)
}

pub(super) fn run(options: &Options) -> MaintainResult<()> {
    let groups = collect(options)?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&groups).map_err(|error| error.to_string())?
        );
    } else {
        println!(
            "stem\tmembers\tdistinct_hashes\tincomplete_members\tapparent_bytes\tmeasured_entries\tmeasurement_complete"
        );
        for g in groups {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                g.stem.as_deref().unwrap_or("<unknown>"),
                g.members,
                g.distinct_hashes
                    .map_or_else(|| "-".to_owned(), |n| n.to_string()),
                g.incomplete_members,
                g.apparent_bytes,
                g.measured_entries,
                g.measurement_complete
            );
        }
    }
    Ok(())
}
