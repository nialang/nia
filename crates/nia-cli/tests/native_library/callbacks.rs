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

#[test]
fn plugin_round_trips_padded_tuples_and_evaluates_omitted_arguments() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-padded-tuple");
    let package = super::shared::publish_for(
        &root,
        "frames",
        r#"pub fun answer(
    first: (),
    value: (u8, u128, (), (u8, u32)),
    last: (),
    visit: &fun((u8, u128, (), (u8, u32))) (u8, u128, (), (u8, u32)),
) (u8, u128, (), (u8, u32)) {
    _ = first;
    _ = last;
    if (&value as usize) % 16 != 0 { return (0, 0, (), (0, 0)); }
    let result = visit(value);
    (result.0, result.1 + 1, (), result.3)
}"#,
        None,
        "shared",
        None,
    );
    let index = package.join("interface.nialib");
    let published = super::PublishedIndex::read(&index);
    let export = &published.interface.exports[0];
    let layout = export.parameters[1].layout();
    assert_eq!(export.result.layout(), layout);
    assert_eq!((layout.size, layout.align), (48, 16));
    let offsets = |node: &nia_package_metadata::library::LayoutNode| {
        node.fields
            .iter()
            .map(|field| field.offset)
            .collect::<Vec<_>>()
    };
    assert_eq!(offsets(layout), [0, 16, 32, 32]);
    assert_eq!(offsets(&layout.fields[3].layout), [0, 4]);

    let client = root.join("client.nia");
    fs::write(
        &client,
        r#"using frames;
using std::process;

static mut order: i32 = 0;
fun mark(n: i32) () { order = order * 10 + n; }
fun make() (u8, u128, (), (u8, u32)) {
    mark(2);
    (7, (1u128 << 99) + 40, (), (9, 13))
}
fun visit(value: (u8, u128, (), (u8, u32))) (u8, u128, (), (u8, u32)) {
    mark(4);
    if (&value as usize) % 16 != 0 { return (0, 0, (), (0, 0)); }
    (value.0 + 1, value.1 + 1, (), (value.3.0, value.3.1 + 2))
}

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) { ?v => v, null => return process::ExitCode(1)!, };
    match frames::load(path.bytes()) {
        !_ => {},
        _ => return process::ExitCode(2)!,
    }
    let result = frames::answer(mark(1), make(), mark(3), visit);
    if order != 1234 { return process::ExitCode(3)!; }
    if result.0 != 8 or result.1 != (1u128 << 99) + 42 { return process::ExitCode(4)!; }
    if result.3.0 != 9 or result.3.1 != 15 { return process::ExitCode(5)!; }
    process::ExitCode(42)!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    super::plugin::build_plugin_client(&client, &index, &exe);
    let run = Command::new(exe)
        .arg(super::shared_image(&package))
        .output_timeout_for_runtime("round trip aligned tuple through a client callback");
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}

#[test]
fn plugin_preserves_optional_error_and_success_tags_through_a_callback() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-tagged-callback");
    let package = super::shared::publish_for(
        &root,
        "frames",
        r#"pub fun answer(value: ?(u16!(u8, u128)), visit: &fun(?(u16!(u8, u128))) ?(u16!(u8, u128))) ?(u16!(u8, u128)) {
    match visit(value) {
        ?!pair => {
            let ok: u16!(u8, u128) = !(pair.0 + 1, pair.1 + 1);
            ?ok
        },
        ?code! => {
            let err: u16!(u8, u128) = (code + 1)!;
            ?err
        },
        null => null,
    }
}"#,
        None,
        "shared",
        None,
    );
    let index = package.join("interface.nialib");
    let published = super::PublishedIndex::read(&index);
    let export = &published.interface.exports[0];
    let layout = export.result.layout();
    // The tuple occupies 32 bytes and each tag adds a 16-byte prefix.
    assert_eq!((layout.size, layout.align), (64, 16));
    assert_eq!(export.parameters[0].layout(), layout);
    let client = root.join("client.nia");
    fs::write(&client, r#"using frames;
using std::process;

static mut calls: i32 = 0;
fun visit(value: ?(u16!(u8, u128))) ?(u16!(u8, u128)) {
    calls += 1;
    value
}

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) { ?v => v, null => return process::ExitCode(1)!, };
    match frames::load(path.bytes()) {
        !_ => {},
        _ => return process::ExitCode(2)!,
    }
    let ok: u16!(u8, u128) = !(6, (1u128 << 99) + 40);
    let err: u16!(u8, u128) = 513u16!;
    match frames::answer(?ok, visit) {
        ?!pair => { if pair.0 != 7 or pair.1 != (1u128 << 99) + 41 { return process::ExitCode(3)!; } },
        _ => return process::ExitCode(4)!,
    }
    match frames::answer(?err, visit) {
        ?code! => { if code != 514 { return process::ExitCode(5)!; } },
        _ => return process::ExitCode(6)!,
    }
    match frames::answer(null, visit) {
        null => {},
        _ => return process::ExitCode(7)!,
    }
    if calls != 3 { return process::ExitCode(8)!; }
    process::ExitCode(42)!
}"#).unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    super::plugin::build_plugin_client(&client, &index, &exe);
    let run = Command::new(exe)
        .arg(super::shared_image(&package))
        .output_timeout_for_runtime("round trip nested optional and error payloads");
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}
