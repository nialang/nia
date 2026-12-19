// SPDX-License-Identifier: GPL-3.0-or-later
use super::{PublishedIndex, shared::publish_for, support};
use nia_test_support::{CommandExt, TestWorkload, acquire_test_resources, test_dir};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn child(parent: &Path, original: &Path) -> PathBuf {
    let id = PublishedIndex::read(&original.join("interface.nialib")).identity();
    parent
        .join("dependencies")
        .join(blake3::hash(id.as_bytes()).to_hex().as_str())
}

#[test]
fn repeated_parent_checks_every_nested_index_and_required_archive() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("dependency-routes");
    let archive = |name, code, dep| publish_for(&root, name, code, dep, "static", None);
    let leaf = archive("leaf", "pub fun answer() i32 { 40 }", None);
    let middle = archive(
        "middle",
        "using leaf; pub fun answer() i32 { leaf::answer() + 1 }",
        Some(&leaf),
    );
    let outer = archive(
        "outer",
        "using middle; pub fun answer() i32 { middle::answer() + 1 }",
        Some(&middle),
    );
    let moved = root.join("relocated");
    fs::rename(outer, &moved).unwrap();
    let nested = child(&child(&moved, &middle), &leaf);
    let index = nested.join("interface.nialib");
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using outer;
using middle;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(outer::answer() + middle::answer())!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let client = |link| {
        let mut command = support::nia_command();
        if link {
            command
                .args(["emit", "--exe"])
                .arg(&source)
                .arg("-o")
                .arg(&exe);
        } else {
            command.arg("check").arg(&source);
        }
        command
            .arg("-M")
            .arg(format!(
                "outer={}",
                moved.join("interface.nialib").display()
            ))
            .arg("-M")
            .arg(format!(
                "middle={}",
                middle.join("interface.nialib").display()
            ))
            .output_timeout_in_session("verify direct and bundled routes to the same archive")
    };
    let original = fs::read(&index).unwrap();
    fs::remove_file(&index).unwrap();
    let missing = client(false);
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing.status.success()
            && error.contains("outer -> middle -> leaf")
            && error.contains("cannot read bundled library dependency"),
        "{missing:?}"
    );

    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    let replacement = publish_for(
        &other,
        "leaf",
        "pub fun answer() i32 { 50 }",
        None,
        "static",
        None,
    );
    fs::copy(replacement.join("interface.nialib"), &index).unwrap();
    let conflict = client(false);
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        !conflict.status.success()
            && error.contains("conflicting native library")
            && error.contains("outer -> middle -> leaf")
            && error.contains("`middle -> leaf`"),
        "{conflict:?}"
    );
    // A valid shared index for the same leaf has the wrong service owner
    // on Windows. Resolve just the outer route so duplicate-copy checks
    // cannot mask the recorded requirement on the nested edge.
    #[cfg(windows)]
    {
        let alt = root.join("shared");
        fs::create_dir(&alt).unwrap();
        let shared = publish_for(
            &alt,
            "leaf",
            "pub fun answer() i32 { 40 }",
            None,
            "shared",
            None,
        );
        fs::copy(shared.join("interface.nialib"), &index).unwrap();
        let changed = support::nia_command()
            .args(["--diagnostics-format=json", "check"])
            .arg(&source)
            .arg("-M")
            .arg(format!(
                "outer={}",
                moved.join("interface.nialib").display()
            ))
            .output_timeout_in_session("check nested archive stack service before link");
        assert!(!changed.status.success(), "{changed:?}");
        let report: serde_json::Value = serde_json::from_slice(&changed.stderr).unwrap();
        let failure = report["diagnostics"][0].to_string();
        for expected in [
            "outer -> middle -> leaf",
            "stack probe",
            "final_link_chkstk",
            "image_chkstk",
        ] {
            assert!(failure.contains(expected), "{report}");
        }
    }
    fs::write(&index, original).unwrap();

    let artifact = fs::read_dir(&nested)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|path| matches!(path.extension().and_then(|e| e.to_str()), Some("a" | "lib")))
        .unwrap();
    let bytes = fs::read(&artifact).unwrap();
    fs::write(&artifact, b"damaged second copy").unwrap();
    let checked = client(false);
    assert!(checked.status.success(), "{checked:?}");
    let corrupt = client(true);
    let error = String::from_utf8_lossy(&corrupt.stderr);
    assert!(
        !corrupt.status.success()
            && error.contains("outer -> middle -> leaf")
            && error.contains("library content mismatch"),
        "{corrupt:?}"
    );
    assert!(!exe.exists());
    fs::write(artifact, bytes).unwrap();
    let built = client(true);
    assert!(built.status.success(), "{built:?}");
    let run = Command::new(exe)
        .output_timeout_for_runtime("run a source-free client with a repeated parent");
    assert_eq!(run.status.code(), Some(83), "{run:?}");
}
