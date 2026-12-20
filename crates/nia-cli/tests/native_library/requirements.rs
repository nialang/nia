// SPDX-License-Identifier: GPL-3.0-or-later
use super::{copy_image_to_client, support};
use nia_test_support::{CommandExt, TestWorkload};
use std::{fs, path::Path, process::Command};

pub(super) fn publish(root: &Path, directory: &str, answer_type: &str, unused_type: &str) {
    publish_release(root, directory, answer_type, unused_type, "39", false);
}

pub(super) fn publish_release(
    root: &Path,
    directory: &str,
    answer_type: &str,
    unused_type: &str,
    answer_value: &str,
    publish_added_export: bool,
) {
    let source = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let added_export = if publish_added_export {
        "pub fun added() i32 { 5 }\n"
    } else {
        ""
    };
    let exports = if publish_added_export {
        "['answer','unused','added']"
    } else {
        "['answer','unused']"
    };
    fs::write(
        &source,
        format!(
            "pub fun answer() {answer_type} {{ {answer_value} }}\npub fun unused() {unused_type} {{ 7 }}\npub fun echo[T](value: T) T {{ value }}\n{added_export}"
        ),
    )
    .unwrap();
    fs::write(
        &selection,
        format!("publisher='example'\nname='requirements'\nseries='stable'\nlinkage='shared'\nexports={exports}\ntemplates=['echo']\n"),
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

#[test]
fn stack_probe_service_guards_the_existing_client_before_relinking() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("probe-replacement");
    let publish = |linkage: &str, value: i32| {
        let dir = root.join(linkage);
        fs::create_dir(&dir).unwrap();
        super::shared::publish_for(
            &dir,
            "frames",
            &format!("pub fun answer() i32 {{ {value} }}"),
            None,
            linkage,
            None,
        )
    };
    let archive = publish("static", 41);
    let shared = publish("shared", 42);
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer())!
}"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = |dir: &Path| build_client(&source, &dir.join("interface.nialib"), &executable);
    let original = build(&archive);
    assert!(original.status.success(), "{original:?}");
    let mut directory = executable.as_os_str().to_owned();
    directory.push(".requirements");
    let sidecar = std::path::PathBuf::from(directory)
        .join(format!("{}.nialibrq", blake3::hash(b"frames").to_hex()));
    let saved = fs::read(&sidecar).unwrap();
    let before = fs::read(&executable).unwrap();
    let changed = build(&shared);
    if cfg!(windows) {
        let message = String::from_utf8_lossy(&changed.stderr);
        assert!(
            !changed.status.success()
                && message.contains("stack probe")
                && message.contains("final_link_chkstk")
                && message.contains("image_chkstk"),
            "{changed:?}"
        );
        assert_eq!(fs::read(&executable).unwrap(), before);
        assert_eq!(fs::read(&sidecar).unwrap(), saved);
    } else {
        assert!(changed.status.success(), "{changed:?}");
        copy_image_to_client(&root, &shared);
    }
    let result = Command::new(executable)
        .output_timeout_for_runtime("run client after probe ownership check");
    assert_eq!(
        result.status.code(),
        Some(if cfg!(windows) { 41 } else { 42 }),
        "{result:?}"
    );
}

#[test]
fn plugin_load_records_all_queried_exports_but_a_state_probe_records_none() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-query-requirements");
    publish(&root, "first", "i32", "i32");
    publish(&root, "changed", "i32", "u32");
    let source = root.join("client.nia");
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = |release: &str| {
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(&source)
            .arg("--plugin")
            .arg(format!(
                "frames={}",
                root.join(release).join("interface.nialib").display()
            ))
            .arg("-o")
            .arg(&executable)
            .output_timeout_in_session("check persisted plugin query requirements")
    };
    let write_client = |body: &str| {
        fs::write(
            &source,
            format!(
                r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    {body}
    process::ExitCode(0)!
}}"#
            ),
        )
        .unwrap();
    };
    write_client("if frames::isCompatible() { return process::ExitCode(1)!; }");
    for release in ["first", "changed"] {
        let probe = build(release);
        assert!(probe.status.success(), "{probe:?}");
    }
    write_client(
        r#"match frames::load(b"/test") { !_ => {}, _ => return process::ExitCode(2)!, }"#,
    );
    let loaded = build("first");
    assert!(loaded.status.success(), "{loaded:?}");
    let changed = build("changed");
    let error = String::from_utf8_lossy(&changed.stderr);
    assert!(
        !changed.status.success()
            && error.contains("unused")
            && error.contains("existing client requirements"),
        "{changed:?}"
    );
}

