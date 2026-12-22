// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, Path, TestWorkload, fs, support};
use std::process::Output;

#[path = "templates/candidates.rs"]
mod candidates;
#[path = "templates/defer.rs"]
mod defer;
#[path = "templates/enums.rs"]
mod enums;
#[path = "templates/flow.rs"]
mod flow;
#[path = "templates/loops.rs"]
mod loops;
#[path = "templates/places.rs"]
mod places;
#[path = "templates/ranges.rs"]
mod ranges;
#[path = "templates/structs.rs"]
mod structs;

fn publish(root: &Path, dir: &str, source: &str, selection: &str) -> Output {
    publish_for_target(root, dir, source, selection, None)
}

fn publish_for_target(
    root: &Path,
    dir: &str,
    source: &str,
    selection: &str,
    target: Option<&str>,
) -> Output {
    let file = root.join("provider.nia");
    let spec = root.join("exports.toml");
    fs::write(&file, source).unwrap();
    fs::write(
        &spec,
        format!("publisher='example'\nname='data'\nseries='stable'\n{selection}\n"),
    )
    .unwrap();
    let mut command = support::nia_command();
    command
        .args(["emit", "--obj"])
        .arg(&file)
        .arg("--publish-library")
        .arg(&spec);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    let output = command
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

fn emit(
    root: &Path,
    index: &Path,
    cache: &Path,
    expected: Option<i32>,
    hit: bool,
) -> Option<serde_json::Value> {
    let exe = root.join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let output = support::nia_command()
        .args(["--diagnostics-format=json", "emit", "--exe"])
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!("data={}", index.display()))
        .arg("--cache-dir")
        .arg(cache)
        .arg("-o")
        .arg(&exe)
        .args(["--timings=detail", "--timings-format=json"])
        .output_timeout_in_session("specialize template client");
    if let Some(code) = expected {
        super::assert_executable_cache(output, hit);
        let run = Command::new(&exe).output_timeout_for_runtime("run specialized client");
        assert_eq!(run.status.code(), Some(code), "{run:?}");
        fs::remove_file(exe).unwrap();
        return None;
    }
    assert!(!output.status.success() && !exe.exists(), "{output:?}");
    let log = String::from_utf8(output.stderr).unwrap();
    let report = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["diagnostics"].is_array())
        .unwrap_or_else(|| panic!("{log}"));
    let error = &report["diagnostics"][0];
    assert_eq!(error["code"], "E0301", "{report}");
    Some(report)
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
    let out = Command::new(exe).output_timeout_for_runtime("execute template client");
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
fn source_free_template_instances_canonicalize_const_arguments() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-instance-identity");
    success(publish(
        &root,
        "dist",
        "pub fun first[T, N: usize](values: [T; N]) T { values[0] }",
        "linkage='interface'\ntemplates=['first']",
    ));
    let index = root.join("dist/interface.nialib");
    let emit = |name: &str, body: &str| {
        let project = root.join(name);
        fs::create_dir_all(&project).unwrap();
        let source = project.join("main.nia");
        fs::write(&source, body).unwrap();
        let executable = project.join(format!("client{}", std::env::consts::EXE_SUFFIX));
        let mapping = format!("data={}", index.display());
        let output = support::nia_command()
            .args(["emit", "--exe"])
            .arg(&source)
            .args(["-M", mapping.as_str()])
            .arg("--cache-dir")
            .arg(project.join("cache"))
            .args(["--timings=detail", "--timings-format=json", "-o"])
            .arg(&executable)
            .output_timeout_in_session("emit source-free generic template client");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let record = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|record| record["counters"].is_object())
            .expect("structured monomorphization counters");
        let instances = record["counters"]["compiler.monomorphized_instances"]
            .as_u64()
            .expect("monomorphized instance count");
        let result = Command::new(executable)
            .output_timeout_for_runtime("run source-free generic template client");
        (result.status.code().unwrap(), instances)
    };

    let single = emit(
        "single",
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::first[i32, 4]([37, 0, 0, 0]))!
}"#,
    );
    let equivalent = emit(
        "equivalent",
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::first[i32, 4]([37, 0, 0, 0]) + data::first[i32, 3 + 1]([5, 0, 0, 0]))!
}"#,
    );
    assert_eq!(single.0, 37);
    assert_eq!(equivalent.0, 42);
    assert_eq!(
        equivalent.1, single.1,
        "equivalent closed const arguments must share one monomorphized instance"
    );

    let distinct_const = emit(
        "distinct-const",
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::first[i32, 4]([37, 0, 0, 0]) + data::first[i32, 3]([5, 0, 0]))!
}"#,
    );
    assert_eq!(distinct_const.0, 42);
    assert_eq!(
        distinct_const.1,
        single.1 + 1,
        "different array-length const arguments must retain separate instances"
    );

    let distinct_type = emit(
        "distinct-type",
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::first[i32, 4]([37, 0, 0, 0]) + (data::first[u32, 4]([5, 0, 0, 0]) as i32))!
}"#,
    );
    assert_eq!(distinct_type.0, 42);
    assert_eq!(
        distinct_type.1,
        single.1 + 1,
        "signed and unsigned type arguments must retain separate instances"
    );
}

