// SPDX-License-Identifier: GPL-3.0-or-later
//! Historical requirements are portable between readers of the same schema.
//! A native index remains specific to the compiler that produced it.
use super::{Command, CommandExt, Path, PathBuf, PublishedIndex, TestWorkload, fs};
use nia_package_metadata::library::ClientRequirements;
use std::process::Output;

struct Release {
    compiler: PathBuf,
    index: PathBuf,
}

fn command(binary: &Path) -> Command {
    nia_test_support::nia_command_with_resource_root(
        binary,
        nia_test_support::workspace_root().join("lib"),
    )
}

impl Release {
    fn publish(compiler: PathBuf, project: &Path, retaining: &str, pure: &str) -> Self {
        fs::create_dir(project).unwrap();
        let provider = project.join("provider.nia");
        let selection = project.join("selection.toml");
        let package = project.join("package");
        fs::write(
            &provider,
            format!(
                r#"
pub fun {retaining}(callback: &extern fun(i32, &mut opaque) i32, context: &mut opaque) i32 {{
    callback(39i32, context)
}}
pub fun {pure}(callback: &extern fun(i32, &mut opaque) i32, context: &mut opaque) i32 {{
    42i32
}}
"#
            ),
        )
        .unwrap();
        fs::write(
            &selection,
            r#"publisher = "example"
name = "callbacks"
series = "stable"
linkage = "static"
exports = ["upgrade", "downgrade"]
"#,
        )
        .unwrap();
        let output = command(&compiler)
            .args(["emit", "--obj", "--release"])
            .arg(&provider)
            .arg("--publish-library")
            .arg(&selection)
            .arg("--out-dir")
            .arg(&package)
            .output_timeout_in_session("publish historical provider");
        assert!(output.status.success(), "{output:?}");
        fs::remove_file(provider).unwrap();
        fs::remove_file(selection).unwrap();
        Self {
            compiler,
            index: package.join("interface.nialib"),
        }
    }

    fn build(&self, index: &Path, source: &Path, executable: &Path) -> Output {
        command(&self.compiler)
            .args(["emit", "--exe"])
            .arg(source)
            .arg("--cache-dir")
            .arg(source.with_extension("cache"))
            .args(["--timings=detail", "--timings-format=json"])
            .arg("-M")
            .arg(format!("frames={}", index.display()))
            .arg("-o")
            .arg(executable)
            .output_timeout_in_session("rebuild client with its saved requirements")
    }
}

fn run(exe: &Path, expected: i32) {
    let output = Command::new(exe).output_timeout_for_runtime("run source-free historical client");
    assert_eq!(output.status.code(), Some(expected), "{output:?}");
}

fn exchange(root: &Path, name: &str, first: &Release, second: &Release) {
    let source = root.join(format!("{name}.nia"));
    let exe = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &source,
        format!(
            r#"using frames;
using std::process;
extern fun visit(value: i32, context: &mut opaque) i32 {{
    _ = context;
    value
}}
pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    let mut local: i32 = 0;
    process::ExitCode(frames::{name}(visit, &mut local as &mut opaque))!
}}
"#
        ),
    )
    .unwrap();
    let emit = |release: &Release, hit| {
        super::assert_executable_cache(release.build(&release.index, &source, &exe), hit);
    };
    emit(first, false);
    run(&exe, 39);
    let sidecar = super::requirements::only_sidecar(&exe);
    let read =
        || ClientRequirements::read(&sidecar, nia_target::TargetConfig::host().unwrap()).unwrap();
    let saved = read();
    assert_eq!(saved.exports.len(), 1);
    assert_eq!(saved.exports[0].name, name);
    assert!(saved.exports[0].effects.retained_parameters.contains(&1));
    let snapshot = || {
        (
            blake3::hash(&fs::read(&exe).unwrap()),
            fs::read(&sidecar).unwrap(),
        )
    };
    let before = snapshot();
    // Prove there is a restorable executable for the exact invocation
    // later used to attempt rollback. Check both the image and sidecar.
    fs::remove_file(&exe).unwrap();
    fs::remove_file(&sidecar).unwrap();
    emit(first, true);
    assert_eq!(snapshot(), before);
    run(&exe, 39);

    if first.compiler != second.compiler {
        let foreign = second.build(&first.index, &source, &exe);
        assert!(
            !foreign.status.success()
                && String::from_utf8_lossy(&foreign.stderr)
                    .contains("requires the producing compiler build"),
            "{foreign:?}"
        );
        assert_eq!(snapshot(), before);
    }

    // The unused export adds retention in this direction. It must not
    // participate in the comparison of the one root the client used.
    emit(second, false);
    run(&exe, 42);
    let updated = read();
    assert_eq!(updated.exports.len(), 1);
    assert_eq!(updated.exports[0].name, name);
    assert!(updated.exports[0].effects.retained_parameters.is_empty());

    let after = snapshot();
    fs::remove_file(&exe).unwrap();
    emit(second, true);
    assert_eq!(snapshot(), after);
    run(&exe, 42);

    let rejected = first.build(&first.index, &source, &exe);
    assert!(
        !rejected.status.success()
            && String::from_utf8_lossy(&rejected.stderr).contains(&format!(
                "contract changed for required export `{name}` (effects)"
            )),
        "{rejected:?}"
    );
    assert_eq!(snapshot(), after);
    run(&exe, 42);
}

