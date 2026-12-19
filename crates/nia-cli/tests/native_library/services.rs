// SPDX-License-Identifier: GPL-3.0-or-later
use super::{CommandExt, PublishedIndex, TestWorkload, archive, fs, support};
use nia_test_support::{acquire_test_resources, test_dir};

#[test]
fn bare_providers_leave_explicit_services_to_the_final_link() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("bare-provider-services");
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    fs::write(
        &provider,
        r#"extern fun host_service(value: i32) i32;
extern fun host_allocate(size: usize) usize;
pub fun answer(index: usize) i32 {
    let bytes: [u8; 2] = [1, 2];
    let address = host_allocate(16);
    if address == 0 { return 0; }
    host_service(bytes[index] as i32)
}"#,
    )
    .unwrap();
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
