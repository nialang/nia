// SPDX-License-Identifier: GPL-3.0-or-later
//! `std::package::currentPackage()`: compile-time package identity from nia.toml.

use std::{fs, process::Command};

mod support;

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
    let build_out = support::nia_command()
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
        format!("{expected}\n{expected}\n"),
        "printed identity differs from nia.toml"
    );
}

#[test]
fn current_package_fields_match_nia_toml() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_current");
    write_package(&root, "nia", "mypkg", "1.2.3");
    let exe_name = format!("mypkg{}", std::env::consts::EXE_SUFFIX);
    assert_identity(&root, &exe_name, "nia:mypkg@1.2.3");
}

#[test]
fn current_package_different_identity() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("std_package_identity");
    write_package(&root, "acme", "widget", "0.4.0");
    let exe_name = format!("widget{}", std::env::consts::EXE_SUFFIX);
    assert_identity(&root, &exe_name, "acme:widget@0.4.0");
}
