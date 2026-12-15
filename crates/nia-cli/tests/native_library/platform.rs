// SPDX-License-Identifier: GPL-3.0-or-later
#[cfg(all(windows, target_arch = "x86_64"))]
use super::{PublishedIndex, support};
#[cfg(all(windows, target_arch = "x86_64"))]
use nia_test_support::{CommandExt, TestWorkload};
#[cfg(all(windows, target_arch = "x86_64"))]
use std::{fs, path::Path, process::Command};

#[cfg(all(windows, target_arch = "x86_64"))]
fn publish_darwin_library(root: &Path, target: &str, linkage: &str) -> std::path::PathBuf {
    fs::create_dir_all(root).unwrap();
    let source = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let output_dir = root.join(target);
    fs::write(&source, "pub fun answer() i32 { 42 }\n").unwrap();
    fs::write(
        &selection,
        format!("publisher='example'\nname='darwin_matrix'\nseries='stable'\nlinkage='{linkage}'\nexports=['answer']\ntemplates=[]\n"),
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&source)
        .args(["--publish-library"])
        .arg(&selection)
        .args(["--out-dir"])
        .arg(&output_dir)
        .args(["--target", target, "--release"])
        .output_timeout_in_session("cross-build Darwin shared library");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(source).unwrap();
    fs::remove_file(selection).unwrap();
    output_dir
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn build_darwin_client(source: &Path, index: &Path, target: &str, executable: &Path) {
    let mapping = format!("frames={}", index.display());
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(source)
        .args(["-M", &mapping, "--target", target, "--release", "-o"])
        .arg(executable)
        .output_timeout_in_session("link source-free Darwin client");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn inspect_macho(path: &Path, expected_arch: &str) -> String {
    let output = Command::new("llvm-readobj")
        .arg("--file-headers")
        .arg(path)
        .output_timeout_in_session("inspect Mach-O artifact headers");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let headers = String::from_utf8(output.stdout).unwrap();
    assert!(headers.contains("Format: Mach-O"), "{headers}");
    assert!(headers.contains("AddressSize: 64bit"), "{headers}");
    assert!(
        headers.contains(&format!("Arch: {expected_arch}")),
        "{headers}"
    );
    headers
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn darwin_shared_libraries_and_source_free_clients_cross_build_for_both_architectures() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("darwin-native-library-cross-build");
    let client_source = root.join("client.nia");
    fs::write(
        &client_source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer())!
}
"#,
    )
    .unwrap();

    for (target, arch) in [
        ("x86_64-apple-macos", "x86_64"),
        ("aarch64-apple-macos", "aarch64"),
    ] {
        let library_dir = publish_darwin_library(&root, target, "shared");
        let index = library_dir.join("interface.nialib");
        assert!(!root.join("provider.nia").exists());
        let image = fs::read_dir(&library_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "dylib")
            })
            .expect("Mach-O dynamic library image");
        let symbol = PublishedIndex::read(&index).symbol();

        let image_headers = inspect_macho(&image, arch);
        assert!(
            image_headers.contains("FileType: DynamicLibrary"),
            "{image_headers}"
        );
        let identity = Command::new("llvm-objdump")
            .args(["--macho", "--dylib-id"])
            .arg(&image)
            .output_timeout_in_session("inspect Mach-O library identity");
        assert!(identity.status.success());
        assert!(
            String::from_utf8_lossy(&identity.stdout)
                .contains(&format!("@rpath/lib{symbol}.dylib")),
            "{}",
            String::from_utf8_lossy(&identity.stdout)
        );

        let exports = Command::new("llvm-nm")
            .args(["-g"])
            .arg(&image)
            .output_timeout_in_session("inspect Mach-O exported symbols");
        assert!(exports.status.success());
        let exported_names = String::from_utf8_lossy(&exports.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().last())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(exported_names, [format!("_{symbol}")]);

        let client = root.join(format!("client-{arch}"));
        build_darwin_client(&client_source, &index, target, &client);
        let client_headers = inspect_macho(&client, arch);
        assert!(client_headers.contains("FileType: Executable"));
        let dependencies = Command::new("llvm-objdump")
            .args(["--macho", "--dylibs-used", "--rpaths"])
            .arg(&client)
            .output_timeout_in_session("inspect Darwin client library binding");
        assert!(dependencies.status.success());
        let dependencies = String::from_utf8_lossy(&dependencies.stdout);
        assert!(dependencies.contains(&format!("@rpath/lib{symbol}.dylib")));
        assert!(dependencies.contains("@loader_path"));
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn darwin_static_archives_and_source_free_clients_cross_build_for_both_architectures() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("darwin-static-library-cross-build");
    let client_source = root.join("client.nia");
    fs::write(
        &client_source,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer())!
}
"#,
    )
    .unwrap();

    for (target, arch) in [
        ("x86_64-apple-macos", "x86_64"),
        ("aarch64-apple-macos", "aarch64"),
    ] {
        let library_dir = publish_darwin_library(&root.join(target), target, "static");
        let index = library_dir.join("interface.nialib");
        assert!(!root.join(target).join("provider.nia").exists());
        let symbol = PublishedIndex::read(&index).symbol();
        let archive = library_dir.join(format!("lib{symbol}.a"));
        let members = Command::new("llvm-ar")
            .args(["t"])
            .arg(&archive)
            .output_timeout_in_session("inspect Darwin static archive members");
        assert!(
            members.status.success(),
            "{}",
            String::from_utf8_lossy(&members.stderr)
        );
        let members = String::from_utf8(members.stdout).unwrap();
        let members = members.lines().collect::<Vec<_>>();
        assert_eq!(
            members.len(),
            2,
            "archive contains duplicate object members: {members:?}"
        );
        assert_eq!(
            members
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["0000_nia_compiler_builtins.o", "0001_query.o",]),
            "the Darwin archive must contain exactly the compiler support and query linkage units"
        );
        let symbols = Command::new("llvm-nm")
            .args(["-A"])
            .arg(&archive)
            .output_timeout_in_session("inspect Darwin static archive query owner");
        assert!(
            symbols.status.success(),
            "{}",
            String::from_utf8_lossy(&symbols.stderr)
        );
        let symbols = String::from_utf8(symbols.stdout).unwrap();
        let query_definitions = symbols
            .lines()
            .filter(|line| {
                line.split_whitespace().last() == Some(format!("_{symbol}").as_str())
                    && line.split_whitespace().any(|word| word == "T")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            query_definitions.len(),
            1,
            "Darwin query entry must have one archive owner: {symbols}"
        );

        let client = root.join(format!("client-{arch}"));
        build_darwin_client(&client_source, &index, target, &client);
        let headers = inspect_macho(&client, arch);
        assert!(headers.contains("FileType: Executable"), "{headers}");
    }
}
