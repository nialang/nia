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
