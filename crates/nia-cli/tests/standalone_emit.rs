// SPDX-License-Identifier: GPL-3.0-or-later
use nia_test_support::{CommandExt, TestWorkload};
use std::{fs, path::Path, process::Command};

use crate::support;

fn emit(root: &Path, extra: &[&str]) -> serde_json::Value {
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(root.join("main.nia"))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .arg("-o")
        .arg(root.join("app.exe"))
        .args(["--timings=detail", "--timings-format=json"])
        .args(extra)
        .output_timeout_in_session("standalone executable");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{log}");
    log.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["counters"].is_object())
        .expect("structured timing record")
}

fn hit(record: &serde_json::Value) -> bool {
    record["counters"]["build.standalone_emit_hits"] == 1
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Footprint {
    files: usize,
    bytes: u64,
    rounded_4k: u64,
}

fn signatures(root: &Path, phase: &str, report: &serde_json::Value) -> [Footprint; 3] {
    let base = root.join("cache/artifacts/frontend/protocol");
    let traffic = |name: &str| {
        report["counters"][format!("frontend.signature_history_{name}_bytes")]
            .as_u64()
            .unwrap_or_default()
    };
    let lookup = traffic("lookup");
    let merge = traffic("merge");
    let written = traffic("written");
    eprintln!("signature_io phase={phase} lookup={lookup} merge={merge} written={written}");
    match phase {
        "cold" => assert!(written > 0),
        "repeat" | "restore" => {
            assert!(lookup > 0);
            assert_eq!((merge, written), (0, 0));
        }
        _ => {}
    }
    [
        ("signature-item-signatures", "sis", "item_signatures"),
        ("signature-type-lowerings", "stl", "type_lowering"),
        ("signature-type-resolutions", "str", "type_resolution"),
    ]
    .map(|(name, extension, counter)| {
        let mut usage = Footprint::default();
        for (index, entry) in fs::read_dir(base.join(name)).unwrap().enumerate() {
            assert!(index < 16_384, "unexpected growth in {name}");
            let entry = entry.unwrap();
            if entry.path().extension().is_none_or(|ext| ext != extension) {
                continue;
            }
            let metadata = entry.metadata().unwrap();
            assert!(metadata.is_file());
            usage.files += 1;
            usage.bytes += metadata.len();
            usage.rounded_4k += metadata.len().div_ceil(4096) * 4096;
        }
        let count = |suffix: &str| report["counters"][format!("frontend.signature_{counter}_reuse_{suffix}")]
            .as_u64().unwrap_or_default();
        assert!(usage.files > 0);
        assert_eq!(count("publish_errors"), 0);
        eprintln!("signature phase={phase} kind={extension} files={} bytes={} rounded_4k={} hits={} publish_attempts={}",
            usage.files, usage.bytes, usage.rounded_4k, count("hits"), count("publish_attempts"));
        usage
    })
}

fn provider_plans(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fs::read_dir(root.join("cache/artifacts/frontend/protocol/provider-demand-plans"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .flat_map(|entry| fs::read_dir(entry.path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "fpd"))
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

fn run(root: &Path) -> Option<i32> {
    Command::new(root.join("app.exe"))
        .output_timeout_for_runtime("run executable")
        .status
        .code()
}

#[test]
fn standalone_restores_only_complete_matching_actions() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("standalone-emit");
    fs::write(
        root.join("main.nia"),
        r#"
module value;
using root::value;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(value::get() as i32)!
}
"#,
    )
    .unwrap();
    let dep = root.join("value.nia");
    let original = "pub fun get() u8 { 7 }";
    fs::write(&dep, original).unwrap();
    let cold = emit(&root, &[]);
    assert!(!hit(&cold));
    assert_eq!(cold["counters"]["driver.compiler_session.created"], 1);
    let initial = signatures(&root, "cold", &cold);
    let path = root.join("app.exe");
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    // Exercise restoration both without an output and with it in place.
    // Eager library root discovery used to mutate the provider plan before
    // lookup and make the second identical request miss.
    for _ in 0..2 {
        let warm = emit(&root, &[]);
        assert!(hit(&warm));
        assert!(warm["counters"]["driver.compiler_session.created"].is_null());
        assert!(
            !warm["timings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|stage| stage["name"] == "native_codegen_preparation")
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    assert_eq!(run(&root), Some(7));
    let plans = provider_plans(&root);
    assert!(!plans.is_empty());
    let replay = emit(&root, &["--opt-report"]);
    assert!(!hit(&replay));
    assert_eq!(provider_plans(&root), plans);
    let settled = signatures(&root, "replay", &replay);
    for (before, after) in initial.iter().zip(&settled) {
        assert_eq!(
            after.files, before.files,
            "replay grew the signature file set"
        );
    }
    let repeated = emit(&root, &["--opt-report"]);
    assert!(!hit(&repeated));
    assert_eq!(signatures(&root, "repeat", &repeated), settled);
    assert_eq!(run(&root), Some(7));
    assert!(!hit(&emit(&root, &["--release"])));
    fs::write(&dep, "pub fun get() u8 { 9 }").unwrap();
    assert!(!hit(&emit(&root, &[])));
    assert_eq!(run(&root), Some(9));
    fs::write(
        &dep,
        r#"
const payload = std::builtin::embed("payload.bin");
pub fun get() u8 { payload[0] }
"#,
    )
    .unwrap();
    let mut settled_counts = None;
    let mut embedded_files = None;
    let mut embedded_plans = None;
    for byte in [11u8, 12, 13, 14, 15, 16] {
        fs::write(root.join("payload.bin"), [byte]).unwrap();
        let edited = emit(&root, &[]);
        assert!(!hit(&edited));
        let plans = provider_plans(&root);
        assert_eq!(&plans, embedded_plans.get_or_insert_with(|| plans.clone()));
        let current_counts = signatures(&root, &byte.to_string(), &edited);
        let files = current_counts.each_ref().map(|usage| usage.files);
        assert_eq!(files, *embedded_files.get_or_insert(files));
        if byte >= 12 {
            if let Some(settled) = settled_counts {
                assert_eq!(
                    current_counts, settled,
                    "repeated embedded-byte edits should reuse the settled signature set"
                );
            }
            settled_counts = Some(current_counts);
        }
        assert_eq!(run(&root), Some(i32::from(byte)));
    }
    fs::write(&dep, original).unwrap();
    let restored = emit(&root, &["--opt-report"]);
    assert!(!hit(&restored));
    assert_eq!(
        signatures(&root, "restore", &restored),
        settled_counts.unwrap()
    );
    for kind in ["item_signatures", "type_lowering", "type_resolution"] {
        let prefix = format!("frontend.signature_{kind}_reuse");
        assert!(
            restored["counters"][format!("{prefix}_hits")]
                .as_u64()
                .unwrap_or_default()
                > 0
        );
        assert_eq!(
            restored["counters"][format!("{prefix}_publish_attempts")]
                .as_u64()
                .unwrap_or_default(),
            0
        );
    }
    assert_eq!(run(&root), Some(7));
}
