// SPDX-License-Identifier: GPL-3.0-or-later
use super::{publish, publish_series, publish_with_linkage, support};
use nia_test_support::{CommandExt, TestWorkload};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn image(dir: &Path) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .map(|item| item.unwrap().path())
        .find(|file| {
            file.extension()
                .is_some_and(|ext| ext == std::env::consts::DLL_EXTENSION)
        })
        .expect("shared library")
}

#[test]
fn plugin_binds_only_a_complete_compatible_image_at_runtime() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-runtime");
    publish(&root, "original", "i32", 2);
    let index = root.join("client.nialib");
    fs::rename(root.join("original/interface.nialib"), &index).unwrap();
    let app = root.join("app.nia");
    fs::write(
        &app,
        r#"
using frames;
using std::plugin::LoadError;
using std::process;
@[if os == "windows"]
const invalid = b"C:/\x00x";
@[if os != "windows"]
const invalid = b"/ab\x00x";
pub fun main(init: process::Init) process::ExitCode!() {
    if frames::isCompatible() { return process::ExitCode(1)!; }
    match frames::load(b"relative") {
        LoadError::InvalidPath! => {},
        _ => return process::ExitCode(2)!,
    }
    match frames::load(invalid) {
        LoadError::InvalidPath! => {},
        _ => return process::ExitCode(11)!,
    }
    let missing = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(missing.bytes()) {
        LoadError::OpenFailed! => {},
        _ => return process::ExitCode(3)!,
    }
    let other = match init.args().get(2) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(other.bytes()) {
        LoadError::MissingQuery! => {},
        _ => return process::ExitCode(4)!,
    }
    let broken = match init.args().get(3) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(broken.bytes()) {
        LoadError::Incompatible! => {},
        _ => return process::ExitCode(5)!,
    }
    if frames::isCompatible() { return process::ExitCode(6)!; }
    let valid = match init.args().get(4) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(valid.bytes()) {
        ! _ => {},
        _ => return process::ExitCode(7)!,
    }
    if not frames::isCompatible() { return process::ExitCode(8)!; }
    match frames::load(broken.bytes()) {
        LoadError::AlreadyLoaded! => {},
        _ => return process::ExitCode(9)!,
    }
    process::ExitCode(frames::swap((1, frames::answer())).0)!
}
"#,
    )
    .unwrap();
    let map = format!("frames={}", index.display());
    let alias = format!("alias={}", index.display());
    let duplicate = support::nia_command()
        .arg("check")
        .arg(&app)
        .args(["--plugin", &map, "-M", &alias])
        .output_timeout_in_session("reject two bindings to the same library");
    let log = String::from_utf8_lossy(&duplicate.stderr);
    assert!(
        !duplicate.status.success() && log.contains("duplicate native library"),
        "{log}"
    );
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&app)
        .args(["--plugin", &map, "-o"])
        .arg(&exe)
        .output_timeout_in_session("build plugin client with only a relocated index");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    publish_series(&root, "other", "i32", 2, "shared", "other");
    publish(&root, "broken", "u32", 2);
    publish(&root, "fixed", "i32", 4);
    for (dir, expected) in [("original", 41), ("fixed", 43)] {
        let out = Command::new(&exe)
            .arg(root.join("absent"))
            .arg(image(&root.join("other")))
            .arg(image(&root.join("broken")))
            .arg(image(&root.join(dir)))
            .output_timeout_in_session("load selected plugin");
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
    }
}

#[test]
fn plugin_requires_a_unique_shared_library() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-invalid");
    publish_with_linkage(&root, "static", "i32", 1, "static");
    let app = root.join("app.nia");
    fs::write(&app, "fun main() i32 { 0 }").unwrap();
    let index = root.join("static/interface.nialib");
    let map = format!("frames={}", index.display());
    for (args, reason) in [
        (vec!["--plugin", &map], "requires a shared library"),
        (
            vec!["-M", &map, "--plugin", &map],
            "duplicate plugin module",
        ),
        (
            vec!["--plugin", "frames=app.nia"],
            "requires a .nialib index",
        ),
    ] {
        let out = support::nia_command()
            .arg("check")
            .arg(&app)
            .args(args)
            .output_timeout_in_session("reject invalid plugin mapping");
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && log.contains(reason), "{log}");
    }
}

#[test]
fn load_is_reserved_only_for_runtime_bindings() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-reserved");
    let provider = root.join("provider.nia");
    let spec = root.join("exports.toml");
    fs::write(&provider, "pub fun load() i32 { 7 }").unwrap();
    fs::write(
        &spec,
        "publisher='example'\nname='frames'\nseries='stable'\nlinkage='shared'\nexports=['load']\n",
    )
    .unwrap();
    let dist = root.join("dist");
    let out = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .arg("--publish-library")
        .arg(&spec)
        .arg("--out-dir")
        .arg(&dist)
        .output_timeout_in_session("publish a function named load");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let app = root.join("app.nia");
    fs::write(&app, "using frames; pub fun read() i32 { frames::load() }").unwrap();
    let map = format!("frames={}", dist.join("interface.nialib").display());
    for option in ["-M", "--plugin"] {
        let result = support::nia_command()
            .arg("check")
            .arg(&app)
            .args([option, &map])
            .output_timeout_in_session("check binding-specific name reservation");
        let log = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.success(), option == "-M", "{log}");
        if option == "--plugin" {
            assert!(log.contains("reserves the name `load`"), "{log}");
        }
    }
}
