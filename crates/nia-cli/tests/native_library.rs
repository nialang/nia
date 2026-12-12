// SPDX-License-Identifier: GPL-3.0-or-later
use nia_test_support::{CommandExt, TestWorkload};
use std::{fs, path::Path, process::Command};

mod support;

fn publish(root: &Path, name: &str, ty: &str, delta: i32) {
    fs::write(
        root.join("provider.nia"),
        format!(
            "pub fun answer() i32 {{ 39 }}\npub fun swap(value: ({ty}, {ty})) ({ty}, {ty}) {{ (value.1 + {delta}, value.0) }}"
        ),
    )
    .unwrap();
    fs::write(
        root.join("exports.toml"),
        r#"publisher="example"
name="frames"
series="stable"
exports=["answer","swap"]
"#,
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(root.join("provider.nia"))
        .arg("--shared")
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
fn publication_rejects_unavailable_or_open_exports_without_installing_files() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-invalid");
    fs::create_dir_all(&root).unwrap();
    let spec = root.join("exports.toml");
    let source = root.join("provider.nia");
    let output = root.join("dist");
    fs::write(
        &spec,
        "publisher='example'\nname='frames'\nseries='stable'\nexports=['read']\n",
    )
    .unwrap();
    for (body, reason) in [
        ("pub fun other() i32 { 0 }", "missing library function"),
        ("fun read() i32 { 1 }", "must be public"),
        ("pub fun read[T](x: T) T { x }", "requires a closed"),
        ("pub fun read(x: &i32) i32 { x.* }", "parameter 1"),
    ] {
        fs::write(&source, body).unwrap();
        let result = support::nia_command()
            .args(["emit", "--obj"])
            .arg(&source)
            .arg("--shared")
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
        let image = fs::read_dir(root.join(dir))
            .unwrap()
            .map(|item| item.unwrap().path())
            .find(|p| {
                matches!(
                    p.extension().and_then(|s| s.to_str()),
                    Some("dll" | "so" | "dylib")
                )
            })
            .unwrap();
        fs::copy(&image, root.join(image.file_name().unwrap())).unwrap();
        let result = Command::new(&exe).output_timeout_in_session("execute native client");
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

fn cached_check(root: &Path, index: &Path, hit: bool, success: bool) {
    let output = support::nia_command()
        .arg("check")
        .arg(root.join("app.nia"))
        .arg("-M")
        .arg(format!("frames={}", index.display()))
        .arg("--cache-dir")
        .arg(root.join("cache"))
        .args(["--timings=detail", "--timings-format=json"])
        .output_timeout_in_session("check interface in another process");
    let log = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), success, "{log}");
    let record = log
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
    update("different", "u32", 3);
    cached_check(&root, &index, false, false);
}
