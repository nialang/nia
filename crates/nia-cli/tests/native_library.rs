// SPDX-License-Identifier: GPL-3.0-or-later
use nia_test_support::{CommandExt, TestWorkload};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "native_library/archive.rs"]
mod archive;
#[path = "native_library/callbacks.rs"]
mod callbacks;
#[path = "native_library/dependencies.rs"]
mod dependencies;
#[path = "native_library/enums.rs"]
mod enums;
#[path = "native_library/history.rs"]
mod history;
#[path = "native_library/lifecycle.rs"]
mod lifecycle;
#[path = "native_library/platform.rs"]
mod platform;
#[path = "native_library/plugin.rs"]
mod plugin;
#[path = "native_library/query.rs"]
mod query;
#[path = "native_library/requirements.rs"]
mod requirements;
#[path = "native_library/services.rs"]
mod services;
#[path = "native_library/shared.rs"]
mod shared;
#[path = "native_library/templates.rs"]
mod templates;
use crate::support;

// Inspect the CLI's external wire format independently of this test
// executable's compiler identity. Production imports still use Library::open.
#[derive(serde::Deserialize)]
struct PublishedIndex {
    epoch: u32,
    target: String,
    compiler: String,
    execution: PublishedExecution,
    artifacts: PublishedArtifacts,
    dependencies: Vec<PublishedDependency>,
    interface: nia_package_metadata::library::Interface,
}

#[derive(serde::Deserialize)]
struct PublishedArtifacts {
    kind: String,
}

#[derive(serde::Deserialize)]
struct PublishedDependency {
    requirements: Option<PublishedRequirements>,
}

#[derive(serde::Deserialize)]
struct PublishedRequirements {
    execution: PublishedExecution,
}

#[derive(Clone, serde::Deserialize)]
struct PublishedExecution {
    cpu: String,
    features: u32,
    activation: bool,
    minimum_os: Option<String>,
    services: PublishedServices,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishedServices {
    startup: String,
    trap: String,
    allocator: String,
    stack_probe: String,
}

impl PublishedIndex {
    fn read(path: &Path) -> Self {
        let bytes = fs::read(path).unwrap();
        let (header, payload) = bytes.split_at_checked(40).unwrap();
        assert_eq!(&header[..8], nia_compat::formats::LIBRARY_INTERFACE.magic);
        assert_eq!(&header[8..], blake3::hash(payload).as_bytes());
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            record: PublishedIndex,
        }
        let Document { record: index } = toml::from_str(str::from_utf8(payload).unwrap()).unwrap();
        assert_eq!(index.epoch, nia_compat::PROTOCOL_EPOCH);
        let target = nia_target::TargetConfig::parse(&index.target).unwrap();
        assert_eq!(index.execution.cpu, target.baseline_cpu());
        assert_eq!(
            index.execution.features,
            nia_target::CpuFeatures::baseline(target).bits()
        );
        assert_eq!(
            index.execution.minimum_os,
            target.minimum_os_version().map(|v| v.to_string())
        );
        let services = &index.execution.services;
        assert_eq!(services.startup, "bare");
        assert_eq!(services.trap, "direct");
        assert_eq!(services.allocator, "explicit");
        let expected = match (target.os(), index.artifacts.kind.as_str()) {
            (nia_target::Os::Windows, "static") => "final_link_chkstk",
            (nia_target::Os::Windows, "shared") => "image_chkstk",
            (_, "interface" | "static" | "shared") => "none",
            (_, kind) => panic!("unexpected artifact kind {kind}"),
        };
        assert_eq!(services.stack_probe, expected);
        index
    }

    fn identity(&self) -> String {
        let interface = &self.interface;
        format!(
            "{}.{}.{}.{}",
            interface.publisher, interface.name, interface.series, self.epoch
        )
    }

    fn symbol(&self) -> String {
        format!(
            "nia_query_table_{}",
            blake3::hash(self.identity().as_bytes()).to_hex()
        )
    }
}

