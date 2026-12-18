// SPDX-License-Identifier: GPL-3.0-or-later
//! `std::package::currentPackage()`: compile-time package identity from nia.toml.

use std::{fs, process::Command};

use crate::support;

use nia_test_support::{CommandExt, TestWorkload, test_dir};

/// Creates a minimal package directory containing a `nia.toml` with the
/// given namespace, name, and version, and a `main.nia` that calls
/// `currentPackage()` through both public paths and prints the results.
fn write_package(root: &std::path::Path, namespace: &str, name: &str, version: &str) {
    let toml = format!(
        "[package]\nnamespace = \"{namespace}\"\nname = \"{name}\"\nversion = \"{version}\"\n\n[[executable]]\nname = \"{name}\"\npath = \"src/main.nia\"\n"
    );
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(root.join("nia.toml"), toml).expect("write nia.toml");

    let source = r#"using std::builtin;
using std::fmt::template;
using std::io;
using std::package;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    const pkg: package::Package = builtin::currentPackage();
    let mut buffer: [u8; 128] = [0; 128];
    let mut stdout = io::FileWriter::stdout(buffer);
    stdout.print("{}:{}@{}\n", [pkg.namespace(), pkg.name(), pkg.version()]).?;
    stdout.print("{}\n", [package::currentPackage()]).?;
    stdout.flush().?;
    !()
}
"#;
    fs::write(root.join("src/main.nia"), source).expect("write main.nia");
}

/// Builds the package, runs the executable, and asserts the program printed
/// its `nia.toml` identity as `namespace:name@version`.
fn assert_identity(root: &std::path::Path, exe_name: &str, expected: &str) {
    build_and_check_identity(support::nia_command(), root, exe_name, expected);
}

fn build_and_check_identity(
    mut command: Command,
    root: &std::path::Path,
    exe_name: &str,
    expected: &str,
) {
    let build_out = command
        .args(["build", "--root"])
        .arg(root)
        .output_timeout_for_build("build currentPackage test");
    assert!(
        build_out.status.success(),
        "build failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );

    let exe = root.join("build").join("out").join(exe_name);
    let run = Command::new(&exe)
        .output()
        .expect("run currentPackage executable");
    assert!(
        run.status.success(),
        "currentPackage executable exited {:?}\nstdout: {}\nstderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        expected,
        "printed identity differs from nia.toml"
    );
}

#[test]
#[ignore = "rebuilds and runs a package in multiple fresh directories"]
fn shared_products_stabilize_across_fresh_package_roots() {
    use std::collections::{BTreeMap, BTreeSet};

    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let shared = test_dir("shared_products");
    let exe = format!("mypkg{}", std::env::consts::EXE_SUFFIX);
    let mut seen = BTreeSet::new();
    let mut previous = BTreeMap::new();
    for version in ["1.2.3", "1.2.3", "1.2.4", "1.2.3", "1.2.4", "1.2.3"] {
        let root = test_dir("fresh_package");
        write_package(&root, "nia", "mypkg", version);
        let mut command = support::nia_command();
        command.env(nia_build::TEST_SHARED_ARTIFACT_CACHE_ENV, &shared);
        let expected = format!("nia:mypkg@{version}\n").repeat(2);
        build_and_check_identity(command, &root, &exe, &expected);
        assert!(root.join("build/cache/artifacts/frontend").is_dir());
        assert!(!shared.join("artifacts/frontend").exists());
        let path = root.to_path_buf();
        drop(root);
        assert!(!path.try_exists().unwrap());

        let mut entries = BTreeMap::new();
        let mut pending = vec![shared.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                assert!(!nia_compat::is_link_or_reparse_point(&metadata));
                if metadata.is_dir() {
                    pending.push(entry.path());
                }
                entries.insert(entry.path(), metadata.is_file().then_some(metadata.len()));
            }
        }
        let bytes = entries.values().flatten().sum::<u64>();
        assert!(bytes > 0);
        eprintln!("{version} shared entries={} bytes={bytes}", entries.len());
        // First sight of a package identity can add products. Replaying
        // either identity in a fresh directory must leave the inventory stable.
        if !seen.insert(version) {
            assert_eq!(entries.len(), previous.len());
            for (path, length) in &entries {
                assert_eq!(previous.get(path), Some(length), "{}", path.display());
            }
        }
        previous = entries;
    }
}

