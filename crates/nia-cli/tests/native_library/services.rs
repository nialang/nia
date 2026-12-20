// SPDX-License-Identifier: GPL-3.0-or-later
use super::{CommandExt, PublishedIndex, TestWorkload, archive, fs, support};
use nia_test_support::{acquire_test_resources, test_dir};
use std::process::Command;

const PROVIDER: &str = r#"extern fun host_service(value: i32) i32;
extern fun host_allocate(size: usize) usize;
pub fun answer(index: usize) i32 {
    let bytes: [u8; 2] = [1, 2];
    let address = host_allocate(16);
    if address == 0 { return 0; }
    host_service(bytes[index] as i32)
}"#;

#[test]
fn bare_providers_leave_explicit_services_to_the_final_link() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("bare-provider-services");
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    fs::write(&provider, PROVIDER).unwrap();
    for profile in ["--debug", "--release"] {
        for linkage in ["static", "shared"] {
            let package = root.join(format!("{linkage}{profile}"));
            fs::write(
                &selection,
                format!("publisher='example'\nname='services'\nseries='stable'\nlinkage='{linkage}'\nexports=['answer']\n"),
            )
            .unwrap();
            let before = support::inventory(&root);
            let result = support::nia_command()
                .args(["--diagnostics-format=json", "emit", "--obj"])
                .arg(&provider)
                .args([profile, "--publish-library"])
                .arg(&selection)
                .arg("--out-dir")
                .arg(&package)
                .output_timeout_in_session("check bare library service references");
            let services = ["host_service", "host_allocate"];
            if linkage == "static" {
                assert!(result.status.success(), "{profile}: {result:?}");
                let index = PublishedIndex::read(&package.join("interface.nialib"));
                archive::check_imports(
                    &package,
                    &index,
                    &services,
                    &["__nia_trap", "malloc", "calloc", "realloc", "free"],
                );
            } else {
                assert!(!result.status.success() && !package.exists(), "{result:?}");
                assert_eq!(
                    support::inventory(&root),
                    before,
                    "leaked publication files"
                );
                let report: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
                let failure = &report["diagnostics"][0];
                assert_eq!(failure["code"], "E0701", "{profile}: {report}");
                for service in services {
                    assert!(failure.to_string().contains(service), "{profile}: {report}");
                }
            }
        }
    }
}

#[test]
fn shared_image_resolves_explicit_services_from_a_source_free_archive() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("archive-image-services");
    let archive = super::shared::publish_for(&root, "services", PROVIDER, None, "static", None);
    let original = PublishedIndex::read(&archive.join("interface.nialib"));
    let image = super::shared::publish_for(
        &root,
        "frames",
        r#"using services;
static mut storage: [u8; 16] = [0; 16];
extern fun host_allocate(size: usize) usize {
    if size != 16 { return 0; }
    (&mut storage) as usize
}
extern fun host_service(value: i32) i32 { value + 40 }
pub fun answer(index: usize) i32 { services::answer(index) }"#,
        Some(&archive),
        "shared",
        None,
    );
    let index = PublishedIndex::read(&image.join("interface.nialib"));
    assert_eq!(index.dependencies.len(), 1);
    let edge = index.dependencies[0].requirements.as_ref().unwrap();
    assert_eq!(edge.execution.services, original.execution.services);
    fs::remove_dir_all(archive).unwrap();

    let client = root.join("client.nia");
    fs::write(
        &client,
        r#"using frames;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(frames::answer(1))!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let link = support::nia_command()
        .args(["emit", "--exe"])
        .arg(client)
        .arg("-M")
        .arg(format!(
            "frames={}",
            image.join("interface.nialib").display()
        ))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("link consumer without the original service archive");
    assert!(link.status.success(), "{link:?}");
    super::copy_image_to_client(&root, &image);
    let run = Command::new(exe).output_timeout_for_runtime("call the image-owned services");
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}