fn shared_image(directory: &Path) -> PathBuf {
    let mut images = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == std::env::consts::DLL_EXTENSION)
        });
    let image = images.next().expect("published shared library image");
    assert!(
        images.next().is_none(),
        "ambiguous shared image in {}",
        directory.display()
    );
    image
}

fn copy_image_to_client(root: &Path, library_directory: &Path) -> PathBuf {
    let image = shared_image(library_directory);
    fs::copy(&image, root.join(image.file_name().unwrap())).unwrap();
    image
}

fn publish(root: &Path, name: &str, ty: &str, delta: i32) {
    publish_with_linkage(root, name, ty, delta, "shared");
}

fn publish_with_linkage(root: &Path, name: &str, ty: &str, delta: i32, linkage: &str) {
    publish_series(root, name, ty, delta, linkage, "stable");
}

fn publish_series(root: &Path, name: &str, ty: &str, delta: i32, linkage: &str, series: &str) {
    fs::write(
        root.join("provider.nia"),
        format!(
            "pub fun answer() i32 {{ 39 }}\npub fun swap(value: ({ty}, {ty})) ({ty}, {ty}) {{ (value.1 + {delta}, value.0) }}"
        ),
    )
    .unwrap();
    fs::write(
        root.join("exports.toml"),
        format!(
            r#"publisher="example"
name="frames"
series="{series}"
linkage="{linkage}"
exports=["answer","swap"]
"#
        ),
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(root.join("provider.nia"))
        .arg("--publish-library")
        .arg(root.join("exports.toml"))
        .arg("--out-dir")
        .arg(root.join(name))
        .arg("--release")
        .output_timeout_in_session("publish native library");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(root.join("provider.nia")).unwrap();
    fs::remove_file(root.join("exports.toml")).unwrap();
}

#[test]
fn publication_reports_the_incompatible_option_and_accepts_explicit_defaults() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-publication-options");
    let source = root.join("provider.nia");
    let spec = root.join("exports.toml");
    let output = root.join("dist");
    fs::write(&source, "pub fun answer() i32 { 42 }").unwrap();
    fs::write(&spec, "publisher='example'\nname='frames'\nseries='stable'\nlinkage='static'\nexports=['answer']\n").unwrap();
    let run = |args: &[&str]| {
        support::nia_command()
            .args(["--diagnostics-format=json", "emit", "--obj"])
            .arg(&source)
            .arg("--publish-library")
            .arg(&spec)
            .arg("--out-dir")
            .arg(&output)
            .args(args)
            .output_timeout_in_session("check publication options")
    };
    for (arg, code, reason) in [
        (
            "--cpu=native",
            "E0103",
            "native library publication requires baseline CPU, got native",
        ),
        (
            "--runtime=freestanding",
            "E0103",
            "native library publication requires bare runtime",
        ),
        (
            "--opt-report",
            "E0105",
            "--opt-report cannot be used with --publish-library",
        ),
    ] {
        let result = run(&[arg]);
        assert!(!result.status.success(), "{result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
        let diagnostic = &report["diagnostics"][0];
        assert_eq!(diagnostic["code"], code, "{report}");
        assert_eq!(diagnostic["summary"], reason, "{report}");
        assert!(!output.exists());
    }
    let result = run(&["--cpu=baseline", "--runtime=bare"]);
    assert!(result.status.success(), "{result:?}");
    assert!(output.join("interface.nialib").is_file());
}

#[test]
fn publication_rejects_unavailable_or_open_exports_without_installing_files() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-invalid");
    fs::create_dir_all(&root).unwrap();
    let spec = root.join("exports.toml");
    let source = root.join("provider.nia");
    let output = root.join("dist");
    fs::write(
        &spec,
        "publisher='example'\nname='frames'\nseries='stable'\nlinkage='shared'\nexports=['read']\n",
    )
    .unwrap();
    for (body, reason) in [
        ("pub fun other() i32 { 0 }", "missing library function"),
        ("fun read() i32 { 1 }", "must be public"),
        ("pub fun read[T](x: T) T { x }", "requires a closed"),
        (
            "struct Hidden { x: i32 } pub fun read(x: Hidden) i32 { x.x }",
            "parameter 1",
        ),
        (
            "pub struct Box[T] { x: T } pub fun read(x: Box[i32]) i32 { x.x }",
            "parameter 1",
        ),
        ("pub fun read(x: &i32) i32 { x.* }", "parameter 1"),
        (
            "trait Measure { fun measure(&self) i32; } pub fun read(x: &Measure) i32 { x.measure() }",
            "no stable native table contract",
        ),
    ] {
        fs::write(&source, body).unwrap();
        let result = support::nia_command()
            .args(["emit", "--obj"])
            .arg(&source)
            .arg("--publish-library")
            .arg(&spec)
            .arg("--out-dir")
            .arg(&output)
            .output_timeout_in_session("reject invalid library export");
        let log = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && log.contains(reason),
            "{body}: {log}"
        );
        assert!(!output.exists());
    }
}