#[test]
fn current_package_fields_match_nia_toml() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_current");
    write_package(&root, "nia", "mypkg", "1.2.3");
    let exe_name = format!("mypkg{}", std::env::consts::EXE_SUFFIX);
    assert_identity(&root, &exe_name, "nia:mypkg@1.2.3\nnia:mypkg@1.2.3\n");
    assert!(
        root.join("build/cache/artifacts/frontend/protocol/function-facts")
            .is_dir()
    );
}

#[test]
fn current_package_different_identity() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_identity");
    write_package(&root, "acme", "widget", "0.4.0");
    let exe_name = format!("widget{}", std::env::consts::EXE_SUFFIX);
    assert_identity(&root, &exe_name, "acme:widget@0.4.0\nacme:widget@0.4.0\n");
}

#[test]
fn current_package_uses_manifests_in_direct_source_compilation() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_direct");
    write_package(&root, "app", "direct", "1.0.0");
    let dep = root.join("dependency");
    fs::create_dir_all(&dep).unwrap();
    fs::write(dep.join("nia.toml"), "[package]\nnamespace = \"vendor\"\nname = \"lib\"\nversion = \"2.0.0\"\n[library]\npath = \"root.nia\"\n").unwrap();
    fs::write(
        dep.join("root.nia"),
        "using std::package;\npub fun version() &[u8] { package::currentPackage().version() }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.nia"),
        r#"
using dep;
using std::package;
pub fun version() &[u8] { package::currentPackage().version() }
pub fun dependencyVersion() &[u8] { dep::version() }
"#,
    )
    .unwrap();
    let out = support::nia_command()
        .current_dir(&root)
        .args(["emit", "--llvm", "src/main.nia", "-M", "dep=dependency"])
        .output_timeout_for_build("emit LLVM for directly compiled packages");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ir = String::from_utf8_lossy(&out.stdout);
    assert!(
        ir.contains("1.0.0") && ir.contains("2.0.0"),
        "missing manifest versions in LLVM IR"
    );
}

#[test]
fn current_package_follows_the_lexical_module_across_dependencies_and_rebuilds() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_dependencies");
    write_package(&root, "app", "consumer", "1.0.0");
    let manifest = root.join("nia.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("\n[dependencies]\nrenamed = { path = \"dependency\" }\n");
    fs::write(manifest, text).unwrap();
    let dep = root.join("dependency");
    let leaf = dep.join("leaf");
    fs::create_dir_all(&leaf).unwrap();
    fs::write(
        dep.join("nia.toml"),
        r#"
[package]
namespace = "vendor"
name = "library"
version = "2.0.0"
[library]
path = "root.nia"
[dependencies]
leaf = { path = "leaf" }
"#,
    )
    .unwrap();
    fs::write(
        dep.join("root.nia"),
        r#"
pub module nested;
pub using leaf::leafIdentity;
"#,
    )
    .unwrap();
    fs::write(
        dep.join("nested.nia"),
        r#"
using std::package;
pub fun dependencyIdentity() package::Package { package::currentPackage() }
"#,
    )
    .unwrap();
    let leaf_manifest = leaf.join("nia.toml");
    let leaf_toml = r#"
[package]
namespace = "leaf"
name = "library"
version = "3.0.0"
[library]
path = "root.nia"
"#;
    fs::write(&leaf_manifest, leaf_toml).unwrap();
    fs::write(
        leaf.join("root.nia"),
        r#"
using std::package;
pub const fun leafIdentity() package::Package { package::currentPackage() }
"#,
    )
    .unwrap();
    fs::write(root.join("src/main.nia"), r#"
using renamed;
using std::fmt::template;
using std::{io, package, process};
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    const leaf = renamed::leafIdentity();
    let mut buffer: [u8; 128] = [0; 128];
    let mut stdout = io::FileWriter::stdout(buffer);
    stdout.print("{}\n{}\n{}\n", [package::currentPackage(), renamed::nested::dependencyIdentity(), leaf]).?;
    stdout.flush().?;
    !()
}
"#).unwrap();
    let exe_name = format!("consumer{}", std::env::consts::EXE_SUFFIX);
    let original = "app:consumer@1.0.0\nvendor:library@2.0.0\nleaf:library@3.0.0\n";
    assert_identity(&root, &exe_name, original);
    assert_identity(&root, &exe_name, original);
    fs::write(leaf_manifest, leaf_toml.replace("3.0.0", "3.0.1+edited")).unwrap();
    assert_identity(&root, &exe_name, &original.replace("3.0.0", "3.0.1+edited"));
}
