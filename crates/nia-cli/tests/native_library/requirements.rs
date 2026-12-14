// SPDX-License-Identifier: GPL-3.0-or-later
use super::support;
use nia_test_support::{CommandExt, TestWorkload};
use std::{fs, path::Path, process::Command};

fn publish(root: &Path, directory: &str, answer_type: &str, unused_type: &str) {
    let source = root.join("provider.nia");
    let selection = root.join("exports.toml");
    fs::write(
        &source,
        format!(
            "pub fun answer() {answer_type} {{ 39 }}\npub fun unused() {unused_type} {{ 7 }}\npub fun echo[T](value: T) T {{ value }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &selection,
        "publisher='example'\nname='requirements'\nseries='stable'\nlinkage='shared'\nexports=['answer','unused']\ntemplates=['echo']\n",
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&source)
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(root.join(directory))
        .arg("--release")
        .output_timeout_in_session("publish client-requirements fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(source).unwrap();
    fs::remove_file(selection).unwrap();
}

fn build_client(source: &Path, index: &Path, executable: &Path) -> std::process::Output {
    support::nia_command()
        .args(["emit", "--exe"])
        .arg(source)
        .arg("-M")
        .arg(format!("frames={}", index.display()))
        .arg("-o")
        .arg(executable)
        .output_timeout_in_session("build executable with native library requirements")
}

fn copy_image_to_client(root: &Path, library_directory: &Path) {
    let image = fs::read_dir(library_directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == std::env::consts::DLL_EXTENSION)
        })
        .expect("published shared library image");
    fs::copy(&image, root.join(image.file_name().unwrap())).unwrap();
}

#[test]
fn executable_requirements_track_used_exports_and_gate_replacement() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-requirements");
    publish(&root, "first", "i32", "i32");
    publish(&root, "unrelated-change", "i32", "u32");
    publish(&root, "changed-root", "u32", "i32");

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer() as i32 + frames::echo[i32](0i32))!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let first_index = root.join("first/interface.nialib");
    let built = build_client(&source, &first_index, &executable);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    let mut sidecar_directory = executable.as_os_str().to_owned();
    sidecar_directory.push(".requirements");
    let sidecar = fs::read_dir(std::path::PathBuf::from(sidecar_directory))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "nialibrq")
        })
        .expect("client requirements sidecar");
    let requirements = nia_package_metadata::library::ClientRequirements::read(
        &sidecar,
        nia_target::TargetConfig::host().unwrap(),
    )
    .unwrap();
    assert_eq!(
        requirements
            .exports
            .iter()
            .map(|export| export.name.as_str())
            .collect::<Vec<_>>(),
        ["answer"]
    );

    let unrelated = build_client(
        &source,
        &root.join("unrelated-change/interface.nialib"),
        &executable,
    );
    assert!(
        unrelated.status.success(),
        "changing an unused export must remain compatible: {}",
        String::from_utf8_lossy(&unrelated.stderr)
    );
    copy_image_to_client(&root, &root.join("unrelated-change"));

    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();

    let changed = build_client(
        &source,
        &root.join("changed-root/interface.nialib"),
        &executable,
    );
    let log = String::from_utf8_lossy(&changed.stderr);
    assert!(!changed.status.success(), "{log}");
    assert!(
        log.contains("contract changed for required export `answer`"),
        "replacement should be rejected by the previous executable's contract even though the new source has no calls: {log}"
    );
    let still_old = Command::new(&executable)
        .output_timeout_in_session("verify rejected replacement leaves executable intact");
    assert_eq!(still_old.status.code(), Some(39), "{still_old:?}");

    let rebuilt_without_library_calls = build_client(
        &source,
        &root.join("unrelated-change/interface.nialib"),
        &executable,
    );
    assert!(
        rebuilt_without_library_calls.status.success(),
        "{}",
        String::from_utf8_lossy(&rebuilt_without_library_calls.stderr)
    );
    assert!(
        !sidecar.exists(),
        "successful rebuild must retire stale roots"
    );

    let replacement_without_library_calls = build_client(
        &source,
        &root.join("changed-root/interface.nialib"),
        &executable,
    );
    assert!(
        replacement_without_library_calls.status.success(),
        "an executable with no native roots has no old ABI obligation: {}",
        String::from_utf8_lossy(&replacement_without_library_calls.stderr)
    );
}
