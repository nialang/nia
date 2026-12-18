use std::{fs, path::Path, process::Command};

use nia_test_support::{CommandExt, test_dir};
use serde_json::Value;

fn report(root: &Path, options: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nia-maintain"))
        .args(["report", "storage", "--root"])
        .arg(root)
        .args(options)
        .output_timeout_for_runtime("storage inventory")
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
    assert!(rows[0]["direct_children"].is_null());
    assert_eq!(rows[1]["measured_entries"], 1);
    assert_eq!(rows[1]["apparent_bytes"], 4);
    assert_eq!(rows[1]["measurement_complete"], true);
    let too_small = measure("1");
    assert_eq!(too_small.status.code(), Some(2));
    assert!(too_small.stdout.is_empty());
    assert!(String::from_utf8_lossy(&too_small.stderr).contains("--max-entries"));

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