#[test]
fn source_free_template_instances_preserve_distinct_trait_witnesses() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-instance-witness");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Select[Output] {
    fun value(self) Output;
}
pub fun choose[T, Output](value: T) Output where T: Select[Output] {
    value.value()
}
"#,
        "linkage='interface'\ntemplates=['choose']",
    ));
    let index = root.join("dist/interface.nialib");
    let emit = |name: &str, body: &str| {
        let project = root.join(name);
        fs::create_dir_all(&project).unwrap();
        let source = project.join("main.nia");
        fs::write(&source, body).unwrap();
        let executable = project.join(format!("client{}", std::env::consts::EXE_SUFFIX));
        let mapping = format!("data={}", index.display());
        let output = support::nia_command()
            .args(["emit", "--exe"])
            .arg(&source)
            .args(["-M", mapping.as_str()])
            .arg("--cache-dir")
            .arg(project.join("cache"))
            .args(["--timings=detail", "--timings-format=json", "-o"])
            .arg(&executable)
            .output_timeout_in_session("emit source-free generic witness client");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let record = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|record| record["counters"].is_object())
            .expect("structured monomorphization counters");
        let instances = record["counters"]["compiler.monomorphized_instances"]
            .as_u64()
            .expect("monomorphized instance count");
        let result = Command::new(executable)
            .output_timeout_for_runtime("run source-free generic witness client");
        (result.status.code().unwrap(), instances)
    };

    let single = emit(
        "single-witness",
        r#"using data;
using std::process;
struct Item {}
extend Item : data::Select[i32] { fun value(self) i32 { 20 } }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::choose[Item, i32](Item {}))!
}"#,
    );
    let distinct = emit(
        "distinct-witnesses",
        r#"using data;
using std::process;
struct Item {}
extend Item : data::Select[i32] { fun value(self) i32 { 20 } }
extend Item : data::Select[u32] { fun value(self) u32 { 22 } }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let signed = data::choose[Item, i32](Item {});
    let unsigned = data::choose[Item, u32](Item {});
    process::ExitCode(signed + (unsigned as i32))!
}"#,
    );

    assert_eq!(single.0, 20);
    assert_eq!(distinct.0, 42);
    assert_eq!(
        distinct.1,
        single.1 + 1,
        "different concrete trait witnesses must retain separate template instances"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn source_free_template_instances_canonicalize_on_i686_target() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-instance-i686");
    success(publish_for_target(
        &root,
        "dist",
        "pub fun value[N: usize]() usize { N }",
        "linkage='interface'\ntemplates=['value']",
        Some("x86-unknown-linux"),
    ));
    let index = root.join("dist/interface.nialib");
    let emit = |name: &str, calls: &str| {
        let project = root.join(name);
        fs::create_dir_all(&project).unwrap();
        let source = project.join("main.nia");
        fs::write(
            &source,
            format!(
                "using data;\nusing std::process;\npub fun main(init: process::Init) process::ExitCode!() {{\n    _ = init;\n    process::ExitCode(({calls}) as i32)!\n}}\n"
            ),
        )
        .unwrap();
        let executable = project.join("client");
        let mapping = format!("data={}", index.display());
        let output = support::nia_command()
            .args(["emit", "--exe"])
            .arg(&source)
            .args(["-M", mapping.as_str(), "--target", "x86-unknown-linux"])
            .arg("--cache-dir")
            .arg(project.join("cache"))
            .args(["--timings=detail", "--timings-format=json", "-o"])
            .arg(&executable)
            .output_timeout_in_session("emit i686 source-free generic client");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let record = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|record| record["counters"].is_object())
            .expect("structured monomorphization counters");
        let instances = record["counters"]["compiler.monomorphized_instances"]
            .as_u64()
            .expect("monomorphized instance count");
        let result =
            Command::new(executable).output_timeout_for_runtime("run i686 template client");
        (result.status.code().unwrap(), instances)
    };

    let single = emit("single", "data::value[4]()");
    let equivalent = emit("equivalent", "data::value[4]() + data::value[3 + 1]()");
    let distinct = emit("distinct", "data::value[4]() + data::value[5]()");

    assert_eq!(single.0, 4);
    assert_eq!(equivalent.0, 8);
    assert_eq!(equivalent.1, single.1);
    assert_eq!(distinct.0, 9);
    assert_eq!(distinct.1, single.1 + 1);
}