#[test]
fn source_free_client_checks_replacements_before_native_calls() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library");
    fs::create_dir_all(&root).unwrap();
    publish(&root, "old", "i32", 2);
    let package = root.join("relocated");
    fs::rename(root.join("old"), &package).unwrap();
    let file = root.join("main.nia");
    fs::write(
        &file,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if frames::answer() != 39 { return process::ExitCode(93)!; }
    if not frames::isCompatible() { return process::ExitCode(90)!; }
    let first = frames::swap((0, 40));
    let pair = frames::swap((7, 40));
    if first.0 != pair.0 { return process::ExitCode(92)!; }
    if pair.1 != 7 { return process::ExitCode(91)!; }
    process::ExitCode(pair.0)!
}"#,
    )
    .unwrap();
    let exe = root.join("client.exe");
    let map = format!("frames={}", package.join("interface.nialib").display());
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&file)
        .args(["-M", &map, "-o"])
        .arg(&exe)
        .output_timeout_in_session("build source-free client");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let check = || {
        support::nia_command()
            .arg("check")
            .arg(&file)
            .args(["-M", &map])
            .output_timeout_in_session("check native client")
    };
    let checked = check();
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let index = package.join("interface.nialib");
    let mut bytes = fs::read(&index).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&index, &bytes).unwrap();
    let corrupt = check();
    assert!(!corrupt.status.success());
    assert!(String::from_utf8_lossy(&corrupt.stderr).contains("integrity check failed"));
    bytes[last] ^= 1;
    fs::write(&index, bytes).unwrap();
    publish(&root, "fixed", "i32", 3);
    publish(&root, "broken", "u32", 4);
    for (dir, expected) in [("relocated", 42), ("fixed", 43), ("broken", 90)] {
        let image = copy_image_to_client(&root, &root.join(dir));
        let result = Command::new(&exe).output_timeout_for_runtime("execute native client");
        assert_eq!(result.status.code(), Some(expected), "{result:?}");
        if dir == "relocated" {
            fs::write(image, b"corrupt").unwrap();
            let corrupted = support::nia_command()
                .args(["emit", "--exe"])
                .arg(&file)
                .args(["-M", &map, "-o"])
                .arg(root.join("corrupt.exe"))
                .output_timeout_in_session("reject mismatched library at link");
            assert!(!corrupted.status.success());
            assert!(String::from_utf8_lossy(&corrupted.stderr).contains("content mismatch"));
        }
    }
}

fn cached_check(root: &Path, index: &Path, hit: bool, success: bool) -> serde_json::Value {
    cached_report(root, index, hit, success).0
}

