// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, TestWorkload, fs, support};

#[test]
fn publication_rejects_c_callbacks_with_unsupported_types() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-invalid-callback");
    fs::create_dir_all(&root).unwrap();
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let output = root.join("dist");
    fs::write(
        &selection,
        r#"publisher = "example"
name = "callbacks"
series = "stable"
linkage = "shared"
exports = ["invoke"]
"#,
    )
    .unwrap();

    for source in [
        "pub fun invoke(callback: &extern fun() bool) bool { callback() }",
        "pub fun invoke(callback: &extern fun(bool) i32) i32 { callback(true) }",
        "pub fun invoke(callback: &extern fun() u8!i32) u8!i32 { callback() }",
    ] {
        fs::write(&provider, source).unwrap();
        let rejected = support::nia_command()
            .args(["emit", "--obj"])
            .arg(&provider)
            .arg("--publish-library")
            .arg(&selection)
            .arg("--out-dir")
            .arg(&output)
            .output_timeout_in_session("reject unsupported C callback contract");
        let diagnostics = String::from_utf8_lossy(&rejected.stderr);
        assert!(
            !rejected.status.success() && diagnostics.contains("unsupported C callback"),
            "{source}: {diagnostics}"
        );
        assert!(!output.exists());
    }
}

#[test]
fn source_free_exports_preserve_callback_conventions_and_error_channels() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-callback-contract");
    fs::create_dir_all(&root).unwrap();
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let distribution = root.join("dist");
    fs::write(
        &provider,
        r#"
pub fun invoke_nia(callback: &fun(i32) i32) i32 {
    callback(21i32)
}

pub fun invoke_c(
    callback: &extern fun(i32, &mut opaque) i32,
    context: &mut opaque,
) i32 {
    callback(2i32, context)
}

pub fun invoke_fallible(callback: &fun(i32) u8!i32, value: i32) u8!i32 {
    callback(value)
}
"#,
    )
    .unwrap();
    fs::write(
        &selection,
        r#"publisher = "example"
name = "callbacks"
series = "stable"
linkage = "static"
exports = ["invoke_c", "invoke_fallible", "invoke_nia"]
"#,
    )
    .unwrap();
    let published = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&distribution)
        .output_timeout_in_session("publish callback library");
    assert!(
        published.status.success(),
        "{}",
        String::from_utf8_lossy(&published.stderr)
    );
    fs::remove_file(&provider).unwrap();
    fs::remove_file(&selection).unwrap();

    let client = root.join("client.nia");
    fs::write(
        &client,
        r#"
using callbacks;
using std::process;

fun double(value: i32) i32 { value * 2 }

extern fun add_to_total(value: i32, context: &mut opaque) i32 {
    let total = context as &mut i32;
    total.* += value;
    total.*
}

fun succeed(value: i32) u8!i32 { !value }
fun fail(_: i32) u8!i32 { 7u8! }

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if callbacks::invoke_nia(double) != 42 { return process::ExitCode(90)!; }

    let mut total: i32 = 40;
    if callbacks::invoke_c(add_to_total, &mut total as &mut opaque) != 42 {
        return process::ExitCode(91)!;
    }
    if total != 42 { return process::ExitCode(92)!; }

    let success = callbacks::invoke_fallible(succeed, 5);
    if success is !value {
        if value != 5 { return process::ExitCode(93)!; }
    } else {
        return process::ExitCode(94)!;
    }
    let failure = callbacks::invoke_fallible(fail, 5);
    if failure is !value { return process::ExitCode(95)!; }
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let imported = format!(
        "callbacks={}",
        distribution.join("interface.nialib").display()
    );
    let emitted = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&client)
        .args(["-M", &imported, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build source-free callback client");
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(!provider.exists(), "the provider source must remain absent");

    let output =
        Command::new(executable).output_timeout_for_runtime("run source-free callback client");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}