#[test]
fn builtin_predicates_survive_source_free_specialization() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-bounds");
    success(publish(
        &root,
        "dist",
        r#"
pub fun combine[A,B,C](x:A,y:B) C where A: Add[B, Output = C] { x + y }
pub fun identity[T](x:T) T where T: Sized + Eq[T] { x }
"#,
        "linkage='interface'\ntemplates=['combine','identity']",
    ));
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let value = data::combine[i32,i32,i32](37,5);
    process::ExitCode(data::identity[i32](value))!
}
"#,
    )
    .unwrap();
    run(&root, 42);
    fs::write(
        root.join("app.nia"),
        r#"using data;
struct Client { n: i32 }
fun main() i32 { data::identity[Client](Client { n: 2 }).n }
"#,
    )
    .unwrap();
    let rejected = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!(
            "data={}",
            root.join("dist/interface.nialib").display()
        ))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .output_timeout_in_session("reject unsatisfied imported bound");
    let report = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && report.contains("Eq") && report.contains("Client"),
        "{report}"
    );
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
fn transitive_helpers_are_private_and_changes_invalidate_clients() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-helpers");
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let xs: [i32; 2] = [37, 39];
    process::ExitCode(data::read[i32,2](xs) + data::other[i32](5))!
}
"#,
    )
    .unwrap();
    for (dir, pos, expected) in [("left", 0, 42), ("right", 1, 44)] {
        let source = format!(
            r#"
fun hidden[T](x:T) T {{ x }}
fun position() usize {{ {pos} }}
fun at[T,N: usize](xs:[T; N]) T {{ hidden[T](xs[position()]) }}
pub fun read[T,N: usize](xs:[T; N]) T {{ at[T,N](xs) }}
pub fun other[T](x:T) T {{ hidden[T](x) }}
fun unused[T](x:T) T {{ let y = x; y }}
"#
        );
        success(publish(
            &root,
            dir,
            &source,
            "linkage='interface'\ntemplates=['read','other']",
        ));
        fs::copy(
            root.join(dir).join("interface.nialib"),
            root.join("dist/interface.nialib"),
        )
        .unwrap();
        run(&root, expected);
    }
    fs::write(
        root.join("app.nia"),
        "using data; fun main() i32 { data::nia_query_helper_2[i32](42) }",
    )
    .unwrap();
    let rejected = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!(
            "data={}",
            root.join("dist/interface.nialib").display()
        ))
        .output_timeout_in_session("reject access to private template helper");
    let report = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && report.contains("nia_query_helper_2"),
        "{report}"
    );
}

#[test]
fn cross_module_templates_keep_same_named_helpers_distinct() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-module-closure");
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let xs: [i32; 2] = [37, 5];
    let pair = data::pair[i32](xs);
    process::ExitCode(pair.0 + pair.1)!
}
"#,
    )
    .unwrap();
    for (dir, index, expected) in [("different", 1, 42), ("changed", 0, 74)] {
        for (module, pos) in [("left", 0), ("right", index)] {
            fs::write(
                root.join(format!("{module}.nia")),
                format!(
                    r#"
fun position() usize {{ {pos} }}
pub fun get[T,N: usize](xs:[T;N]) T {{ xs[position()] }}
"#
                ),
            )
            .unwrap();
        }
        let published = publish(
            &root,
            dir,
            r#"
module left;
module right;
pub fun pair[T](xs:[T;2]) (T,T) { (left::get[T,2](xs),right::get[T,2](xs)) }
"#,
            "linkage='interface'\ntemplates=['pair']",
        );
        success(published);
        for path in ["left.nia", "right.nia"] {
            fs::remove_file(root.join(path)).unwrap();
        }
        fs::copy(
            root.join(dir).join("interface.nialib"),
            root.join("dist/interface.nialib"),
        )
        .unwrap();
        run(&root, expected);
    }
}