fn cached_report(
    root: &Path,
    index: &Path,
    hit: bool,
    success: bool,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let output = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!("frames={}", index.display()))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .args([
            "--timings=detail",
            "--timings-format=json",
            "--diagnostics-format=json",
        ])
        .output_timeout_in_session("check interface in another process");
    let log = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), success, "{log}");
    let mut record = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["counters"].is_object())
        .expect("structured timing record");
    let counters = &record["counters"];
    assert_eq!(
        counters["compiler.check_certificate_hits"],
        u64::from(hit),
        "{counters}"
    );
    assert_eq!(
        counters["compiler.check_certificate_misses"],
        u64::from(!hit),
        "{counters}"
    );
    let reports = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("diagnostics").is_some() || value.get("code").is_some())
        .collect();
    (record["counters"].take(), reports)
}

fn signature_hits(counters: &serde_json::Value) -> u64 {
    counters["frontend.signature_item_signatures_reuse_hits"]
        .as_u64()
        .unwrap_or(0)
}

#[test]
fn dependency_function_facts_execute_generic_trait_calls_after_client_edits() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("dependency-trait-execution");
    let provider = root.join("frames.nia");
    fs::write(
        &provider,
        r#"
fun sum[T](x:T,y:T) T where T: Add[T, Output = T] { x + y }
fun increment() i32 {
    static step: i32 = 2;
    step
}
pub fun value(x:i32) i32 { sum[i32](x, increment()) }
"#,
    )
    .unwrap();
    let exe = root.join(format!("app{}", std::env::consts::EXE_SUFFIX));
    for n in [40, 41] {
        fs::write(
            root.join("app.nia"),
            format!(
                r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    process::ExitCode(frames::value({n}))!
}}
"#
            ),
        )
        .unwrap();
        let out = support::nia_command()
            .args(["emit", "--exe"])
            .arg(root.join("app.nia"))
            .arg("-M")
            .arg(format!("frames={}", provider.display()))
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .args(["--timings=detail", "--timings-format=json"])
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("emit client using generic trait calls");
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        let status = Command::new(&exe)
            .output_timeout_for_runtime("run client using generic trait calls")
            .status;
        assert_eq!(status.code(), Some(n + 2));
        if n == 41 {
            let record = log
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .find(|v| v["counters"].is_object())
                .unwrap();
            let counters = &record["counters"];
            for counter in [
                "frontend.function_facts_with_traits",
                "frontend.function_facts_with_instances",
            ] {
                assert!(
                    counters[counter].as_u64().unwrap_or_default() > 0,
                    "missing {counter} in {:?}",
                    counters
                        .as_object()
                        .unwrap()
                        .iter()
                        .filter(|(k, _)| k.starts_with("frontend.function_facts"))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
}

#[test]
fn dependency_function_facts_restore_calls_and_generic_requests() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Compiler);
    let root = nia_test_support::test_dir("dependency-dispatch");
    let provider = root.join("frames.nia");
    let check = |n, success| {
        fs::write(
            root.join("app.nia"),
            format!("using frames; fun main() i32 {{ frames::entry({n}) }}"),
        )
        .unwrap();
        cached_check(&root, &provider, false, success)
    };
    let source = r#"
fun pick[T, N: usize](values: [T; N], i: usize) T { values[i] }
fun helper(x: i32) i32 { x + 1 }
pub fun entry(x: i32) i32 {
    let values: [i32; 2] = [x,helper(x)];
    pick[i32,2](values,1)
}
"#;
    fs::write(&provider, source).unwrap();
    let cold = check(40, true);
    let warm = check(41, true);
    for counter in [
        "frontend.function_facts_with_calls",
        "frontend.function_facts_with_instances",
    ] {
        assert!(
            warm[counter].as_u64().unwrap_or_default() > 0,
            "{counter} missing"
        );
    }
    assert!(
        warm["frontend.function_facts_checked"].as_u64().unwrap()
            < cold["frontend.function_facts_checked"].as_u64().unwrap()
    );
    fs::write(&provider, source.replace("x + 1", "false")).unwrap();
    let check_error = |n| {
        fs::write(
            root.join("app.nia"),
            format!("using frames; fun main() i32 {{ frames::entry({n}) }}"),
        )
        .unwrap();
        cached_report(&root, &provider, false, false)
    };
    let (_, first) = check_error(42);
    let (hits, second) = check_error(43);
    assert!(!first.is_empty());
    assert_eq!(first, second);
    assert!(
        hits["frontend.function_facts_with_diagnostics"]
            .as_u64()
            .unwrap_or_default()
            > 0,
        "{hits}"
    );
}

