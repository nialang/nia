// SPDX-License-Identifier: GPL-3.0-or-later
use std::{fs, path::Path, process::Command};

use nia_test_support::{CommandExt, TestWorkload};

fn install(destination: &Path) {
    fs::create_dir_all(destination.join("bin")).expect("create installed bin directory");
    fs::copy(env!("CARGO_BIN_EXE_nia"), destination.join("bin/nia"))
        .expect("copy installed compiler");
    copy_tree(
        &nia_test_support::workspace_root().join("lib"),
        &destination.join("lib"),
    );
}

#[test]
fn copied_installed_toolchain_reuses_caches() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("copied_installed_toolchain");
    let first = root.join("first");
    let second = root.join("second");
    let cache = root.join("cache");
    let output = root.join("output");
    install(&first);
    fs::create_dir_all(&output).expect("create output directory");
    let source = nia_test_support::workspace_root().join("examples/hello.nia");

    assert_success(
        Command::new(first.join("bin/nia"))
            .arg("check")
            .arg(&source)
            .arg("--cache-dir")
            .arg(&cache)
            .output_timeout_in_session("check from first installed toolchain"),
    );
    assert_success(
        Command::new(first.join("bin/nia"))
            .arg("emit")
            .arg("--obj")
            .arg(&source)
            .arg("--runtime")
            .arg("freestanding")
            .arg("--cache-dir")
            .arg(&cache)
            .arg("--out-dir")
            .arg(output.join("objects"))
            .output_timeout_in_session("emit objects from first installed toolchain"),
    );
    let first_link = Command::new(first.join("bin/nia"))
        .arg("--timings")
        .arg("emit")
        .arg("--exe")
        .arg(&source)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("-o")
        .arg(output.join("first-exe"))
        .output_timeout_in_session("link from first installed toolchain");
    assert_success(first_link);

    copy_tree(&first, &second);
    assert_success(
        Command::new(second.join("bin/nia"))
            .arg("check")
            .arg(&source)
            .arg("--cache-dir")
            .arg(&cache)
            .output_timeout_in_session("check from relocated installed toolchain"),
    );
    assert_success(
        Command::new(second.join("bin/nia"))
            .arg("emit")
            .arg("--obj")
            .arg(&source)
            .arg("--runtime")
            .arg("freestanding")
            .arg("--cache-dir")
            .arg(&cache)
            .arg("--out-dir")
            .arg(output.join("relocated-objects"))
            .output_timeout_in_session("emit objects from relocated installed toolchain"),
    );
    let second_exe = output.join("second-exe");
    let relocated = Command::new(second.join("bin/nia"))
        .arg("--timings")
        .arg("emit")
        .arg("--exe")
        .arg(&source)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("-o")
        .arg(&second_exe)
        .output_timeout_in_session("link from relocated installed toolchain");
    assert_success_ref(&relocated);
    let timings = String::from_utf8_lossy(&relocated.stderr);
    assert!(
        timing_counter(&timings, "llvm.object_reuse_hits") > 0,
        "relocated compilation should reuse at least one object in {timings}"
    );
    for counter in [
        "llvm.object_reuse_misses: 0",
        "link.result_reuse_hits: 1",
        "link.result_reuse_misses: 0",
        "link.result_invalidation_toolchain: 0",
    ] {
        assert!(
            timings.contains(&format!("timing summary counter {counter}")),
            "missing {counter:?} in {timings}"
        );
    }
    assert_success(
        Command::new(&second_exe).output_timeout_for_runtime("run relocated executable"),
    );
}

#[test]
fn relocated_toolchain_builds_and_runs_a_configured_executable() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("relocated_build");
    let first = root.join("installed");
    let second = root.join("relocated");
    install(&first);
    fs::rename(&first, &second).expect("relocate installed toolchain");
    let build_workspace = root.join("build-workspace");
    fs::create_dir(&build_workspace).unwrap();
    fs::write(build_workspace.join("build.nia"), r#"using std::build;
using std::fs;
pub fun build(b: &mut build::Build) build::Error!() {
    let app = b.addModule(build::ModuleOptions::init("app", fs::PathView::init("main.nia"))).?;
    let exe = b.addExecutable(build::ExecutableOptions::init("app", app).withOutputName("custom-app")).?;
    let emit = b.addEmitExecutableStep("build", exe).?;
    b.setDefaultStep(emit).?;
    !()
}
"#).unwrap();
    fs::write(
        build_workspace.join("main.nia"),
        r#"using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(37)!
}
"#,
    )
    .unwrap();
    assert_success(
        Command::new(second.join("bin/nia"))
            .arg("build")
            .arg("--root")
            .arg(&build_workspace)
            .output_timeout_in_session("build from relocated installed toolchain"),
    );
    let app = build_workspace
        .join("build/out")
        .join(format!("custom-app{}", std::env::consts::EXE_SUFFIX));
    let result =
        Command::new(app).output_timeout_for_runtime("run relocated toolchain build output");
    assert_eq!(result.status.code(), Some(37), "{result:?}");
}

fn timing_counter(timings: &str, name: &str) -> u64 {
    let prefix = format!("timing summary counter {name}: ");
    timings
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("missing integer counter {name:?} in {timings}"))
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create copied directory");
    for entry in fs::read_dir(source).expect("read copied directory") {
        let entry = entry.expect("read copied entry");
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

fn assert_success(output: std::process::Output) {
    assert_success_ref(&output);
}

fn assert_success_ref(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn toolchain_module_diagnostics_render_their_retained_source_lines() {
    let root = nia_test_support::test_dir("toolchain_module_diagnostic_source");
    let resources = root.join("lib");
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("nia-cli lives under crates/");
    copy_tree(&workspace_root.join("lib"), &resources);
    // Toolchain modules use logical identities that differ from their display
    // paths; the report must still render the retained source line. Only
    // reachable runtime bodies are checked, so break the entry contract.
    let runtime_main = resources.join("runtime/main.nia");
    let text = fs::read_to_string(&runtime_main).expect("read runtime entry contract");
    let marker = "    if program::main(init) is error! {";
    assert!(text.contains(marker), "{text}");
    let text = text.replacen(marker, &format!("    let flag: i32 = true;\n{marker}"), 1);
    fs::write(&runtime_main, text).expect("write broken runtime entry contract");
    let main = root.join("main.nia");
    fs::write(
        &main,
        "using std::process;\npub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }\n",
    )
    .expect("write entry");

    let output =
        nia_test_support::nia_command_with_resource_root(env!("CARGO_BIN_EXE_nia"), &resources)
            .args(["check", "--runtime", "freestanding"])
            .arg(&main)
            .output_timeout_for_compiler("check broken toolchain runtime module");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("runtime/main.nia:8:21"), "{stderr}");
    assert!(stderr.contains("let flag: i32 = true;"), "{stderr}");
    assert!(!stderr.contains(":1:1"), "{stderr}");
}