#[test]
fn invalid_transitive_dependency_does_not_publish_an_index() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-module-rejection");
    fs::write(
        root.join("dep.nia"),
        r#"
fun hidden[T](x:T) T { for i in { 0..1 } { _ = i; } x }
pub fun relay[T](x:T) T { hidden[T](x) }
"#,
    )
    .unwrap();
    let output = publish(
        &root,
        "dist",
        "module dep; pub fun read[T](x:T) T { dep::relay[T](x) }",
        "linkage='interface'\ntemplates=['read']",
    );
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success()
            && log.contains("hidden")
            && log.contains("iterator loop in templates"),
        "{log}"
    );
    assert!(!root.join("dist").exists());
}

#[test]
fn unsupported_templates_do_not_publish_partial_indices() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-errors");
    for (source, reason) in [
        ("fun read[T](x:T) T { x }", "must be public"),
        (
            "pub trait Mark[B:bool] {} pub fun read[T](x:T) T where T:Mark[true] { x }",
            "expected a type or usize binder",
        ),
        (
            "trait Mark {} pub fun read[T](x:T) T where T: Mark { x }",
            "public top-level",
        ),
        (
            "pub trait Mark { fun pass(self) Self { for i in { 0..1 } { _ = i; } self } } pub fun read[T](x:T) T where T: Mark { x }",
            "iterator loop in templates",
        ),
        (
            "pub fun read[T](x:T) T { let mut value:T; value=x; value }",
            "expected a template initializer",
        ),
        (
            "pub fun read[T](x:T) T { let mut n:i32=0; n |= 1; x }",
            "unsupported template assignment operator",
        ),
        (
            "pub fun read[T](x:T) T { for i in { 0..3 } { _ = i; } x }",
            "iterator loop in templates",
        ),
        (
            "pub fun read(x:i32) i32 { x }",
            "generic runtime definition",
        ),
        (
            "fun helper[T](x:T) T { for i in { 0..1 } { _ = i; } x } pub fun read[T](x:T) T { helper[T](x) }",
            "iterator loop in templates",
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

#[test]
fn source_traits_dispatch_to_client_implementations_without_provider_sources() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-traits");
    fs::write(
        root.join("contract.nia"),
        r#"
pub trait Map[A] {
    type Item;
    fun map(&self, extra:A) [Self as Map[A]]::Item;
}
pub fun apply[T,A,B](x:T,extra:A) B where T: Map[A, Item=B] { x.map(extra) }
"#,
    )
    .unwrap();
    success(publish(
        &root,
        "dist",
        r#"
module contract;
pub trait Mark {}
pub trait Score { fun make(n:i32) Self; fun score(self) i32; }
pub fun read[T,A,B](x:T,extra:A) B where T: Mark + contract::Map[A, Item=B] {
    contract::apply[T,A,B](x,extra)
}
pub fun score[T](n:i32) i32 where T:Score { [T]::make(n).score() }
"#,
        "linkage='interface'\ntemplates=['read','score']",
    ));
    fs::remove_file(root.join("contract.nia")).unwrap();
    let app = r#"using data;
using std::process;
struct Client { value: i32 }
extend Client : data::Mark {}
extend Client : data::Map[i32] {
    type Item = i32;
    fun map(&self, extra:i32) i32 { self.value + extra }
}
extend Client : data::Score {
    fun score(self) i32 { self.value }
    fun make(n:i32) Self { Client { value: n } }
}
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let n = data::read[Client,i32,i32](Client { value: 33 }, 4);
    process::ExitCode(n + data::score[Client](5))!
}
"#;
    fs::write(root.join("app.nia"), app).unwrap();
    run(&root, 42);
    run(&root, 42);
    fs::write(
        root.join("app.nia"),
        app.replace(
            "extend Client : data::Mark {}",
            "trait Mark {} extend Client : Mark {}",
        ),
    )
    .unwrap();
    let rejected = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!(
            "data={}",
            root.join("dist/interface.nialib").display()
        ))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .output_timeout_in_session("reject unrelated marker");
    let report = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && report.contains("Mark") && report.contains("Client"),
        "{report}"
    );
}