#[test]
fn dependency_function_facts_rehydrate_symbolic_array_layout() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Compiler);
    let root = nia_test_support::test_dir("dependency-symbolic-layout");
    let provider = root.join("frames.nia");
    fs::write(
        &provider,
        r#"
fun len[N: usize]() usize { N }
fun padded[T]() usize where T: Sized {
    std::builtin::size[[u8; std::builtin::size[T]() + 1]]()
}
fun count[T]() usize where T: Sized { len[std::builtin::size[T]() + 1]() }
pub fun entry() i32 { (padded[i32]() + count[i32]()) as i32 }
"#,
    )
    .unwrap();
    for n in [1, 2] {
        fs::write(
            root.join("app.nia"),
            format!("using frames; fun main() i32 {{ frames::entry() + {n} }}"),
        )
        .unwrap();
        let counters = cached_check(&root, &provider, false, true);
        for key in [
            "frontend.function_facts_const_operations",
            "frontend.function_facts_const_sites",
        ] {
            let restored = counters[key].as_u64().unwrap_or_default();
            assert_eq!(restored > 0, n == 2, "{key} {counters}");
        }
    }
}

#[test]
fn dependency_function_facts_survive_client_edits_and_reject_stale_inputs() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Compiler);
    let root = nia_test_support::test_dir("dependency-function-facts");
    let provider = root.join("frames.nia");
    let entry = root.join("app.nia");
    let check = |n, success| {
        fs::write(
            &entry,
            format!("using frames; fun main() i32 {{ frames::value({n}) }}"),
        )
        .unwrap();
        cached_check(&root, &provider, false, success)
    };
    let hits = |data: &serde_json::Value| {
        data["frontend.function_facts_reuse_hits"]
            .as_u64()
            .unwrap_or(0)
    };
    fs::write(&provider, "pub fun value(x:i32) i32 { let y = x; y }").unwrap();
    let cold = check(1, true);
    assert_eq!(hits(&cold), 0, "{cold}");
    assert!(
        cold["frontend.function_facts_published"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{cold}"
    );
    let edited = check(2, true);
    assert!(hits(&edited) > 0, "{edited}");
    assert!(
        edited["frontend.function_facts_checked"].as_u64().unwrap()
            < cold["frontend.function_facts_checked"].as_u64().unwrap()
    );
    fs::write(&provider, "pub fun value(x:i32) i32 { true }").unwrap();
    let broken = check(3, false);
    assert_eq!(hits(&broken), 0, "{broken}");
    let repeated = check(33, false);
    assert!(
        repeated["frontend.function_facts_with_diagnostics"]
            .as_u64()
            .unwrap_or_default()
            > 0,
        "{repeated}"
    );
    fs::write(&provider, "pub fun value(x:i32) i32 { let y = x; y }").unwrap();
    let recovered = check(4, true);
    assert!(hits(&recovered) > 0, "{recovered}");
    let mut dirs = vec![root.join("cache")];
    let mut damaged = 0;
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "nff") {
                fs::write(path, b"truncated").unwrap();
                damaged += 1;
            }
        }
    }
    assert!(damaged > 0);
    let repaired = check(5, true);
    assert_eq!(hits(&repaired), 0);
    assert!(
        repaired["frontend.function_facts_corrupt"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(hits(&check(6, true)) > 0);
}

#[test]
fn source_dependency_signatures_survive_runtime_edits_but_not_interface_edits() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Compiler);
    let root = nia_test_support::test_dir("source-signature-reuse");
    let provider = root.join("frames.nia");
    let entry = root.join("app.nia");
    fs::write(&provider, "pub fun value() i32 { 42 }").unwrap();
    fs::write(&entry, "using frames; fun main() i32 { frames::value() }").unwrap();
    let first = cached_check(&root, &provider, false, true);
    assert_eq!(signature_hits(&first), 0, "{first}");

    fs::write(
        &entry,
        "using frames; fun main() i32 { frames::value() + 1 }",
    )
    .unwrap();
    let edited = cached_check(&root, &provider, false, true);
    assert!(signature_hits(&edited) > 0, "{edited}");

    fs::write(&provider, "pub fun value() i32 { 40 + 2 }").unwrap();
    let implementation = cached_check(&root, &provider, false, true);
    assert!(signature_hits(&implementation) > 0, "{implementation}");

    fs::write(&provider, "pub fun value() i32 { true }").unwrap();
    let invalid_body = cached_check(&root, &provider, false, false);
    assert!(signature_hits(&invalid_body) > 0, "{invalid_body}");
    fs::write(&provider, "pub fun value() i32 { 42 }").unwrap();
    fs::write(
        &entry,
        "using frames; fun main() i32 { frames::value() + true }",
    )
    .unwrap();
    let invalid = cached_check(&root, &provider, false, false);
    assert!(signature_hits(&invalid) > 0, "{invalid}");

    fs::write(&entry, "using frames; fun main() i32 { frames::value( }").unwrap();
    let broken = cached_check(&root, &provider, false, false);
    assert_eq!(signature_hits(&broken), 0, "{broken}");

    fs::write(
        &entry,
        "using frames; fun main() i32 { frames::value() + 2 }",
    )
    .unwrap();
    fs::write(&provider, "pub fun value() bool { true }").unwrap();
    let changed = cached_check(&root, &provider, false, false);
    assert_eq!(signature_hits(&changed), 0, "{changed}");
    fs::write(&provider, "pub fun value() i32 { 42 }").unwrap();
    cached_check(&root, &provider, false, true);
}

