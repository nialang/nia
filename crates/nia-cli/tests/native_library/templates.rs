// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, Path, TestWorkload, fs, support};
use std::process::Output;

fn publish(root: &Path, dir: &str, source: &str, selection: &str) -> Output {
    let file = root.join("provider.nia");
    let spec = root.join("exports.toml");
    fs::write(&file, source).unwrap();
    fs::write(
        &spec,
        format!("publisher='example'\nname='data'\nseries='stable'\n{selection}\n"),
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&file)
        .arg("--publish-library")
        .arg(&spec)
        .arg("--out-dir")
        .arg(root.join(dir))
        .output_timeout_in_session("publish templates");
    fs::remove_file(file).unwrap();
    fs::remove_file(spec).unwrap();
    output
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run(root: &Path, expected: i32) {
    let exe = root.join(format!("app{}", std::env::consts::EXE_SUFFIX));
    success(
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(root.join("app.nia"))
            .arg("-M")
            .arg(format!(
                "data={}",
                root.join("dist/interface.nialib").display()
            ))
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("instantiate imported template"),
    );
    let out = Command::new(exe).output_timeout_in_session("execute template client");
    assert_eq!(out.status.code(), Some(expected), "{out:?}");
}

#[test]
fn index_only_templates_specialize_client_types_and_invalidate_cached_code() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-client");
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Client { value: i32 }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let pair = data::make[Client, i32](Client { value: 37 }, 5);
    let chosen = data::choose[Client](pair.0, Client { value: 39 });
    let values: [i32; 2] = [1, pair.1];
    let n = data::count[2]();
    process::ExitCode(chosen.value + data::at[i32, 2](values, n - 1))!
}
"#,
    )
    .unwrap();
    for (dir, choice, expected) in [("original", "x", 42), ("changed", "y", 44)] {
        let source = format!(
            r#"pub fun choose[T](x: T, y: T) T {{ {choice} }}
pub fun make[A, B](a: A, b: B) (A, B) {{ (a, b) }}
pub fun count[N: usize]() usize {{ N }}
pub fun at[T, N: usize](values: [T; N], i: usize) T {{ values[i] }}
"#
        );
        success(publish(
            &root,
            dir,
            &source,
            "linkage='interface'\ntemplates=['choose','make','count','at']",
        ));
        assert_eq!(fs::read_dir(root.join(dir)).unwrap().count(), 1);
        fs::copy(
            root.join(dir).join("interface.nialib"),
            root.join("dist/interface.nialib"),
        )
        .unwrap();
        run(&root, expected);
        run(&root, expected);
    }
}

#[test]
fn layout_templates_resolve_symbolic_lengths_after_client_substitution() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-layout");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Client { a: u32, b: u32 }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let values: [u8; 9] = [1, 2, 3, 4, 5, 6, 7, 8, 9];
    let last = data::trailing[Client](values);
    let empty = data::padded[()]();
    let padded = data::padded[Client]();
    let measure = data::measure[Client, 2](3);
    process::ExitCode((empty + padded + measure + (last as usize)) as i32)!
}
"#,
    )
    .unwrap();
    for (dir, query, expected) in [("size", "size", 40), ("align", "align", 36)] {
        let source = format!(
            r#"
pub fun trailing[T](a: [u8; std::builtin::size[T]() + 1]) u8 where T: Sized {{
    a[std::builtin::size[T]()]
}}
pub fun padded[T]() usize where T: Sized {{
    std::builtin::size[[u8; std::builtin::size[T]() + 1]]()
}}
pub fun measure[T, N: usize](offset: usize) usize where T: Sized {{
    std::builtin::size[[T; N]]() + std::builtin::{query}[T]() - offset
}}
"#
        );
        success(publish(
            &root,
            dir,
            &source,
            "linkage='interface'\ntemplates=['trailing','padded','measure']",
        ));
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::copy(
            root.join(dir).join("interface.nialib"),
            root.join("dist/interface.nialib"),
        )
        .unwrap();
        run(&root, expected);
    }
}

#[test]
fn templates_and_native_entries_share_an_index() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("mixed-templates");
    success(publish(
        &root,
        "dist",
        "pub fun answer() i32 { 42 } pub fun first[T](p: (T, T)) T { p.0 }",
        "linkage='static'\nexports=['answer']\ntemplates=['first']",
    ));
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::first[i32]((data::answer(), 0)))!
}
"#,
    )
    .unwrap();
    run(&root, 42);
}

#[test]
fn unsupported_templates_do_not_publish_partial_indices() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-errors");
    for (source, reason) in [
        ("fun read[T](x:T) T { x }", "must be public"),
        (
            "pub fun read[T](x:T) T where T: Eq[T] { x }",
            "only Sized bounds are supported",
        ),
        (
            "pub fun read(x:i32) i32 { x }",
            "generic runtime definition",
        ),
        (
            "fun helper[T](x:T) T { x } pub fun read[T](x:T) T { helper[T](x) }",
            "unsupported expression",
        ),
    ] {
        let out = publish(
            &root,
            "dist",
            source,
            "linkage='interface'\ntemplates=['read']",
        );
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && log.contains(reason), "{log}");
        assert!(!root.join("dist").exists());
    }
}