#[test]
fn trait_method_where_bounds_survive_source_free_specialization() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-method-where");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Extra {}
extend[T] T : Extra {}
pub trait Read {
    fun get(self) i32 where Self: Extra;
    fun fallback(self) i32 where Self: Extra { 1i32 }
}
extend[T] T : Read where T: Extra {
    fun get(self) i32 where Self: Extra { 41i32 }
}
pub fun read[T](value: T) i32 where T: Read + Extra {
    value.get()
}
"#,
        "linkage='interface'\ntemplates=['read']",
    ));
    assert!(!root.join("provider.nia").exists());
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Number {}
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[Number](Number {}))!
}
"#,
    )
    .unwrap();
    run(&root, 41);
}

#[test]
fn provider_trait_implementations_include_private_dependencies() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-trait-provider");
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[usize,usize](37) as i32)!
}
"#,
    )
    .unwrap();
    for (dir, extra, expected) in [("first", 5, 42), ("second", 6, 43)] {
        let provider = format!(
            r#"
pub trait Score {{
    type Result;
    fun score(self) [Self as Score]::Result;
}}
fun adjust(x:usize) usize {{ x + {extra} }}
extend usize : Score {{
    type Result = usize;
    fun score(self) usize {{ adjust(self) }}
}}
pub fun read[T,R](x:T) R where T:Score[Result=R] {{ x.score() }}
"#
        );
        success(publish(
            &root,
            dir,
            &provider,
            "linkage='interface'\ntemplates=['read']",
        ));
        fs::copy(
            root.join(dir).join("interface.nialib"),
            root.join("dist/interface.nialib"),
        )
        .unwrap();
        run(&root, expected);
    }
}

#[test]
fn generic_impl_and_default_methods_specialize_in_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-generic-impl");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Element {}
extend i32 : Element {}
pub trait Pick {
    type Item;
    fun first(self) [Self as Pick]::Item;
    fun chosen(self) [Self as Pick]::Item { self.first() }
}
fun head[T,N:usize](xs:[T;N]) T { xs[0] }
extend[T,N:usize] [T;N] : Pick where T: Sized + Element {
    type Item=T;
    fun first(self) T { head[T,N](self) }
}
extend (i32,i32) : Pick {
    type Item=i32;
    fun chosen(self) i32 { self.1 }
    fun first(self) i32 { self.0 }
}
pub fun read[T,R](x:T) R where T:Pick[Item=R] { x.chosen() }
"#,
        "linkage='interface'\ntemplates=['read']",
    ));
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Client { n:i32 }
extend Client : data::Pick {
    type Item=i32;
    fun first(self) i32 { self.n }
}
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[[i32;2],i32]([30,11]);
    let b = data::read[(i32,i32),i32]((1,5));
    let c = data::read[Client,i32](Client { n:7 });
    process::ExitCode(a+b+c)!
}
"#,
    )
    .unwrap();
    run(&root, 42);
    fs::write(
        root.join("app.nia"),
        r#"using data;
fun main() i32 {
    let values:[u8;2]=[1,2];
    data::read[[u8;2],u8](values) as i32
}
"#,
    )
    .unwrap();
    let rejected = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!(
            "data={}",
            root.join("dist/interface.nialib").display()
        ))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .output_timeout_in_session("reject missing element implementation");
    let report = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && report.contains("Pick") && report.contains("u8"),
        "{report}"
    );
}

#[test]
fn supertraits_and_projected_associated_bounds_survive_source_removal() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-supertraits");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Element {}
extend i32 : Element {}
pub trait Base[A] where A: Element {
    type Item;
    fun get(&self) [Self as Base[A]]::Item;
}
pub trait Child : Base[i32] {}
pub fun read[T,R](x:T) R where T: Child[[Self as Base[i32]]::Item=R] {
    x.get()
}
"#,
        "linkage='interface'\ntemplates=['read']",
    ));
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Client { value:i32 }
extend Client : data::Element {}
extend Client : data::Base[i32] {
    type Item=i32;
    fun get(&self) i32 { self.value }
}
extend Client : data::Child {}
pub fun main(init:process::Init) process::ExitCode!() {
    _=init;
    process::ExitCode(data::read[Client,i32](Client { value:42 }))!
}
"#,
    )
    .unwrap();
    run(&root, 42);
}

