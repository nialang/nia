// SPDX-License-Identifier: GPL-3.0-or-later
use super::{PublishedIndex, support};
use nia_test_support::{CommandExt, TestWorkload};
#[cfg(all(windows, target_arch = "x86_64"))]
use std::path::Path;
use std::{fs, process::Command};

// The callback sees the whole allocation so LLVM cannot shrink the frame.
const LARGE_FRAME: &str = r#"pub fun answer(write: &extern fun(&mut opaque) i32) i32 {
    let mut bytes: [u8; 16384] = [0; 16384];
    let value = write(&mut bytes as &mut opaque);
    value + (bytes[16383] as i32)
}"#;

#[test]
fn shared_image_supplies_stack_services_for_a_source_free_archive() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("shared-archive-probe");
    // This public dependency must not collide with the generated query's
    // private binding for its own provider.
    let archive =
        super::shared::publish_for(&root, "niaProvider", LARGE_FRAME, None, "static", None);
    let index = PublishedIndex::read(&archive.join("interface.nialib"));
    let expected = if cfg!(windows) {
        "final_link_chkstk"
    } else {
        "none"
    };
    assert_eq!(index.execution.services.stack_probe, expected);
    super::archive::check(
        &archive,
        &index,
        if cfg!(windows) { &["__chkstk"] } else { &[] },
    );
    let dist = super::shared::publish_for(
        &root,
        "frames",
        "using niaProvider; pub fun answer(write: &extern fun(&mut opaque) i32) i32 { niaProvider::answer(write) }",
        Some(&archive),
        "shared",
        None,
    );
    let published = PublishedIndex::read(&dist.join("interface.nialib"));
    assert_eq!(
        published.execution.services.stack_probe,
        if cfg!(windows) {
            "image_chkstk"
        } else {
            "none"
        }
    );
    assert_eq!(published.dependencies.len(), 1);
    let required = published.dependencies[0].requirements.as_ref().unwrap();
    assert_eq!(required.execution.services.stack_probe, expected);
    fs::remove_dir_all(archive).unwrap();
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::process;
extern fun write_last(base: &mut opaque) i32 {
    let last = ((base as usize) + 16383) as &mut u8;
    if last.* != 0 { return 90; }
    last.* = 2;
    40
}
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer(write_last))!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let link = support::nia_command()
        .args(["emit", "--exe"])
        .arg(source)
        .arg("-M")
        .arg(format!(
            "frames={}",
            dist.join("interface.nialib").display()
        ))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("link client of shared library with large archive frame");
    assert!(
        link.status.success(),
        "{}",
        String::from_utf8_lossy(&link.stderr)
    );
    super::copy_image_to_client(&root, &dist);
    let run = Command::new(exe).output_timeout_for_runtime("exercise large archive frame");
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn windows_shared_image_resolves_large_stack_probes_locally() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("windows-shared-probe");
    for target in ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"] {
        let publish = || {
            super::shared::publish_for(
                &root,
                target.split('-').next().unwrap(),
                LARGE_FRAME,
                None,
                "shared",
                Some(target),
            )
        };
        let package = publish();
        let index = PublishedIndex::read(&package.join("interface.nialib"));
        assert_eq!(index.execution.services.stack_probe, "image_chkstk");
        let image = super::shared_image(&package);
        support::assert_zero_pe_timestamp(&fs::read(&image).unwrap());
        let table = Command::new("llvm-readobj")
            .args(["--coff-exports", "--coff-imports"])
            .arg(&image)
            .output_timeout_in_session("inspect shared stack probe ownership");
        assert!(table.status.success(), "{table:?}");
        let text = String::from_utf8(table.stdout).unwrap();
        assert!(!text.contains("Import {"), "{text}");
        assert_eq!(text.matches("Export {").count(), 1, "{text}");
        assert!(text.contains(&index.symbol()), "{text}");
        let previous = root.join(target);
        fs::rename(&package, &previous).unwrap();
        let rebuilt = publish();
        for file in [
            image.clone(),
            image.with_extension("lib"),
            package.join("interface.nialib"),
        ] {
            let name = file.file_name().unwrap();
            let digest = |dir: &Path| blake3::hash(&fs::read(dir.join(name)).unwrap());
            assert_eq!(digest(&previous), digest(&rebuilt), "{target}: {name:?}");
        }
    }
}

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
fn darwin_shared_provider_owns_its_relocatable_dependency() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("darwin-shared-chain");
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

    for target in ["x86_64-apple-macos", "aarch64-apple-macos"] {
        let dir = root.join(target);
        fs::create_dir(&dir).unwrap();
        let leaf = super::shared::publish_for(
            &dir,
            "leaf",
            "pub fun answer() i32 { 40 }",
            None,
            "shared",
            Some(target),
        );
        let symbol = PublishedIndex::read(&leaf.join("interface.nialib")).symbol();
        let wrapper = super::shared::publish_for(
            &dir,
            "frames",
            "using leaf; pub fun answer() i32 { leaf::answer() + 2 }",
            Some(&leaf),
            "shared",
            Some(target),
        );
        fs::remove_dir_all(leaf).unwrap();
        let index = wrapper.join("interface.nialib");
        let wrapper_name = format!("lib{}.dylib", PublishedIndex::read(&index).symbol());
        let client = dir.join("client");
        build_darwin_client(&source, &index, target, &client);
        let inspect = |image: &Path| {
            let output = Command::new("llvm-objdump")
                .args(["--macho", "--dylibs-used", "--rpaths"])
                .arg(image)
                .output_timeout_in_session("inspect transitive Darwin image binding");
            assert!(output.status.success(), "{output:?}");
            let table = String::from_utf8(output.stdout).unwrap();
            assert!(table.contains("@loader_path"), "{table}");
            table
        };
        let images = inspect(&client);
        assert!(
            images.contains(&format!("@rpath/{wrapper_name}")) && !images.contains(&symbol),
            "{images}"
        );
        let dependencies = inspect(&wrapper.join(wrapper_name));
        assert!(
            dependencies.contains(&format!("@rpath/lib{symbol}.dylib")),
            "{dependencies}"
        );
    }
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
        let published = PublishedIndex::read(&index);
        let symbol = published.symbol();
        let minimum_os = published.execution.minimum_os.as_deref().unwrap();
        let inspect_floor = |path: &Path| {
            let result = Command::new("llvm-objdump")
                .args(["--macho", "--private-headers"])
                .arg(path)
                .output_timeout_in_session("verify Mach-O deployment target");
            assert!(result.status.success(), "{result:?}");
            let headers = String::from_utf8(result.stdout).unwrap();
            let floor = headers
                .lines()
                .find_map(|line| line.trim().strip_prefix("minos "));
            assert_eq!(floor, Some(minimum_os), "{headers}");
        };
        inspect_floor(&image);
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
        inspect_floor(&client);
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
        super::archive::check(&library_dir, &PublishedIndex::read(&index), &[]);

        let client = root.join(format!("client-{arch}"));
        build_darwin_client(&client_source, &index, target, &client);
        let headers = inspect_macho(&client, arch);
        assert!(headers.contains("FileType: Executable"), "{headers}");
    }
}
