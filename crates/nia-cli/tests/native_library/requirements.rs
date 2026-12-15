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

fn publish_context_callback(root: &Path, directory: &str, retain_context: bool) {
    let source = root.join(format!("{directory}.nia"));
    let selection = root.join(format!("{directory}.toml"));
    let body = if retain_context {
        "callback(1i32, context)"
    } else {
        "39i32"
    };
    fs::write(
        &source,
        format!(
            "pub fun forward(callback: &extern fun(i32, &mut opaque) i32, context: &mut opaque) i32 {{ {body} }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &selection,
        "publisher='example'\nname='callback_effects'\nseries='stable'\nlinkage='shared'\nexports=['forward']\ntemplates=[]\n",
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
        .output_timeout_in_session("publish callback effect fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(source).unwrap();
    fs::remove_file(selection).unwrap();
}

fn publish_pointer_integer_effect(root: &Path, directory: &str, body: &str) {
    let source = root.join(format!("{directory}.nia"));
    let selection = root.join(format!("{directory}.toml"));
    fs::write(
        &source,
        format!(
            "static mut remembered: usize = 0;\n\
             fun identity(value: usize) usize {{ value }}\n\
             fun remember(value: usize) {{ remembered = value; }}\n\
             pub fun address_effect(address: &mut opaque) usize {{ {body} }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &selection,
        "publisher='example'\nname='pointer_integer_effects'\nseries='stable'\nlinkage='shared'\nexports=['address_effect']\ntemplates=[]\n",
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
        .output_timeout_in_session("publish pointer-integer effect fixture");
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

#[test]
fn executable_requirements_reject_a_new_callback_retention_effect() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-callback-effects");
    publish_context_callback(&root, "old", false);
    publish_context_callback(&root, "new", true);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
extern fun add_to_total(value: i32, context: &mut opaque) i32 {
    let total = context as &mut i32;
    total.* += value;
    total.*
}
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut total: i32 = 0;
    _ = frames::forward(add_to_total, &mut total as &mut opaque);
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let old_index = root.join("old/interface.nialib");
    let new_index = root.join("new/interface.nialib");
    let imported = build_client(&source, &old_index, &executable);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    let sidecar_directory = root.join(format!(
        "{}{}",
        executable.file_name().unwrap().to_string_lossy(),
        ".requirements"
    ));
    let sidecar = fs::read_dir(sidecar_directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "nialibrq")
        })
        .expect("client callback requirements sidecar");
    let requirements = nia_package_metadata::library::ClientRequirements::read(
        &sidecar,
        nia_target::TargetConfig::host().unwrap(),
    )
    .unwrap();
    assert!(
        requirements.exports[0]
            .effects
            .retained_parameters
            .is_empty()
    );

    copy_image_to_client(&root, &root.join("old"));
    let old_output = Command::new(&executable)
        .output_timeout_in_session("run client with old callback provider");
    assert_eq!(old_output.status.code(), Some(0), "{old_output:?}");

    let replacement = build_client(&source, &new_index, &executable);
    let log = String::from_utf8_lossy(&replacement.stderr);
    assert!(!replacement.status.success(), "{log}");
    assert!(
        log.contains("contract changed for required export `forward` (effects)"),
        "replacement adding a retained callback context must be rejected: {log}"
    );
    let still_old = Command::new(&executable)
        .output_timeout_in_session("verify effect rejection preserves executable");
    assert_eq!(still_old.status.code(), Some(0), "{still_old:?}");
}

#[test]
fn executable_requirements_track_pointer_integer_effects_across_helpers() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-pointer-integer-effects");
    publish_pointer_integer_effect(&root, "old", "7usize");
    publish_pointer_integer_effect(
        &root,
        "returns-address",
        "identity(address as usize + 1usize)",
    );
    publish_pointer_integer_effect(
        &root,
        "retains-address",
        "remember(address as usize); 7usize",
    );

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut context: i32 = 0;
    _ = frames::address_effect(&mut context as &mut opaque);
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let imported = build_client(&source, &root.join("old/interface.nialib"), &executable);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    let sidecar_directory = root.join(format!(
        "{}{}",
        executable.file_name().unwrap().to_string_lossy(),
        ".requirements"
    ));
    let sidecar = fs::read_dir(sidecar_directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "nialibrq")
        })
        .expect("client pointer requirements sidecar");
    let requirements = nia_package_metadata::library::ClientRequirements::read(
        &sidecar,
        nia_target::TargetConfig::host().unwrap(),
    )
    .unwrap();
    assert!(
        requirements.exports[0]
            .effects
            .returned_value_parameters
            .is_empty()
    );
    assert!(
        requirements.exports[0]
            .effects
            .retained_parameters
            .is_empty()
    );

    copy_image_to_client(&root, &root.join("old"));
    let old_output = Command::new(&executable)
        .output_timeout_in_session("run client with old pointer-integer provider");
    assert_eq!(old_output.status.code(), Some(0), "{old_output:?}");

    for (directory, effect) in [
        ("returns-address", "returning pointer-derived integer bits"),
        ("retains-address", "retaining pointer-derived integer bits"),
    ] {
        let replacement = build_client(
            &source,
            &root.join(directory).join("interface.nialib"),
            &executable,
        );
        let log = String::from_utf8_lossy(&replacement.stderr);
        assert!(!replacement.status.success(), "{log}");
        assert!(
            log.contains("contract changed for required export `address_effect` (effects)"),
            "{effect} through a helper must make replacement incompatible: {log}"
        );
    }
    let still_old = Command::new(&executable).output_timeout_in_session(
        "verify rejected pointer-integer replacements preserve executable",
    );
    assert_eq!(still_old.status.code(), Some(0), "{still_old:?}");
}