#[test]
fn associated_const_templates_round_trip_through_a_source_free_library() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-associated-const");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Measure { const Value: usize; }

extend[T, N: usize] [T; N] : Measure where T: Sized {
    const Value: usize = std::builtin::size[T]() * N;
}

pub trait Offset[A] { const Value: A; }
const Difference: i32 = -8i32;
extend u32 : Offset[i32] { const Value: i32 = Difference + 1i32; }
pub fun offset[T](value: T) i32 where T: Offset[i32] { [T as Offset[i32]]::Value }

pub fun measured[T](value: T) usize
where T: Measure
{
    [T as Measure]::Value
}
pub fun accept[T](value: [u8; [T as Measure]::Value]) u8
where T: Measure
{
    value[0]
}
"#,
        "linkage='interface'\ntemplates=['measured','accept','offset']",
    ));
    assert!(!root.join("provider.nia").exists());
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
struct Counter {}
extend Counter : data::Measure { const Value: usize = 42usize; }

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let measured = data::measured[Counter](Counter {})
        + data::measured[[u8; 1]]([0u8]);
    let accepted = data::accept[Counter]([2u8; 42]);
    let layout_accepted = data::accept[[u64; 2]]([5u8; 16]);
    process::ExitCode((measured as i32) + (accepted as i32) + (layout_accepted as i32) + data::offset[u32](0u32))!
}
"#,
    )
    .unwrap();
    run(&root, 43);
}

#[test]
fn method_predicate_on_a_concrete_trait_argument_survives_publication() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-method-argument");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Extra {}
extend i32 : Extra {}
pub trait Read[A] {
    fun get(self, x:A) A where A:Extra;
}
extend usize : Read[i32] {
    fun get(self, x:i32) i32 where i32:Extra { x }
}
pub fun read[T,A](value:T, x:A) A where T:Read[A], A:Extra { value.get(x) }
"#,
        "linkage='interface'\ntemplates=['read']",
    ));
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[usize,i32](0,42))!
}
"#,
    )
    .unwrap();
    run(&root, 42);
}