#[test]
fn signature_reuse_tracks_foreign_const_bodies_and_stable_definitions() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Compiler);
    let root = nia_test_support::test_dir("foreign-signature-reuse");
    let provider = root.join("frames.nia");
    let entry = root.join("app.nia");
    let write_provider = |body: &str, constant: u32| {
        fs::write(&provider, format!(
            "fun helper() i32 {{ {body} }} pub struct Frame {{ x: i32 }} pub const fun width() usize {{ {constant} }} pub fun get() Frame {{ Frame {{ x: helper() }} }}"
        )).unwrap();
    };
    let write_client = |body: &str| {
        fs::write(&entry, format!(
            "using frames; fun read(f: frames::Frame) i32 {{ {body} }} fun main() i32 {{ read(frames::get()) }}"
        )).unwrap();
    };
    write_provider("42", 1);
    write_client("f.x");
    let first = cached_check(&root, &provider, false, true);
    assert_eq!(signature_hits(&first), 0, "{first}");
    write_provider("20 + 22", 1);
    let shifted = cached_check(&root, &provider, false, true);
    assert!(signature_hits(&shifted) > 0, "{shifted}");
    write_client("f.x + 1");
    let edited = cached_check(&root, &provider, false, true);
    assert!(signature_hits(&edited) > 0, "{edited}");
    write_provider("20 + 22", 2);
    let changed = cached_check(&root, &provider, false, true);
    assert_eq!(signature_hits(&changed), 0, "{changed}");
}

