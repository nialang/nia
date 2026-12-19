// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, TestWorkload, fs, support};
use nia_test_support::{acquire_test_resources, test_dir};

#[test]
fn activation_rolls_back_only_new_nodes_and_rejects_reentry() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("library-activation");
    let source = root.join("client.nia");
    fs::write(&source, include_str!("activation.nia")).unwrap();
    for profile in ["--debug", "--release"] {
        let exe = root.join(format!("client{profile}{}", std::env::consts::EXE_SUFFIX));
        let output = support::nia_command()
            .args(["emit", "--exe", profile])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("compile activation transaction");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(exe).output_timeout_for_runtime("run activation transaction");
        assert_eq!(run.status.code(), Some(0), "{profile}: {run:?}");
    }
}
