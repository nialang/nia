// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare edited and clean trait selection across a source-free boundary.
use super::{Command, CommandExt, Path, TestWorkload, fs, publish, success, support};

const CLIENT: &str = r#"using data;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[usize,usize](37) as i32)!
}
"#;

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
        .output_timeout_in_session("resolve provider implementation");
    if let Some(code) = expected {
        super::super::assert_executable_cache(output, hit);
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

fn check_error(report: &serde_json::Value, source: &str, call: &str, required: &str) {
    let error = &report["diagnostics"][0];
    assert!(
        error["summary"].as_str().unwrap().contains(required),
        "{report}"
    );
    let label = &error["labels"][0];
    let span = label["start"].as_u64().unwrap() as usize..label["end"].as_u64().unwrap() as usize;
    assert_eq!(&source[span], call, "{report}");
}

#[test]
fn provider_impl_edits_match_clean_specialization_and_diagnostics() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-candidates");
    fs::write(root.join("app.nia"), CLIENT).unwrap();
    let index = root.join("data.nialib");
    let shared = root.join("shared");
    let mut missing = None;
    for (release, implementation, expected) in [
        ("absent", "", None),
        (
            "added",
            "extend usize : Score { type Result=usize; fun score(self) usize { self+2 } }",
            Some(39),
        ),
        (
            "changed",
            "extend usize : Score { type Result=i32; fun score(self) i32 { 41i32 } }",
            None,
        ),
        (
            "restored",
            "extend usize : Score { type Result=usize; fun score(self) usize { self+5 } }",
            Some(42),
        ),
        ("removed", "", None),
    ] {
        let source = format!(
            r#"
pub trait Score {{
    type Result;
    fun score(self) [Self as Score]::Result;
}}
pub fun read[T,R](x:T) R where T:Score[Result=R] {{ x.score() }}
{implementation}
"#
        );
        success(publish(
            &root,
            release,
            &source,
            "linkage='interface'\ntemplates=['read']",
        ));
        fs::copy(root.join(release).join("interface.nialib"), &index).unwrap();
        // Release each clean cache before the next build. Only the shared
        // cache should carry any state from the preceding release.
        let clean = emit(
            &root,
            &index,
            &nia_test_support::test_dir("clean-impl"),
            expected,
            false,
        );
        let edited = emit(&root, &index, &shared, expected, false);
        if let Some(report) = &clean {
            check_error(report, CLIENT, "data::read[usize,usize](37)", "Score");
        }
        assert_eq!(edited, clean, "{release}");
        let repeated = emit(&root, &index, &shared, expected, expected.is_some());
        assert_eq!(repeated, clean, "{release}");
        if implementation.is_empty() {
            assert_eq!(missing.get_or_insert(clean.unwrap()), &edited.unwrap());
        }
    }
}

#[test]
fn const_witness_client_edits_preserve_results_and_missing_instance_diagnostics() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("const-witness-client");
    success(publish(
        &root,
        "dist",
        r#"
pub trait Select[N:usize,A] { fun value(self) A; }
pub fun choose[T,N:usize,A](x:T) A where T:Select[N,A] { x.value() }
"#,
        "linkage='interface'\ntemplates=['choose']",
    ));
    let index = root.join("dist/interface.nialib");
    let cache = root.join("shared");
    let source = r#"using data;
using std::process;
struct Client {}
extend Client : data::Select[2,i32] { fun value(self) i32 { 30 } }
extend Client : data::Select[3,i32] { fun value(self) i32 { 12 } }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::choose[Client,2,i32](Client {}) + data::choose[Client,3,i32](Client {}))!
}
"#;
    let app = root.join("app.nia");
    fs::write(&app, source).unwrap();
    emit(&root, &index, &cache, Some(42), false);
    emit(&root, &index, &cache, Some(42), true);
    fs::write(&app, source.replace("{ 12 }", "{ 7 }")).unwrap();
    emit(&root, &index, &cache, Some(37), false);
    emit(
        &root,
        &index,
        &nia_test_support::test_dir("clean-witness"),
        Some(37),
        false,
    );
    let missing = source.replace("choose[Client,3,i32]", "choose[Client,4,i32]");
    fs::write(&app, &missing).unwrap();
    let edited = emit(&root, &index, &cache, None, false).unwrap();
    let clean = emit(
        &root,
        &index,
        &nia_test_support::test_dir("missing-witness"),
        None,
        false,
    )
    .unwrap();
    assert_eq!(edited, clean);
    check_error(
        &edited,
        &missing,
        "data::choose[Client,4,i32](Client {})",
        "Client: Select[4, i32]",
    );
}
