//! Real Cargo builds with all generated state inside an owned test directory.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use nia_test_support::{CommandExt, TestDir, test_dir};
use serde_json::Value;

use super::{groups, kinds, report, stamp};
use Rebuild::*;

enum Rebuild {
    Cold,
    Edited,
    Warm,
}

struct Fixture {
    root: TestDir,
    host: Option<String>,
    settled: SystemTime,
    changed: SystemTime,
}

impl Fixture {
    fn new() -> Self {
        let now = SystemTime::now();
        let fixture = Self {
            root: test_dir("storage-live-cargo"),
            host: None,
            settled: now - Duration::from_secs(86400),
            changed: now + Duration::from_secs(86400),
        };
        fs::create_dir(fixture.root.join("src")).unwrap();
        fixture.write(
            "Cargo.toml",
            r#"[workspace]
[package]
name = "storage-fixture"
version = "0.0.0"
edition = "2024"
[features]
alternate = []
"#,
        );
        fixture.write("src/lib.rs", "pub fn value() -> u8 { 1 }");
        fixture
    }

    fn with_explicit_target(mut self) -> Self {
        let info = String::from_utf8(self.cargo(&["-Vv"])).unwrap();
        let host = info
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        self.host = Some(host.to_owned());
        self.write(
            "build.rs",
            r#"fn main() { println!("cargo:rerun-if-changed=build.rs"); }"#,
        );
        self
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        fs::write(&path, text).unwrap();
        stamp(&path, self.settled);
    }