#[test]
fn check_reuses_only_matching_interfaces_without_installed_images() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("interface-only");
    let index = root.join("frames.nialib");
    let update = |name, ty, delta| {
        publish(&root, name, ty, delta);
        fs::copy(root.join(name).join("interface.nialib"), &index).unwrap();
    };
    fs::write(
        root.join("app.nia"),
        "using frames; fun main() i32 { frames::swap((1i32, 2i32)).0 }",
    )
    .unwrap();
    update("first", "i32", 2);
    cached_check(&root, &index, false, true);
    cached_check(&root, &index, true, true);
    let relocated = root.join("moved").join("different-name.nialib");
    fs::create_dir(root.join("moved")).unwrap();
    fs::rename(&index, &relocated).unwrap();
    cached_check(&root, &relocated, true, true);
    update("replacement", "i32", 3);
    cached_check(&root, &index, true, true);
    fs::write(
        root.join("app.nia"),
        "using frames; fun main() i32 { frames::swap((12i32, 34i32)).1 + 1 }",
    )
    .unwrap();
    let counters = cached_check(&root, &index, false, true);
    assert!(signature_hits(&counters) > 0, "{counters}");
    update("different", "u32", 3);
    cached_check(&root, &index, false, false);
}

fn assert_executable_cache(output: std::process::Output, hit: bool) {
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    let record = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["counters"].is_object())
        .expect("structured timing record");
    assert_eq!(
        record["counters"]["build.standalone_emit_hits"],
        u64::from(hit),
        "{log}"
    );
}

#[test]
fn static_library_supports_interface_only_checks_and_source_free_relinking() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("source-free-static-library");
    publish_with_linkage(&root, "original", "i32", 2, "static");
    let package = root.join("relocated");
    fs::rename(root.join("original"), &package).unwrap();
    let index = package.join("interface.nialib");
    let archive = fs::read_dir(&package)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|ext| ext == "a" || ext == "lib")
        })
        .expect("published static library archive");
    let contents = fs::read(&archive).unwrap();
    fs::remove_file(&archive).unwrap();
    let app = root.join("app.nia");
    fs::write(
        &app,
        r#"
using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if not frames::isCompatible() { return process::ExitCode(1)!; }
    process::ExitCode(frames::swap((3, 40)).0)!
}
"#,
    )
    .unwrap();
    cached_check(&root, &index, false, true);
    cached_check(&root, &index, true, true);

    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let link = || {
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(&app)
            .arg("-M")
            .arg(format!("frames={}", index.display()))
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .arg("-o")
            .arg(&executable)
            .args(["--timings=detail", "--timings-format=json"])
            .output_timeout_in_session("link source-free static library")
    };
    let run =
        || Command::new(&executable).output_timeout_for_runtime("run statically linked client");
    let missing = link();
    assert!(!missing.status.success());
    assert!(!executable.exists());
    fs::write(&archive, b"corrupt").unwrap();
    let corrupt = link();
    assert!(!corrupt.status.success());
    assert!(String::from_utf8_lossy(&corrupt.stderr).contains("content mismatch"));
    fs::write(&archive, contents).unwrap();
    assert_executable_cache(link(), false);
    fs::remove_file(&executable).unwrap();
    assert_executable_cache(link(), true);

    fs::remove_file(&archive).unwrap();
    assert_eq!(run().status.code(), Some(42));
    publish_with_linkage(&root, "updated", "i32", 3, "static");
    for path in [&index, &archive] {
        fs::copy(root.join("updated").join(path.file_name().unwrap()), path).unwrap();
    }
    cached_check(&root, &index, true, true);
    assert_eq!(run().status.code(), Some(42));
    assert_executable_cache(link(), false);
    assert_eq!(run().status.code(), Some(43));
}

#[test]
fn two_static_library_series_can_own_distinct_code_from_the_same_source_path() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("static-library-series");
    publish_with_linkage(&root, "original", "i32", 2, "static");
    publish_series(&root, "alternate", "i32", 3, "static", "alternate");
    let app = root.join("app.nia");
    fs::write(
        &app,
        r#"
using first;
using second;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(first::swap((0, 40)).0 + second::swap((0, 40)).0)!
}
"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&app)
        .arg("-M")
        .arg(format!(
            "first={}",
            root.join("original/interface.nialib").display()
        ))
        .arg("-M")
        .arg(format!(
            "second={}",
            root.join("alternate/interface.nialib").display()
        ))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("link two static library series");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(exe).output_timeout_for_runtime("run both static implementations");
    assert_eq!(run.status.code(), Some(85), "{run:?}");
}