#[test]
fn generic_methods_preserve_mixed_binders_in_defaults_and_overrides() {
    compare_source_and_interface(
        "['read']",
        r#"
pub trait Mark[A] {}
extend bool : Mark[i32] {}
pub trait Pick[A,B] {
    fun select[T,N:usize,U](self, a:A, b:B, values:[T;N], marker:U) T where T:Sized, U:Sized + Mark[A] { values[0] }
}
extend[Y] (u8,Y) : Pick[Y,u8] {
    fun select[T,N:usize,U](self, a:Y, b:u8, values:[T;N], marker:U) T where T:Sized, U:Sized + Mark[Y] { values[N-1] }
}
extend usize : Pick[i32,u8] {}
pub fun read[R,A,B,T,N:usize,U](r:R,a:A,b:B,values:[T;N],marker:U) T where R:Pick[A,B], T:Sized, U:Sized + Mark[A] {
    r.select[T,N,U](a,b,values,marker)
}
"#,
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[usize,i32,u8,i32,2,bool](0,1,2,[30,5],true);
    let b = data::read[(u8,i32),i32,u8,i32,2,bool]((1,2),3,4,[6,12],false);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn generic_methods_dispatch_from_a_default_to_a_client_override() {
    compare_source_and_interface(
        "['via','first']",
        r#"
pub trait Lookup[A] {
    fun get[N:usize,T](self, v:[T;N]) T where T:Sized;
    fun forward[T,N:usize](self,v:[T;N]) T where T:Sized { self.get[N,T](v) }
    fun first[T,N:usize](v:[T;N]) T where T:Sized { v[0] }
}
pub fun via[R,A,T,N:usize](r:R,marker:A,v:[T;N]) T where R:Lookup[A], T:Sized {
    r.forward(v)
}
pub fun first[R,A,T,N:usize](r:R,marker:A,v:[T;N]) T where R:Lookup[A], T:Sized {
    [R]::first(v)
}
"#,
        r#"using data;
using std::process;
struct Client {}
extend Client : data::Lookup[u8] {
    fun get[N:usize,T](self,v:[T;N]) T where T:Sized { v[N-1] }
}
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let a = data::via[Client,u8,i32,2](Client {},0,[1,12]);
    let b = data::first[Client,u8,i32,2](Client {},0,[30,2]);
    process::ExitCode(a+b)!
}
"#,
    );
}

fn compare_source_and_interface(exports: &str, provider: &str, client: &str) {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-source-comparison");
    fs::write(root.join("app.nia"), client).unwrap();
    let source = root.join("data.nia");
    fs::write(&source, provider).unwrap();
    let exe = root.join(format!("source{}", std::env::consts::EXE_SUFFIX));
    success(
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(root.join("app.nia"))
            .arg("-M")
            .arg(format!("data={}", source.display()))
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("compile templates from source"),
    );
    let run_source = Command::new(exe).output_timeout_for_runtime("run source templates");
    assert_eq!(run_source.status.code(), Some(42), "{run_source:?}");
    fs::remove_file(source).unwrap();
    success(publish(
        &root,
        "dist",
        provider,
        &format!("linkage='interface'\ntemplates={exports}"),
    ));
    run(&root, 42);
}

#[test]
fn mixed_trait_binders_specialize_defaults_and_reordered_overrides() {
    compare_source_and_interface(
        "['read']",
        r#"
pub trait Pick[N:usize,A] {
    fun pick[T,M:usize](self,values:[A;N],extra:[T;M]) A where A:Sized,T:Sized { values[0] }
}
extend usize : Pick[2,i32] {}
extend[Y,K:usize] (Y,[u8;K]) : Pick[K,Y] {
    fun pick[T,M:usize](self,values:[Y;K],extra:[T;M]) Y where Y:Sized,T:Sized { values[K-1] }
}
pub fun read[R,N:usize,A,T,M:usize](r:R,values:[A;N],extra:[T;M]) A where R:Pick[N,A],A:Sized,T:Sized {
    r.pick[T,M](values,extra)
}
"#,
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[usize,2,i32,u8,3](0,[30,2],[1,2,3]);
    let b = data::read[(i32,[u8;2]),2,i32,u8,3]((0,[1,2]),[3,12],[1,2,3]);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn mixed_trait_binders_preserve_inherited_projections_and_client_constants() {
    compare_source_and_interface(
        "['read','offset']",
        r#"
pub trait Base[N:usize,A] {
    type Item;
    fun get(&self,values:[A;N]) [Self as Base[N,A]]::Item where A:Sized;
}
pub trait Child[A,N:usize] : Base[N,A] {}
pub trait Offset[N:usize,A] { const Value:A; }
pub fun read[R,A,N:usize,B](r:R,values:[A;N]) B where R:Child[A,N,[Self as Base[N,A]]::Item=B],A:Sized {
    r.get(values)
}
pub fun offset[R,N:usize](r:R) i32 where R:Offset[N,i32] { [R as Offset[N,i32]]::Value }
"#,
        r#"using data;
using std::process;
struct Client {}
extend Client : data::Base[2,i32] {
    type Item=i32;
    fun get(&self,values:[i32;2]) i32 where i32:Sized { values[1] }
}
extend Client : data::Child[i32,2] {}
extend Client : data::Offset[2,i32] { const Value:i32=12; }
extend Client : data::Offset[3,i32] { const Value:i32=5; }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[Client,i32,2,i32](Client {},[1,30]);
    let b = data::offset[Client,2](Client {});
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn mixed_trait_binders_substitute_in_method_predicates() {
    compare_source_and_interface(
        "['select','sizeOf']",
        r#"
pub trait Mark[N:usize,A] {}
extend bool : Mark[2,i32] {}
pub trait Pick[N:usize,A] {
    fun select[T](values:[A;N], marker:T) A where A:Sized, T:Mark[N,A] { values[N-1] }
}
extend usize : Pick[2,i32] {}
pub trait Size[N:usize] { const Value:usize; }
extend[K:usize] [u8;K] : Size[K] { const Value:usize=K+1; }
pub fun select[R,A,N:usize,T](r:R,values:[A;N],marker:T) A where R:Pick[N,A], A:Sized, T:Mark[N,A] {
    [R]::select[T](values,marker)
}
pub fun sizeOf[R,N:usize](r:R) usize where R:Size[N] { [R as Size[N]]::Value }
"#,
        r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let a = data::select[usize,i32,2,bool](0,[1,39],true);
    let b = data::sizeOf[[u8;2],2]([0,1]);
    process::ExitCode(a+(b as i32))!
}
"#,
    );
}
