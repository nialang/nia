// SPDX-License-Identifier: GPL-3.0-or-later
use super::{PublishedIndex, shared_image, support};
use nia_test_support::{CommandExt, TestWorkload, acquire_test_resources, test_dir};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn publish(root: &Path, name: &str, source: &str, dependency: Option<&Path>) -> PathBuf {
    publish_for(root, name, source, dependency, "shared", None)
}

pub(super) fn publish_for(
    root: &Path,
    name: &str,
    source: &str,
    dependency: Option<&Path>,
    linkage: &str,
    target: Option<&str>,
) -> PathBuf {
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let package = root.join(name);
    fs::write(&provider, source).unwrap();
    let manifest = format!(
        "publisher='example'\nname='{name}'\nseries='stable'\nlinkage='{linkage}'\nexports=['answer']\n"
    );
    fs::write(&selection, manifest).unwrap();
    let mut command = support::nia_command();
    command.args(["emit", "--obj"]).arg(&provider);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    if let Some(package) = dependency {
        command.arg("-M").arg(format!(
            "{}={}",
            package.file_name().unwrap().to_str().unwrap(),
            package.join("interface.nialib").display()
        ));
    }
    let result = command
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&package)
        .arg("--release")
        .output_timeout_in_session("publish shared dependency chain");
    assert!(
        result.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::remove_file(provider).unwrap();
    fs::remove_file(selection).unwrap();
    package
}

#[cfg(any(all(windows, target_arch = "x86_64"), target_os = "linux"))]
fn imports(path: &Path) -> String {
    let result = Command::new(if cfg!(windows) {
        "llvm-readobj"
    } else {
        "readelf"
    })
    .arg(if cfg!(windows) {
        "--coff-imports"
    } else {
        "--dynamic"
    })
    .arg(path)
    .output_timeout_in_session("inspect direct image dependencies");
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
#[cfg(target_os = "linux")]
fn unused_shared_mapping_does_not_create_a_runtime_dependency() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("shared-unused");
    let leaf = publish(&root, "leaf", "pub fun answer() i32 { 40 }", None);
    let wrapper = publish(&root, "wrapper", "pub fun answer() i32 { 42 }", Some(&leaf));
    let table = imports(&shared_image(&wrapper));
    assert!(
        !table.contains("NEEDED") && !table.contains("$ORIGIN"),
        "{table}"
    );
}

#[test]
fn shared_closure_rejects_conflicting_distributions_and_indirect_self_imports() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("shared-identity");
    let leaf = publish(&root, "leaf", "pub fun answer() i32 { 40 }", None);
    let wrapper = publish(
        &root,
        "wrapper",
        "using leaf; pub fun answer() i32 { leaf::answer() + 2 }",
        Some(&leaf),
    );
    fs::remove_dir_all(leaf).unwrap();
    let other = publish(&root, "leaf", "pub fun answer() i32 { 50 }", None);
    let source = root.join("client.nia");
    fs::write(
        &source,
        "using wrapper; pub fun answer() i32 { wrapper::answer() }",
    )
    .unwrap();
    let mapping = format!("wrapper={}", wrapper.join("interface.nialib").display());
    let conflict = support::nia_command()
        .arg("check")
        .arg(&source)
        .args(["-M", &mapping, "-M"])
        .arg(format!(
            "second={}",
            other.join("interface.nialib").display()
        ))
        .output_timeout_in_session("reject conflicting shared distributions");
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        !conflict.status.success()
            && error.contains("conflicting native library")
            && error.contains("second")
            && error.contains("wrapper -> leaf"),
        "{error}"
    );

    let selection = root.join("exports.toml");
    fs::write(
        &selection,
        "publisher='example'\nname='leaf'\nseries='stable'\nlinkage='shared'\nexports=['answer']\n",
    )
    .unwrap();
    let output = root.join("cycle");
    let cycle = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&source)
        .args(["-M", &mapping, "--publish-library"])
        .arg(selection)
        .arg("--out-dir")
        .arg(&output)
        .arg("--release")
        .output_timeout_in_session("reject a shared provider depending on its own identity");
    let error = String::from_utf8_lossy(&cycle.stderr);
    assert!(
        !cycle.status.success()
            && error.contains("cannot depend on its own identity")
            && !output.exists(),
        "{error}"
    );
}