fn previous_compiler() -> PathBuf {
    let previous = PathBuf::from(
        std::env::var_os("NIA_TEST_PREVIOUS_COMPILER").expect("set NIA_TEST_PREVIOUS_COMPILER"),
    );
    assert!(
        previous.is_absolute(),
        "provide an absolute path to the historical compiler"
    );
    previous
}

#[test]
#[ignore = "requires NIA_TEST_PREVIOUS_COMPILER with matching schema and resources"]
fn same_schema_compilers_exchange_historical_requirements() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-history");
    let previous = previous_compiler();
    let old = Release::publish(previous, &root.join("old"), "upgrade", "downgrade");
    let new = Release::publish(
        env!("CARGO_BIN_EXE_nia").into(),
        &root.join("new"),
        "downgrade",
        "upgrade",
    );
    let old_index = PublishedIndex::read(&old.index);
    let new_index = PublishedIndex::read(&new.index);
    assert_eq!(old_index.identity(), new_index.identity());
    assert_ne!(
        old_index.compiler, new_index.compiler,
        "use distinct compiler builds"
    );
    exchange(&root, "upgrade", &old, &new);
    exchange(&root, "downgrade", &new, &old);
}

#[test]
fn warm_executable_cannot_replace_a_stricter_client_contract() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-warm-history");
    let compiler = PathBuf::from(env!("CARGO_BIN_EXE_nia"));
    let first = Release::publish(
        compiler.clone(),
        &root.join("first"),
        "upgrade",
        "downgrade",
    );
    let second = Release::publish(compiler, &root.join("second"), "downgrade", "upgrade");
    exchange(&root, "upgrade", &first, &second);
}

#[test]
#[ignore = "requires NIA_TEST_PREVIOUS_COMPILER with matching resources"]
fn distinct_compilers_do_not_share_semantic_or_native_products() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("distinct-compiler-cache");
    let previous = previous_compiler();
    let current = Path::new(env!("CARGO_BIN_EXE_nia"));
    let cache = root.join("cache");
    let main = root.join("main.nia");
    fs::write(
        &main,
        r#"using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(42)!
}
"#,
    )
    .unwrap();
    let check = |binary: &Path, source: &Path, dir: &Path| {
        command(binary)
            .arg("check")
            .arg(source)
            .arg("--cache-dir")
            .arg(dir)
            .args([
                "--timings=detail",
                "--timings-format=json",
                "--diagnostics-format=json",
            ])
            .output_timeout_in_session("check compiler-specific facts")
    };
    let counters = |output: Output| {
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["counters"].is_object())
            .unwrap()["counters"]
            .take()
    };
    for (binary, hit) in [
        (previous.as_path(), 0),
        (previous.as_path(), 1),
        (current, 0),
        (current, 1),
    ] {
        let values = counters(check(binary, &main, &cache));
        assert_eq!(
            values["compiler.check_certificate_hits"], hit,
            "{binary:?} {values}"
        );
    }
    // Different output paths bypass the final standalone action. Inspect the
    // object and link layers independently of its compiler key.
    for (binary, name, hit) in [
        (previous.as_path(), "old", false),
        (current, "new", false),
        (current, "again", true),
    ] {
        let exe = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let values = counters(
            command(binary)
                .args(["emit", "--exe"])
                .arg(&main)
                .arg("--cache-dir")
                .arg(&cache)
                .arg("-o")
                .arg(&exe)
                .args(["--timings=detail", "--timings-format=json"])
                .output_timeout_in_session("link compiler-specific products"),
        );
        assert_eq!(values["build.standalone_emit_hits"], 0, "{values}");
        assert_eq!(values["link.result_reuse_hits"], u64::from(hit), "{values}");
        assert_eq!(
            values["llvm.object_reuse_hits"].as_u64().unwrap() > 0,
            hit,
            "{values}"
        );
        run(&exe, 42);
    }

    // A previous checker may accept this unsatisfied method bound. Its
    // certificate must never suppress the current checker's error.
    let bad = root.join("bad.nia");
    fs::write(
        &bad,
        r#"trait Mark[A] {}
trait Pick[A] {
    fun get[T](self,x:T) T where T:Mark[A] { x }
}
fun read[R](r:R) bool where R:Pick[u8] { r.get[bool](true) }
"#,
    )
    .unwrap();
    let previous_result = check(&previous, &bad, &cache);
    let diagnostic = |output: Output| {
        assert!(!output.status.success(), "{output:?}");
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["diagnostics"].is_array())
            .unwrap()
    };
    if !previous_result.status.success() {
        assert_eq!(
            diagnostic(previous_result)["diagnostics"][0]["code"],
            "E0301"
        );
    }
    let clean = diagnostic(check(current, &bad, &root.join("clean")));
    assert_eq!(clean["diagnostics"][0]["code"], "E0301");
    assert!(
        clean["diagnostics"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("Mark[u8]")
    );
    assert_eq!(diagnostic(check(current, &bad, &cache)), clean);
}