    fn cargo(&self, args: &[&str]) -> Vec<u8> {
        let output = Command::new(env!("CARGO"))
            .current_dir(&self.root)
            .args(args)
            .arg("--offline")
            .env("CARGO_TARGET_DIR", self.root.join("artifacts"))
            .env("CARGO_BUILD_BUILD_DIR", self.root.join("work"))
            .env("CARGO_INCREMENTAL", "1")
            .env_remove("CARGO_BUILD_TARGET")
            .output_timeout_for_build("isolated Cargo inventory");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn compile(&self, feature: &str, state: Rebuild) {
        let host = self.host.as_deref();
        let mut args = vec![
            if host.is_some() { "build" } else { "check" },
            "-j",
            "1",
            "--message-format=json",
            "--features",
            feature,
        ];
        if let Some(host) = host {
            args.extend(["--target", host]);
        }
        let stdout = self.cargo(&args);
        let mut seen = BTreeMap::new();
        for event in serde_json::Deserializer::from_slice(&stdout)
            .into_iter::<Value>()
            .map(Result::unwrap)
        {
            if event["reason"] != "compiler-artifact" {
                continue;
            }
            let name = event["target"]["name"].as_str().unwrap().to_owned();
            if let Some(host) = host {
                let expected = match name.as_str() {
                    "build-script-build" => self.root.join("work/debug"),
                    "storage_fixture" => self.root.join("artifacts").join(host).join("debug"),
                    _ => panic!("unexpected artifact: {event}"),
                }
                .canonicalize()
                .unwrap();
                assert!(
                    event["filenames"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|path| Path::new(path.as_str().unwrap())
                            .canonicalize()
                            .is_ok_and(|path| path.starts_with(&expected))),
                    "{event}"
                );
            }
            let is_fresh = event["fresh"].as_bool().unwrap();
            assert!(seen.insert(name, is_fresh).is_none(), "{event}");
        }
        let mut expected = BTreeMap::from([("storage_fixture".to_owned(), matches!(state, Warm))]);
        if host.is_some() {
            expected.insert("build-script-build".to_owned(), !matches!(state, Cold));
        }
        assert_eq!(seen, expected, "{args:?}");
    }
}

type Snapshot = BTreeMap<PathBuf, Vec<Value>>;

fn inventory(profile: &Path, snapshot: &mut Snapshot) {
    let output = report(
        profile,
        &[
            "--measure-bytes",
            "--max-depth",
            "5",
            "--max-entries",
            "2000",
            "--json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    for row in rows {
        let entry = row["name"].as_str().unwrap();
        let kind = match entry {
            "build" => "cargo-build-intermediates",
            "deps" => "cargo-dependencies",
            "incremental" => "cargo-incremental",
            _ => continue,
        };
        assert_eq!(row["kind"], kind);
        assert_eq!(row["measurement_status"], "complete");
        let grouped = groups(profile, entry, "2000");
        assert!(grouped.iter().all(|g| g["measurement_complete"] == true));
        let sum = |key: &str| {
            grouped
                .iter()
                .map(|g| g[key].as_u64().unwrap())
                .sum::<u64>()
        };
        assert_eq!(row["apparent_bytes"], sum("apparent_bytes"));
        assert_eq!(row["measured_entries"], sum("measured_entries") + 1);
        assert_eq!(row["direct_children"], sum("members"));
        snapshot.insert(profile.join(entry), grouped);
    }
}

fn inspect(fixture: &Fixture, variants: u64) -> Snapshot {
    let host = fixture.host.as_deref();
    let mut target = fixture.root.join("work");
    if let Some(host) = host {
        target.push(host);
    }
    target.push("debug");
    let mut snapshot = Snapshot::new();
    inventory(&target, &mut snapshot);
    let incremental = &snapshot[&target.join("incremental")];
    assert_eq!(incremental.len(), 1);
    let group = &incremental[0];
    assert_eq!(group["stem"], "storage_fixture");
    assert_eq!(group["members"], variants);
    assert_eq!(group["distinct_hashes"], variants);
    assert!(group["apparent_bytes"].as_u64().unwrap() > 0);
    if host.is_some() {
        let tools = fixture.root.join("work/debug");
        inventory(&tools, &mut snapshot);
        for profile in [&tools, &target] {
            let units = &snapshot[&profile.join("build")];
            assert_eq!(units.len(), 1);
            assert_eq!(units[0]["stem"], "storage-fixture");
            assert!(units[0]["distinct_hashes"].as_u64().unwrap() >= variants);
        }
        let script = &snapshot[&tools.join("incremental")];
        assert_eq!(script.len(), 1);
        assert_eq!(script[0]["stem"], "build_script_build");
        assert_eq!(script[0]["distinct_hashes"], variants);
        if let Some(deps) = snapshot.get(&target.join("deps")) {
            assert!(
                deps.iter()
                    .any(|row| row["stem"] == "storage_fixture"
                        && row["distinct_hashes"] == variants)
            );
        }
    }
    snapshot
}

fn exercise(fixture: &Fixture) {
    let host = fixture.host.as_deref();
    fixture.compile("", Cold);
    if let Some(host) = host {
        let artifacts = fixture.root.join("artifacts").join(host).join("debug");
        assert!(artifacts.join("libstorage_fixture.rlib").is_file());
        assert_eq!(kinds(&artifacts, &[])["examples"], "cargo-examples");
    }
    let before = inspect(fixture, 1);
    fixture.compile("", Warm);
    assert_eq!(inspect(fixture, 1), before);

    // Place each edit after the previous compilation. Settle the unchanged
    // file before testing reuse, even on coarse clocks or across VM skew.
    let source = fixture.root.join("src/lib.rs");
    for value in [12, 123, 1] {
        fs::write(&source, format!("pub fn value() -> u8 {{ {value} }}")).unwrap();
        stamp(&source, fixture.changed);
        fixture.compile("", Edited);
        stamp(&source, fixture.settled);
        let edited = inspect(fixture, 1);
        if host.is_some() {
            for (path, rows) in &before {
                if path.starts_with(fixture.root.join("work/debug")) {
                    assert_eq!(&edited[path], rows, "library edit changed host tools");
                }
            }
        }
        fixture.compile("", Warm);
        assert_eq!(inspect(fixture, 1), edited);
    }

    fixture.compile("alternate", Cold);
    let variants = inspect(fixture, 2);
    for (path, rows) in &variants {
        eprintln!(
            "{} {} -> {}",
            path.strip_prefix(&fixture.root).unwrap().display(),
            serde_json::to_string(&before[path]).unwrap(),
            serde_json::to_string(rows).unwrap()
        );
    }
    for feature in ["", "alternate", ""] {
        fixture.compile(feature, Warm);
        assert_eq!(inspect(fixture, 2), variants);
    }
    let mut args = vec!["clean", "--dry-run", "-p", "storage-fixture"];
    if let Some(host) = host {
        args.extend(["--target", host]);
    }
    fixture.cargo(&args);
    assert_eq!(inspect(fixture, 2), variants);
}

#[test]
fn storage_tracks_cargo_edits_reuse_and_cleanup_preview() {
    exercise(&Fixture::new());
}

#[test]
fn explicit_target_splits_cargo_storage() {
    exercise(&Fixture::new().with_explicit_target());
}