#[test]
fn relocated_shared_client_loads_bundled_dependency_beside_provider() {
    relocated_client(false);
}

#[test]
fn shared_provider_resolves_archive_calls_to_a_bundled_image() {
    relocated_client(true);
}

fn relocated_client(via_archive: bool) {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("shared-chain");
    let leaf = publish(&root, "leaf", "pub fun answer() i32 { 40 }", None);
    let leaf_id = PublishedIndex::read(&leaf.join("interface.nialib")).identity();
    let dist = root.join("moved package");
    let mut bundled = dist.join("dependencies");
    let wrapper = if via_archive {
        let bridge = publish_for(
            &root,
            "bridge",
            "using leaf; pub fun answer() i32 { if leaf::isCompatible() { return 41; } 0 }",
            Some(&leaf),
            "static",
            None,
        );
        let bridge_id = PublishedIndex::read(&bridge.join("interface.nialib")).identity();
        bundled = bundled
            .join(blake3::hash(bridge_id.as_bytes()).to_hex().as_str())
            .join("dependencies");
        fs::remove_dir_all(&leaf).unwrap();
        let wrapper = publish(
            &root,
            "wrapper",
            "using bridge; pub fun answer() i32 { bridge::answer() + 1 }",
            Some(&bridge),
        );
        fs::remove_dir_all(bridge).unwrap();
        wrapper
    } else {
        let wrapper = publish(
            &root,
            "wrapper",
            "using leaf; pub fun answer() i32 { leaf::answer() + 2 }",
            Some(&leaf),
        );
        fs::remove_dir_all(leaf).unwrap();
        wrapper
    };
    fs::rename(wrapper, &dist).unwrap();
    let image = shared_image(&bundled.join(blake3::hash(leaf_id.as_bytes()).to_hex().as_str()));
    let client = root.join("client.nia");
    fs::write(
        &client,
        r#"using wrapper;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(wrapper::answer())!
}"#,
    )
    .unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let exe = bin.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = || {
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(&client)
            .arg("-M")
            .arg(format!(
                "wrapper={}",
                dist.join("interface.nialib").display()
            ))
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("link relocated shared client")
    };

    let original = fs::read(&image).unwrap();
    fs::remove_file(&image).unwrap();
    let missing = build();
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing.status.success() && error.contains(image.file_name().unwrap().to_str().unwrap()),
        "{error}"
    );
    assert!(!exe.exists());
    fs::write(&image, b"wrong image").unwrap();
    let corrupt = build();
    let error = String::from_utf8_lossy(&corrupt.stderr);
    assert!(
        !corrupt.status.success()
            && error.contains("library content mismatch")
            && error.contains(&leaf_id),
        "{error}"
    );
    assert!(!exe.exists());
    fs::write(&image, original).unwrap();
    let result = build();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    #[cfg(any(all(windows, target_arch = "x86_64"), target_os = "linux"))]
    {
        let wrapper = shared_image(&dist);
        let wrapper_name = wrapper.file_name().unwrap().to_str().unwrap();
        let leaf_name = image.file_name().unwrap().to_str().unwrap();
        let client_imports = imports(&exe);
        assert!(
            client_imports.contains(wrapper_name) && !client_imports.contains(leaf_name),
            "{client_imports}"
        );
        let wrapper_imports = imports(&wrapper);
        assert!(wrapper_imports.contains(leaf_name), "{wrapper_imports}");
        if cfg!(target_os = "linux") {
            assert!(wrapper_imports.contains("[$ORIGIN]"), "{wrapper_imports}");
        }
    }
    for path in [shared_image(&dist), image] {
        fs::copy(&path, bin.join(path.file_name().unwrap())).unwrap();
    }
    fs::remove_dir_all(dist).unwrap();
    let moved = root.join("installed");
    fs::rename(bin, &moved).unwrap();
    let result = Command::new(moved.join(exe.file_name().unwrap()))
        .current_dir(&*root)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .output_timeout_for_runtime("run relocated shared client");
    assert_eq!(result.status.code(), Some(42), "{result:?}");
}