#[test]
fn native_values_round_trip_through_callbacks_and_indirect_returns() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("library-value-abi");
    let source = root.join("ops.nia");
    let selection = root.join("exports.toml");
    let package = root.join("dist");
    fs::write(
        &source,
        r#"
pub struct Point { x: i32, y: i32 }
pub struct Segment { start: Point, end: Point, tag: u8 }
pub fun flip(v: Segment) Segment { Segment { start: v.end, end: v.start, tag: v.tag } }
pub fun apply(f: &fun(i32) i32, value: i32) i32 { f(value) }
pub fun reverse(value: ((i32, i32), [i32; 3 + 1])) ((i32, i32), [i32; 4]) {
    ((value.0.1, value.0.0), value.1)
}
pub fun double(v: u8x32) u8x32 { v + v }
pub fun maybe(v: ?i32) ?i32 { v }
pub fun discard(v: ()) () { _ = v; }
"#,
    )
    .unwrap();
    fs::write(
        &selection,
        r#"publisher="example"
name="ops"
series="stable"
linkage="shared"
exports=["flip","apply","reverse","double","maybe","discard"]
"#,
    )
    .unwrap();
    let publish = support::nia_command()
        .args(["emit", "--obj", "--release"])
        .arg(&source)
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&package)
        .output_timeout_in_session("publish structured native signatures");
    assert!(
        publish.status.success(),
        "{}",
        String::from_utf8_lossy(&publish.stderr)
    );
    fs::remove_file(&source).unwrap();
    fs::remove_file(&selection).unwrap();
    let client = root.join("main.nia");
    fs::write(
        &client,
        r#"
using ops;
struct Point { x: i32, y: i32 }
fun main() i32 {
    let point = Point { x: 1, y: 2 };
    let segment = ops::Segment { start: point, end: point, tag: 0 };
    ops::flip(segment).start.x
}
"#,
    )
    .unwrap();
    let mismatch = support::nia_command()
        .arg("check")
        .arg(&client)
        .arg("-M")
        .arg(format!(
            "ops={}",
            package.join("interface.nialib").display()
        ))
        .output_timeout_in_session("reject a distinct nominal type with identical fields");
    let diagnostic = String::from_utf8_lossy(&mismatch.stderr);
    assert!(
        !mismatch.status.success() && diagnostic.contains("Point"),
        "{diagnostic}"
    );
    fs::write(&client, r#"
using ops;
using std::process;
using std::builtin;
fun increment(n: i32) i32 { n + 1 }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if not ops::isCompatible() { return process::ExitCode(1)!; }
    let start = ops::Point { x: 1, y: 2 };
    let end = ops::Point { x: 3, y: 4 };
    let segment = ops::flip(ops::Segment { start, end, tag: 9 });
    if segment.start.x != 3 or segment.end.y != 2 or segment.tag != 9 { return process::ExitCode(5)!; }
    let pair = ops::reverse(((11, 19), [2, 3, 5, 7]));
    if pair.0.0 != 19 or pair.0.1 != 11 or pair.1[3] != 7 { return process::ExitCode(2)!; }
    if builtin::extract(ops::double(builtin::splat[u8x32](9u8)), 31) != 18 { return process::ExitCode(3)!; }
    let present = match ops::maybe(?41i32) { ?n => n, null => 0, };
    let absent = match ops::maybe(null) { ?n => n, null => 7, };
    if present != 41 or absent != 7 { return process::ExitCode(4)!; }
    ops::discard(());
    process::ExitCode(ops::apply(increment, 41))!
}
"#).unwrap();
    let exe = package.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&client)
        .arg("-M")
        .arg(format!(
            "ops={}",
            package.join("interface.nialib").display()
        ))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("compile client without provider source");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&exe).output_timeout_for_runtime("run native value client");
    assert_eq!(output.status.code(), Some(42), "{output:?}");
}
