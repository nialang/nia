// SPDX-License-Identifier: GPL-3.0-or-later
//! Change only the provider's implementation set while keeping the client fixed.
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
    assert!(
        error["summary"].as_str().unwrap().contains("Score"),
        "{report}"
    );
    let label = &error["labels"][0];
    let span = label["start"].as_u64().unwrap() as usize..label["end"].as_u64().unwrap() as usize;
    assert_eq!(&CLIENT[span], "data::read[usize,usize](37)", "{report}");
    Some(report)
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
        assert_eq!(edited, clean, "{release}");
        let repeated = emit(&root, &index, &shared, expected, expected.is_some());
        assert_eq!(repeated, clean, "{release}");
        if implementation.is_empty() {
            assert_eq!(missing.get_or_insert(clean.unwrap()), &edited.unwrap());
        }
    }
}