#[test]
fn linked_compatibility_probe_requires_the_whole_query() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("compatibility-probe");
    publish(&root, "first", "i32", "i32");
    publish(&root, "changed", "i32", "u32");
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if frames::isCompatible() { return process::ExitCode(42)!; }
    process::ExitCode(1)!
}"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let first = build_client(&source, &root.join("first/interface.nialib"), &executable);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let changed = build_client(&source, &root.join("changed/interface.nialib"), &executable);
    let error = String::from_utf8_lossy(&changed.stderr);
    assert!(
        !changed.status.success()
            && error.contains("unused")
            && error.contains("existing client requirements"),
        "{changed:?}"
    );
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

    let prior = fs::read(&sidecar).unwrap();
    let original = blake3::hash(&fs::read(&executable).unwrap());
    // A valid envelope cannot vouch for the physical contract inside it.
    // Corrupt one side at a time and leave the previous output intact.
    for (path, table) in [(&first_index, "interface"), (&sidecar, "requirements")] {
        let saved = fs::read(path).unwrap();
        let mut payload: toml::Value =
            toml::from_str(str::from_utf8(&saved[40..]).unwrap()).unwrap();
        let mutate = |payload: &mut toml::Value, field: &str| {
            let contents = if table == "interface" {
                &mut payload["record"]["interface"]
            } else {
                &mut payload["record"]
            };
            let export = &mut contents["exports"][0];
            assert_eq!(export["name"].as_str(), Some("answer"));
            let layout = export["result"]["layout"][0].as_table_mut().unwrap();
            assert_eq!(layout["size"].as_integer(), Some(4));
            layout.insert(field.into(), 8.into());
        };
        let reject = |body: &str, expected: &[&str]| {
            let mut forged = saved[..8].to_vec();
            forged.extend(blake3::hash(body.as_bytes()).as_bytes());
            forged.extend(body.as_bytes());
            fs::write(path, &forged).unwrap();
            let rejected = build_client(&source, &first_index, &executable);
            let log = String::from_utf8_lossy(&rejected.stderr);
            assert!(!rejected.status.success(), "{table} was accepted");
            assert!(log.len() < 4096, "{table} emitted {} bytes", log.len());
            assert!(!log.contains("unrelated-provider-text"), "{table}: {log}");
            for detail in expected {
                assert!(log.contains(detail), "{table}: {log}");
            }
            assert_eq!(blake3::hash(&fs::read(&executable).unwrap()), original);
            assert_eq!(fs::read(path).unwrap(), forged);
            fs::write(path, &saved).unwrap();
            assert_eq!(fs::read(&sidecar).unwrap(), prior);
        };
        let mut wrong_size = payload.clone();
        mutate(&mut wrong_size, "size");
        reject(
            &toml::to_string(&wrong_size).unwrap(),
            &["physical layout", "answer", "result"],
        );

        let label = if table == "interface" {
            "library index"
        } else {
            "library requirements"
        };
        mutate(&mut payload, "unknown_layout_field");
        let mut body = format!("record = {} # unrelated-provider-text", payload["record"]);
        body.push_str(&".".repeat(256 * 1024 - body.len()));
        reject(
            &body,
            &[
                label,
                "payload byte",
                "unknown field `unknown_layout_field`",
                "result.layout",
            ],
        );
    }
    let oversized = 256 * 1024 + 41;
    fs::OpenOptions::new()
        .write(true)
        .open(&sidecar)
        .unwrap()
        .set_len(oversized)
        .unwrap();
    let rejected = build_client(&source, &first_index, &executable);
    let log = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && log.contains("size limit") && log.contains("frames"),
        "{rejected:?}"
    );
    assert_eq!(fs::metadata(&sidecar).unwrap().len(), oversized);
    assert_eq!(blake3::hash(&fs::read(&executable).unwrap()), original);
    fs::write(&sidecar, prior).unwrap();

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
        .output_timeout_for_runtime("verify rejected replacement leaves executable intact");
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
fn independent_projects_exchange_persisted_requirements_across_library_releases() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-independent-upgrade");
    let old_provider_project = root.join("provider-v1");
    let new_provider_project = root.join("provider-v2");
    let client_project = root.join("client");
    fs::create_dir_all(&old_provider_project).unwrap();
    fs::create_dir_all(&new_provider_project).unwrap();
    fs::create_dir_all(&client_project).unwrap();

    publish_release(&old_provider_project, "release", "i32", "i32", "39", false);
    publish_release(&new_provider_project, "release", "i32", "u32", "42", true);

    let source = client_project.join("main.nia");
    let executable = client_project.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer() as i32)!
}
"#,
    )
    .unwrap();

    let old_index = old_provider_project.join("release/interface.nialib");
    let old_client = build_client(&source, &old_index, &executable);
    assert!(
        old_client.status.success(),
        "{}",
        String::from_utf8_lossy(&old_client.stderr)
    );
    let sidecar_directory = client_project.join(format!(
        "{}{}",
        executable.file_name().unwrap().to_string_lossy(),
        ".requirements"
    ));
    let sidecar = fs::read_dir(&sidecar_directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "nialibrq")
        })
        .expect("old client requirements sidecar");
    let old_requirements = nia_package_metadata::library::ClientRequirements::read(
        &sidecar,
        nia_target::TargetConfig::host().unwrap(),
    )
    .unwrap();
    assert_eq!(
        old_requirements
            .exports
            .iter()
            .map(|export| export.name.as_str())
            .collect::<Vec<_>>(),
        ["answer"]
    );

    copy_image_to_client(&client_project, &old_provider_project.join("release"));
    let old_result = Command::new(&executable)
        .output_timeout_for_runtime("run client against independent v1 provider");
    assert_eq!(old_result.status.code(), Some(39), "{old_result:?}");

    let new_index = new_provider_project.join("release/interface.nialib");
    copy_image_to_client(&client_project, &new_provider_project.join("release"));
    let unrecompiled_result = Command::new(&executable)
        .output_timeout_for_runtime("run old client against independent v2 provider");
    assert_eq!(
        unrecompiled_result.status.code(),
        Some(42),
        "the v2 image must serve an old executable before the client is rebuilt"
    );

    let compatible_upgrade = build_client(&source, &new_index, &executable);
    assert!(
        compatible_upgrade.status.success(),
        "a v2 provider may add unused exports while preserving the v1 root: {}",
        String::from_utf8_lossy(&compatible_upgrade.stderr)
    );

    fs::write(
        &source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode((frames::answer() + frames::added()) as i32)!
}
"#,
    )
    .unwrap();
    let client_v2 = build_client(&source, &new_index, &executable);
    assert!(
        client_v2.status.success(),
        "{}",
        String::from_utf8_lossy(&client_v2.stderr)
    );
    let new_requirements = nia_package_metadata::library::ClientRequirements::read(
        &sidecar,
        nia_target::TargetConfig::host().unwrap(),
    )
    .unwrap();
    assert_eq!(
        new_requirements
            .exports
            .iter()
            .map(|export| export.name.as_str())
            .collect::<Vec<_>>(),
        ["added", "answer"]
    );
    let new_client_result =
        Command::new(&executable).output_timeout_for_runtime("run v2 client against v2 provider");
    assert_eq!(
        new_client_result.status.code(),
        Some(47),
        "{new_client_result:?}"
    );

    fs::write(
        &source,
        r#"using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let rejected_downgrade = build_client(&source, &old_index, &executable);
    let log = String::from_utf8_lossy(&rejected_downgrade.stderr);
    assert!(!rejected_downgrade.status.success(), "{log}");
    assert!(
        log.contains("missing required export `added`"),
        "the persisted v2 requirements must reject v1 after source edits remove every call: {log}"
    );
    let preserved_v2_client = Command::new(&executable)
        .output_timeout_for_runtime("verify rejected downgrade preserves v2 executable");
    assert_eq!(
        preserved_v2_client.status.code(),
        Some(47),
        "{preserved_v2_client:?}"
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
        .output_timeout_for_runtime("run client with old callback provider");
    assert_eq!(old_output.status.code(), Some(0), "{old_output:?}");

    let replacement = build_client(&source, &new_index, &executable);
    let log = String::from_utf8_lossy(&replacement.stderr);
    assert!(!replacement.status.success(), "{log}");
    assert!(
        log.contains("contract changed for required export `forward` (effects)"),
        "replacement adding a retained callback context must be rejected: {log}"
    );
    let still_old = Command::new(&executable)
        .output_timeout_for_runtime("verify effect rejection preserves executable");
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
        .output_timeout_for_runtime("run client with old pointer-integer provider");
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
    let still_old = Command::new(&executable).output_timeout_for_runtime(
        "verify rejected pointer-integer replacements preserve executable",
    );
    assert_eq!(still_old.status.code(), Some(0), "{still_old:?}");
}
