use std::{fs, path::Path, process::Command};

use nia_test_support::{CommandExt, test_dir};
use serde_json::Value;
use std::time::{Duration, SystemTime};

fn stamp(path: &Path, time: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn kinds(root: &Path, opts: &[&str]) -> std::collections::BTreeMap<String, String> {
    let output = report(root, &[&["--json"][..], opts].concat());
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    rows.into_iter()
        .map(|row| {
            (
                row["name"].as_str().unwrap().into(),
                row["kind"].as_str().unwrap().into(),
            )
        })
        .collect()
}

#[test]
fn cargo_profile_roles_require_real_sibling_markers() {
    let fixture = test_dir("storage-cargo");
    for profile in [
        "debug",
        "x86_64-pc-windows-msvc/debug",
        "aarch64-apple-darwin/release",
        "wsl-linux/x86_64-unknown-linux-gnu/custom",
    ] {
        let root = fixture.join(profile);
        for name in ["build", "deps", "incremental", ".fingerprint", "examples"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(root.join("incremental-old"), []).unwrap();
        assert_eq!(kinds(&root, &[])["build"], "other");
        let marker = root.join(".cargo-build-lock");
        fs::write(&marker, []).unwrap();
        let rows = kinds(
            &root,
            &["--measure-bytes", "--max-depth", "0", "--max-entries", "7"],
        );
        for (name, kind) in [
            ("build", "cargo-build-intermediates"),
            ("deps", "cargo-dependencies"),
            ("incremental", "cargo-incremental"),
            (".fingerprint", "cargo-fingerprints"),
            ("examples", "cargo-examples"),
            (".cargo-build-lock", "cargo-coordination"),
            ("incremental-old", "other"),
        ] {
            assert_eq!(rows[name], kind, "{profile}/{name}");
        }
        let now = SystemTime::now();
        stamp(&marker, now - Duration::from_secs(2 * 86400));
        stamp(
            &root.join("incremental-old"),
            now + Duration::from_secs(86400),
        );
        let rows = kinds(&root, &["--older-than-days", "1"]);
        assert_eq!(rows[".cargo-build-lock"], "cargo-coordination");
        assert!(!rows.contains_key("incremental-old"));
    }
}

#[test]
fn storage_tracks_cargo_edits_reuse_and_cleanup_preview() {
    let fixture = test_dir("storage-live-cargo");
    fs::create_dir(fixture.join("src")).unwrap();
    fs::write(fixture.join("src/lib.rs"), "pub fn value() -> u8 { 1 }").unwrap();
    fs::write(
        fixture.join("Cargo.toml"),
        "[workspace]\n[package]\nname = \"storage-fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[features]\nalternate = []\n",
    ).unwrap();
    let target = fixture.join("artifacts");
    let build = fixture.join("work");
    // Cargo compares source mtimes with the start of compilation. Put each
    // edit unambiguously after the previous check, then settle the unchanged
    // source before any warm checks, even with coarse clocks or VM skew.
    let source = fixture.join("src/lib.rs");
    let now = SystemTime::now();
    let settled = now - Duration::from_secs(86400);
    let changed = now + Duration::from_secs(86400);
    stamp(&fixture.join("Cargo.toml"), settled);
    stamp(&source, changed);
    let cargo = |args: &[&str]| {
        let output = Command::new(env!("CARGO"))
            .current_dir(&fixture)
            .args(args)
            .arg("--offline")
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_BUILD_BUILD_DIR", &build)
            .env("CARGO_INCREMENTAL", "1")
            .env_remove("CARGO_BUILD_TARGET")
            .output_timeout_for_build("isolated Cargo inventory");
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let check = |feature: &str, fresh: bool| {
        let stdout = cargo(&[
            "check",
            "-j",
            "1",
            "--message-format=json",
            "--features",
            feature,
        ]);
        let artifacts: Vec<_> = serde_json::Deserializer::from_slice(&stdout)
            .into_iter::<Value>()
            .map(Result::unwrap)
            .filter(|event| {
                event["reason"] == "compiler-artifact"
                    && event["target"]["name"] == "storage_fixture"
            })
            .collect();
        assert_eq!(artifacts.len(), 1, "{artifacts:?}");
        assert_eq!(artifacts[0]["fresh"], fresh, "features={feature:?}");
    };
    check("", false);
    stamp(&source, settled);
    let profile = build.join("debug");
    let rows = kinds(&profile, &[]);
    assert_eq!(rows["build"], "cargo-build-intermediates");
    assert_eq!(
        rows.get("incremental").map(String::as_str),
        Some("cargo-incremental"),
        "{rows:?}"
    );
    let inspect = |members: u64| {
        let output = report(
            &profile,
            &[
                "--entry",
                "incremental",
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
        assert_eq!(rows[0]["measurement_status"], "complete");
        let grouped = groups(&profile, "incremental", "2000");
        assert_eq!(grouped.len(), 1, "{grouped:?}");
        let group = &grouped[0];
        assert_eq!(group["stem"], "storage_fixture");
        assert_eq!(group["members"], members);
        assert_eq!(group["distinct_hashes"], members);
        assert_eq!(group["measurement_complete"], true);
        assert_eq!(group["apparent_bytes"], rows[0]["apparent_bytes"]);
        assert_eq!(
            group["measured_entries"].as_u64().unwrap() + 1,
            rows[0]["measured_entries"]
        );
        eprintln!("cargo_incremental {group}");
        grouped
    };
    let before = inspect(1);
    assert!(before[0]["apparent_bytes"].as_u64().unwrap() > 0);
    check("", true);
    assert_eq!(inspect(1), before);
    for value in [12, 123, 1] {
        fs::write(&source, format!("pub fn value() -> u8 {{ {value} }}")).unwrap();
        stamp(&source, changed);
        check("", false);
        stamp(&source, settled);
        let edited = inspect(1);
        check("", true);
        assert_eq!(inspect(1), edited);
    }
    check("alternate", false);
    let variants = inspect(2);
    for feature in ["", "alternate", ""] {
        check(feature, true);
        assert_eq!(inspect(2), variants);
    }
    cargo(&["clean", "--dry-run", "-p", "storage-fixture"]);
    assert_eq!(inspect(2), variants);
}

#[test]
fn artifact_only_profile_cannot_authorize_build_grouping() {
    let root = test_dir("storage-artifacts-only");
    for name in ["examples", "deps", "build", "incremental", ".fingerprint"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join(".cargo-artifact-lock"), []).unwrap();
    // Split artifact roots can also contain Cargo's general lock. A
    // lookalike build tree beside final artifacts has no build lock.
    for general_lock in [false, true] {
        if general_lock {
            fs::write(root.join(".cargo-lock"), []).unwrap();
        }
        let rows = kinds(&root, &[]);
        assert_eq!(rows["examples"], "cargo-examples");
        assert_eq!(rows[".cargo-artifact-lock"], "cargo-coordination");
        assert_eq!(rows[".fingerprint"], "other");
        for entry in ["build", "deps", "incremental"] {
            assert_eq!(rows[entry], "other");
            let result = report(
                &root,
                &[
                    "--entry",
                    entry,
                    "--group-cargo",
                    "--measure-bytes",
                    "--max-depth",
                    "3",
                    "--max-entries",
                    "30",
                    "--json",
                ],
            );
            assert_eq!(result.status.code(), Some(2));
            assert!(result.stdout.is_empty());
        }
    }
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    assert_eq!(
        kinds(&root, &["--entry", "deps"])["deps"],
        "cargo-dependencies"
    );
}

#[test]
fn split_cargo_roots_require_the_matching_lock() {
    let root = test_dir("storage-split");
    fs::create_dir(root.join("examples")).unwrap();
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    assert_eq!(kinds(&root, &[])["examples"], "other");
    fs::create_dir(root.join("build")).unwrap();
    assert_eq!(kinds(&root, &[])["examples"], "other");
    // Older build roots also contained examples and a fingerprint directory.
    fs::create_dir(root.join(".fingerprint")).unwrap();
    assert_eq!(kinds(&root, &[])["examples"], "cargo-examples");
    fs::remove_dir(root.join(".fingerprint")).unwrap();
    fs::write(root.join(".cargo-artifact-lock"), []).unwrap();
    assert_eq!(kinds(&root, &[])["examples"], "cargo-examples");
}

#[test]
fn cargo_lookalikes_and_links_do_not_establish_a_profile() {
    let root = test_dir("storage-lookalikes");
    fs::create_dir(root.join("deps")).unwrap();
    fs::create_dir(root.join(".cargo-lock")).unwrap();
    fs::write(root.join(".fingerprint"), []).unwrap();
    assert_eq!(kinds(&root, &[])["deps"], "other");
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    assert_eq!(kinds(&root, &[])["deps"], "other");
    #[cfg(unix)]
    {
        fs::remove_file(root.join(".fingerprint")).unwrap();
        std::os::unix::fs::symlink(root.join("deps"), root.join(".fingerprint")).unwrap();
        let rows = kinds(&root, &[]);
        assert_eq!(rows[".fingerprint"], "link");
        assert_eq!(rows["deps"], "other");
    }
}

#[test]
fn inventory_recognizes_test_layouts_under_arbitrary_roots() {
    let fixture = test_dir("storage-layout");
    for name in ["test-scratch", "alternate location"] {
        let root = fixture.join(name);
        let cache = root.join("nia_test_artifact_caches/workspace-0123456789abcdef");
        let pool = root.join("nia_test_resource_slots/workspace-0123456789abcdef/compiler");
        let scratch = root.join("nia-0123456789abcdef");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&pool).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir(root.join("nia-0123456789abcdeG")).unwrap();
        let rows = kinds(&root, &[]);
        assert_eq!(rows["nia_test_artifact_caches"], "test-artifact-cache");
        assert_eq!(rows["nia_test_resource_slots"], "test-resource-slots");
        assert_eq!(rows["nia-0123456789abcdef"], "test-process-scratch");
        assert_ne!(rows["nia-0123456789abcdeG"], "test-process-scratch");
        fs::write(pool.join("0.lock"), []).unwrap();
        fs::write(pool.join("00.lock"), []).unwrap();
        let rows = kinds(&pool, &[]);
        assert_eq!(rows["0.lock"], "test-coordination");
        assert_eq!(rows["00.lock"], "other");
        let digest = "a".repeat(64);
        for (dir, stem, kind) in [
            (&cache, digest.as_str(), "test-artifact-cache"),
            (&scratch, "process-42", "test-process-scratch"),
        ] {
            let data = dir.join(stem);
            let lease = data.with_extension("lease");
            fs::create_dir(&data).unwrap();
            fs::create_dir(&lease).unwrap();
            assert_eq!(kinds(dir, &[])[stem], "other");
            fs::remove_dir(&lease).unwrap();
            fs::write(&lease, []).unwrap();
            fs::write(dir.join("registry.lock"), []).unwrap();
            fs::write(dir.join("process-042.lease"), []).unwrap();
            let rows = kinds(
                dir,
                &["--measure-bytes", "--max-entries", "4", "--max-depth", "0"],
            );
            assert_eq!(rows[stem], kind);
            assert_eq!(rows[&format!("{stem}.lease")], "test-coordination");
            assert_eq!(rows["registry.lock"], "test-coordination");
            assert_eq!(rows["process-042.lease"], "other");
        }
    }
}

#[cfg(unix)]
#[test]
fn storage_does_not_pair_a_linked_lease() {
    use std::os::unix::fs::symlink;
    let fixture = test_dir("storage-linked-lease");
    let root = fixture.join("nia-0123456789abcdef");
    fs::create_dir_all(root.join("process-42")).unwrap();
    fs::write(fixture.join("outside"), []).unwrap();
    symlink(fixture.join("outside"), root.join("process-42.lease")).unwrap();
    let rows = kinds(&root, &[]);
    assert_eq!(rows["process-42"], "other");
    assert_eq!(rows["process-42.lease"], "link");
}

fn report(root: &Path, options: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nia-maintain"))
        .args(["report", "storage", "--root"])
        .arg(root)
        .args(options)
        .output_timeout_for_runtime("storage inventory")
}

fn groups(root: &Path, entry: &str, budget: &str) -> Vec<Value> {
    let output = report(
        root,
        &[
            "--group-cargo",
            "--entry",
            entry,
            "--measure-bytes",
            "--max-entries",
            budget,
            "--max-depth",
            "5",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn grouped_storage_matches_exact_stems_and_keeps_unknown_bytes() {
    let root = test_dir("storage-groups");
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    for (name, bytes) in [
        ("build/nia-query/0123456789abcdef/out/value", 8),
        ("build/nia-query-0123456789abcdef/out", 4),
        ("build/nia-query-tools-0123456789abcdef/out", 2),
        ("build/notes/readme", 1),
        ("incremental/nia_query-0ecvt29xcfd5q/data", 7),
        ("incremental/nia_query-0000000000000/data", 5),
        ("incremental/nia_query_extra-0000000000000/data", 2),
        ("incremental/nia_query-short/data", 1),
        ("deps/libnia_query-0123456789abcdef.rlib", 9),
        ("deps/nia_query-0123456789abcdef.d", 3),
        ("deps/nia_query_extra-0123456789abcdef.d", 2),
        ("deps/nia_query-0123456789abcdef.tmp", 1),
    ] {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, vec![1; bytes]).unwrap();
    }
    for entry in ["build", "incremental", "deps"] {
        let rows = groups(&root, entry, "50");
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(
            rows[0]["stem"],
            if entry == "build" {
                "nia-query"
            } else {
                "nia_query"
            }
        );
        assert_eq!(rows[0]["members"], 2);
        assert_eq!(
            rows[0]["distinct_hashes"],
            if entry == "incremental" { 2 } else { 1 }
        );
        assert_eq!(rows[0]["apparent_bytes"], 12);
        assert_eq!(rows[1]["apparent_bytes"], 2);
        assert!(rows[2]["stem"].is_null());
        assert_eq!(rows[2].get("distinct_hashes"), Some(&Value::Null));
        assert_eq!(rows[2]["apparent_bytes"], 1);
        assert!(rows.iter().all(|row| row["measurement_complete"] == true));
    }
}

#[test]
fn cargo_hash_counts_distinguish_units_from_paths_in_mixed_profiles() {
    let root = test_dir("storage-unit-count");
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    for name in [
        "build/pkg/0123456789abcdef/out/libpkg.rlib",
        "build/pkg/fedcba9876543210/fingerprint/dep",
        "build/pkg/notes",
        "build/pkg-0123456789abcdef/out/script",
        "deps/libpkg-0123456789abcdef.rlib",
        "deps/pkg-0123456789abcdef.d",
        "deps/pkg-fedcba9876543210.pkg.b006a4b0a18ec952-cgu.01.rcgu.o",
        "deps/pkg-fedcba9876543210.pkg.b006a4b0a18ec952-cgu.02.rcgu.o",
        "deps/pkg-fedcba9876543210.other.b006a4b0a18ec952-cgu.01.rcgu.o",
        "deps/pkg-fedcba9876543210.pkg.invalid-cgu.01.rcgu.o",
        "deps/pkg-fedcba9876543210.pkg.b006a4b0a18ec952-cgu.xx.rcgu.o",
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, [1]).unwrap();
    }
    let build = groups(&root, "build", "40");
    assert_eq!(build.len(), 1);
    assert_eq!(build[0]["members"], 2);
    assert_eq!(build[0]["distinct_hashes"], 2);
    let deps = groups(&root, "deps", "40");
    assert_eq!(deps[0]["stem"], "pkg");
    assert_eq!(deps[0]["distinct_hashes"], 2);
    assert_eq!(deps[0]["apparent_bytes"], 4);
    assert_eq!(deps[1]["stem"], Value::Null);
    assert_eq!(deps[1]["apparent_bytes"], 3);
    let text = report(
        &root,
        &[
            "--entry",
            "build",
            "--group-cargo",
            "--measure-bytes",
            "--max-depth",
            "5",
            "--max-entries",
            "40",
        ],
    );
    assert!(text.status.success());
    let table = String::from_utf8(text.stdout).unwrap();
    assert!(table.starts_with("stem\tmembers\tdistinct_hashes\t"));
    assert!(table.lines().nth(1).unwrap().starts_with("pkg\t2\t2\t"));
}

#[test]
fn grouped_storage_counts_only_hashes_seen_within_the_walk_budget() {
    let root = test_dir("storage-unit-budget");
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    for hash in ["0123456789abcdef", "fedcba9876543210"] {
        fs::create_dir_all(root.join("build/pkg").join(hash)).unwrap();
    }
    // Two profile entries and one member leave one visit for a nested unit.
    let partial = groups(&root, "build", "4");
    assert_eq!(partial[0]["distinct_hashes"], 1);
    assert_eq!(partial[0]["measured_entries"], 2);
    assert_eq!(partial[0]["incomplete_members"], 1);
    assert_eq!(partial[0]["measurement_complete"], false);
    // With no visits left the walker cannot inspect the last directory.
    let exhausted = groups(&root, "build", "5");
    assert_eq!(exhausted[0]["distinct_hashes"], 2);
    assert_eq!(exhausted[0]["measurement_complete"], false);
    let full = groups(&root, "build", "6");
    assert_eq!(full[0]["distinct_hashes"], 2);
    assert_eq!(full[0]["measurement_complete"], true);
}

#[test]
fn grouped_storage_requires_an_explicit_bounded_profile_walk() {
    let root = test_dir("storage-groups-invalid");
    fs::create_dir(root.join("build")).unwrap();
    let args = [
        "--group-cargo",
        "--entry",
        "build",
        "--measure-bytes",
        "--max-depth",
        "1",
        "--max-entries",
        "10",
    ];
    assert_eq!(report(&root, &args).status.code(), Some(2));
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    assert_eq!(report(&root, &args[..3]).status.code(), Some(2));
    assert_eq!(
        report(&root, &[&args[..], &["--age"]].concat())
            .status
            .code(),
        Some(2)
    );
    let text = report(&root, &args);
    assert!(text.status.success());
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .starts_with("stem\tmembers\t")
    );
}

#[cfg(unix)]
#[test]
fn grouped_storage_rejects_a_linked_root_and_skips_linked_members() {
    let root = test_dir("storage-group-links");
    fs::create_dir(root.join("build")).unwrap();
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    std::os::unix::fs::symlink(root.join("build"), root.join("incremental")).unwrap();
    let output = report(
        &root,
        &[
            "--group-cargo",
            "--entry",
            "incremental",
            "--measure-bytes",
            "--max-depth",
            "4",
            "--max-entries",
            "20",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    std::os::unix::fs::symlink(&root, root.join("build/unit-0123456789abcdef")).unwrap();
    let rows = groups(&root, "build", "20");
    assert!(rows[0]["stem"].is_null());
    assert_eq!(rows[0]["apparent_bytes"], 0);
    assert_eq!(rows[0]["measured_entries"], 1);
}

#[test]
fn grouped_storage_reserves_every_member_and_reports_partial_groups() {
    let root = test_dir("storage-group-budget");
    fs::write(root.join(".cargo-build-lock"), []).unwrap();
    fs::create_dir(root.join("build")).unwrap();
    for name in ["a-0000000000000", "a-1000000000000", "b-0000000000000"] {
        let dir = root.join("incremental").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("value"), b"abc").unwrap();
    }
    let rows = groups(&root, "incremental", "7");
    assert_eq!(rows[0]["members"], 2);
    assert_eq!(rows[0]["apparent_bytes"], 3);
    assert_eq!(rows[0]["incomplete_members"], 1);
    assert_eq!(rows[0]["measurement_complete"], false);
    assert_eq!(rows[1]["stem"], "b");
    assert_eq!(rows[1]["incomplete_members"], 1);
    assert_eq!(rows[1]["apparent_bytes"], 0);
    let options = [
        "--group-cargo",
        "--entry",
        "incremental",
        "--measure-bytes",
        "--max-entries",
        "5",
        "--max-depth",
        "4",
    ];
    let output = report(&root, &options);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn inventory_matches_the_live_test_support_layout() {
    const WORKER: &str = "NIA_STORAGE_LAYOUT_WORKER";
    if std::env::var_os(WORKER).is_none() {
        let root = test_dir("isolated-storage");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "inventory_matches_the_live_test_support_layout"])
            .env(WORKER, "1")
            .env("NIA_TEST_TEMP_ROOT", &root)
            // The child acquires its own runtime permit for each report.
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(root.read_dir().unwrap().next().is_some());
        return;
    }
    let fixture = test_dir("storage-live");
    let process = fixture.parent().unwrap();
    let namespace = process.parent().unwrap();
    let name = process.file_name().unwrap().to_str().unwrap();
    let rows = kinds(namespace, &[]);
    assert_eq!(rows[name], "test-process-scratch");
    assert_eq!(rows[&format!("{name}.lease")], "test-coordination");
    static COMPILER: std::sync::LazyLock<nia_test_support::TestCompiler> =
        std::sync::LazyLock::new(|| {
            nia_test_support::TestCompiler::new(std::env::current_exe().unwrap())
        });
    let command = COMPILER.command();
    let cache = command
        .get_envs()
        .find(|(name, _)| *name == "NIA_TEST_SHARED_ARTIFACT_CACHE")
        .unwrap()
        .1
        .map(Path::new)
        .unwrap();
    assert_eq!(
        kinds(cache.parent().unwrap(), &[])[cache.file_name().unwrap().to_str().unwrap()],
        "test-artifact-cache"
    );
    assert!(fixture.is_dir());
}

#[test]
fn storage_explains_limits_and_focuses_the_walk_on_one_entry() {
    let root = test_dir("storage-focused");
    fs::create_dir(root.join(".fingerprint")).unwrap();
    fs::write(root.join(".cargo-lock"), []).unwrap();
    fs::create_dir_all(root.join("build/first")).unwrap();
    fs::create_dir_all(root.join("build/second")).unwrap();
    fs::create_dir(root.join("incremental")).unwrap();
    fs::write(root.join("incremental/data"), b"abc").unwrap();

    let options = ["--measure-bytes", "--max-depth", "1", "--max-entries", "5"];
    let rows = |extra: &[&str]| {
        let output = report(&root, &[&options[..], &["--json"], extra].concat());
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap()
    };
    let all = rows(&[]);
    assert_eq!(all[1]["measurement_status"], "complete");
    assert_eq!(all[2]["measurement_status"], "depth-and-entry-limit");
    assert_eq!(all[3]["measurement_status"], "skipped-entry-limit");
    let focused = rows(&["--entry", "incremental"]);
    assert_eq!(focused.len(), 1);
    assert_eq!(focused[0]["kind"], "cargo-incremental");
    assert_eq!(focused[0]["measurement_status"], "complete");
    assert_eq!(focused[0]["apparent_bytes"], 3);
    assert_eq!(focused[0]["measured_entries"], 2);
    let text = report(&root, &options);
    let output = String::from_utf8(text.stdout).unwrap();
    assert!(
        output
            .lines()
            .next()
            .unwrap()
            .ends_with("\tmeasurement_status")
    );
    assert!(
        output
            .lines()
            .any(|line| line.ends_with("\tfalse\tskipped-entry-limit"))
    );
}

#[test]
fn storage_selection_is_an_exact_child_name_and_still_charges_the_root() {
    let root = test_dir("storage-selection");
    fs::create_dir(root.join("selected")).unwrap();
    fs::write(root.join("sibling"), []).unwrap();
    for args in [
        &["--entry", "../selected"][..],
        &["--entry", "selected/"],
        &["--entry", "."],
        &["--entry", "missing"],
        &["--entry", "selected", "--entry", "sibling"],
        &[
            "--entry",
            "selected",
            "--measure-bytes",
            "--max-depth",
            "1",
            "--max-entries",
            "1",
        ],
    ] {
        let result = report(&root, args);
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(result.stdout.is_empty());
    }
    assert_eq!(kinds(&root, &["--entry", "selected"]).len(), 1);
}

#[test]
fn per_entry_cap_preserves_later_measurements_and_respects_global_budget() {
    let root = test_dir("storage-per-entry");
    for (directory, count) in [("a", 6), ("b", 2), ("c", 1)] {
        let dir = root.join(directory);
        fs::create_dir(&dir).unwrap();
        for index in 0..count {
            fs::write(dir.join(index.to_string()), b"one").unwrap();
        }
    }
    let scan = |budget: &str, cap: &str| {
        report(
            &root,
            &[
                "--json",
                "--measure-bytes",
                "--max-entries",
                budget,
                "--max-descendants",
                cap,
                "--max-depth",
                "1",
            ],
        )
    };
    let result = scan("7", "2");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(rows[0]["measurement_status"], "descendant-limit");
    assert_eq!(rows[0]["apparent_bytes"], 6);
    assert_eq!(rows[1]["measurement_status"], "complete");
    assert_eq!(rows[1]["apparent_bytes"], 6);
    assert_eq!(rows[2]["measurement_status"], "skipped-entry-limit");
    let rows: Vec<Value> = serde_json::from_slice(&scan("8", "2").stdout).unwrap();
    assert_eq!(rows[2]["apparent_bytes"], 3);
    assert_eq!(rows[2]["measurement_status"], "complete");
    assert_eq!(scan("8", "0").status.code(), Some(2));
}

#[test]
fn measurement_reserves_the_top_level_before_walking_descendants() {
    let root = test_dir("storage-budget");
    fs::create_dir(root.join("a")).unwrap();
    for i in 0..8 {
        fs::write(root.join(format!("a/{i}")), b"data").unwrap();
    }
    fs::write(root.join("z"), b"last").unwrap();
    let measure = |limit| {
        report(
            &root,
            &[
                "--json",
                "--measure-bytes",
                "--max-depth",
                "1",
                "--max-entries",
                limit,
            ],
        )
    };
    let output = measure("3");
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["measured_entries"], 2);
    assert_eq!(rows[0]["apparent_bytes"], 4);
    assert_eq!(rows[0]["measurement_complete"], false);
    assert_eq!(rows[0]["measurement_status"], "entry-limit");
    assert!(rows[0]["direct_children"].is_null());
    assert_eq!(rows[1]["measured_entries"], 1);
    assert_eq!(rows[1]["apparent_bytes"], 4);
    assert_eq!(rows[1]["measurement_complete"], true);
    let too_small = measure("1");
    assert_eq!(too_small.status.code(), Some(2));
    assert!(too_small.stdout.is_empty());
    assert!(String::from_utf8_lossy(&too_small.stderr).contains("--max-entries"));

    fs::create_dir(root.join("empty")).unwrap();
    let exhausted: Vec<Value> = serde_json::from_slice(&measure("3").stdout).unwrap();
    assert_eq!(exhausted[1]["name"], "empty");
    assert!(exhausted[1]["direct_children"].is_null());
    assert_eq!(exhausted[1]["measurement_complete"], false);
    let complete: Vec<Value> = serde_json::from_slice(&measure("12").stdout).unwrap();
    assert_eq!(complete[1]["direct_children"], 0);
    assert_eq!(complete[1]["measurement_complete"], true);

    let shallow = report(&root, &["--json"]);
    let rows: Vec<Value> = serde_json::from_slice(&shallow.stdout).unwrap();
    assert_eq!(rows[0]["direct_children"], 8);
    assert!(rows[0].get("apparent_bytes").is_none());
}

#[cfg(unix)]
#[test]
fn storage_skips_external_and_cyclic_links() {
    use std::os::unix::fs::symlink;
    let fixture = test_dir("storage-links");
    let root = fixture.join("inventory");
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(fixture.join("outside"), b"unrelated").unwrap();
    symlink(&root, root.join("nested/cycle")).unwrap();
    symlink(fixture.join("outside"), root.join("external")).unwrap();
    let output = report(
        &root,
        &[
            "--measure-bytes",
            "--max-depth",
            "4",
            "--max-entries",
            "10",
            "--json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["apparent_bytes"], 0);
        assert_eq!(row["measurement_complete"], true);
    }
}