fn install_plugin(original: &Path, path: &Path, dependency: Option<&Path>) -> PathBuf {
    fs::create_dir(path).unwrap();
    let plugin = path.join(original.file_name().unwrap());
    fs::copy(original, &plugin).unwrap();
    if let Some(dep) = dependency {
        let image = shared_image(dep);
        fs::copy(&image, path.join(image.file_name().unwrap())).unwrap();
    }
    plugin
}

#[test]
fn plugin_checks_its_deployed_dependency_before_publishing_slots() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("plugin-deployment");
    super::requirements::publish(&root, "leaf", "i32", "i32");
    let leaf = root.join("leaf");
    let wrapper = publish(
        &root,
        "wrapper",
        "using leaf; pub fun answer() i32 { leaf::answer() + 3 }",
        Some(&leaf),
    );
    let index = root.join("plugin.nialib");
    fs::rename(wrapper.join("interface.nialib"), &index).unwrap();
    let original = shared_image(&wrapper);
    let leaf_index = root.join("leaf.nialib");
    fs::rename(leaf.join("interface.nialib"), &leaf_index).unwrap();
    let missing = install_plugin(&original, &root.join("missing"), None);
    fs::remove_dir_all(&leaf).unwrap();
    // The wrapper queried only answer. Changing the other export is safe.
    super::requirements::publish(&root, "leaf", "i32", "u32");
    let valid = install_plugin(&original, &root.join("complete distribution"), Some(&leaf));
    fs::remove_dir_all(&leaf).unwrap();
    super::requirements::publish(&root, "leaf", "u32", "i32");
    let incompatible = install_plugin(&original, &root.join("incompatible"), Some(&leaf));
    fs::remove_dir_all(leaf).unwrap();
    fs::remove_dir_all(wrapper).unwrap();

    // Neither release has a cycle by itself. Combining the newer wrapper
    // with a leaf compiled against the older wrapper creates one at load.
    let old = publish(&root, "wrapper", "pub fun answer() i32 { 40 }", None);
    let recursive = publish(
        &root,
        "requirements",
        "using wrapper; pub fun answer() i32 { wrapper::answer() }",
        Some(&old),
    );
    let cycle = install_plugin(&missing, &root.join("cycle"), Some(&recursive));
    fs::remove_dir_all(recursive).unwrap();
    fs::remove_dir_all(old).unwrap();

    let source = root.join("client.nia");
    fs::write(&source, r#"using frames;
using leaf;
using std::plugin::LoadError;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    let missing = match init.args().get(1) { ?value => value, null => return process::ExitCode(1)!, };
    let wrong = match init.args().get(2) { ?value => value, null => return process::ExitCode(2)!, };
    let valid = match init.args().get(3) { ?value => value, null => return process::ExitCode(3)!, };
    match frames::load(missing.bytes()) {
        LoadError::OpenFailed! => {},
        _ => return process::ExitCode(4)!,
    }
    if frames::isCompatible() { return process::ExitCode(5)!; }
    match frames::load(wrong.bytes()) {
        LoadError::Incompatible! => {},
        !_ => return process::ExitCode(6)!,
        _ => return process::ExitCode(7)!,
    }
    if frames::isCompatible() { return process::ExitCode(8)!; }
    match leaf::load(valid.bytes()) {
        LoadError::MissingQuery! => {},
        _ => return process::ExitCode(11)!,
    }
    if leaf::isCompatible() { return process::ExitCode(12)!; }
    match frames::load(valid.bytes()) {
        !_ => {},
        _ => return process::ExitCode(9)!,
    }
    if not frames::isCompatible() { return process::ExitCode(10)!; }
    process::ExitCode(frames::answer())!
}"#).unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let result = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .arg("--plugin")
        .arg(format!("frames={}", index.display()))
        .arg("--plugin")
        .arg(format!("leaf={}", leaf_index.display()))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("link an index-only plugin client");
    assert!(result.status.success(), "{result:?}");
    let cwd = root.join("elsewhere");
    fs::create_dir(&cwd).unwrap();
    for wrong in [incompatible, cycle] {
        let run = Command::new(&exe)
            .current_dir(&cwd)
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("DYLD_LIBRARY_PATH")
            .arg(&missing)
            .arg(&wrong)
            .arg(&valid)
            .output_timeout_for_runtime("reject incomplete plugin deployments and retry");
        assert_eq!(run.status.code(), Some(42), "{}: {run:?}", wrong.display());
    }
}
