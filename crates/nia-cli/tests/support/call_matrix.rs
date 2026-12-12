// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

/// Keep each linked image independent even when several targets build at once.
pub(crate) fn run_call_matrix(source: &std::path::Path, profiles: &[&str]) {
    use nia_test_support::CommandExt;
    let mut cases = Vec::new();
    for target in nia_target::SUPPORTED_TARGETS {
        for &profile in profiles {
            for optimization in ["-O0", "-O2"] {
                for lto in ["off", "thin", "full"] {
                    cases.push((target, profile, optimization, lto));
                }
            }
        }
    }
    nia_test_support::for_each_build_case(&cases, |&(target, profile, optimization, lto)| {
        let case = format!("{}{profile}{optimization}-{lto}", target.name());
        let exe = source.with_file_name(format!("{case}{}", std::env::consts::EXE_SUFFIX));
        let output = super::support::nia_command()
            .args([
                "--target",
                &target.name(),
                profile,
                "emit",
                "--exe",
                optimization,
                "--lto",
                lto,
            ])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build(&case);
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if Some(target) == nia_target::TargetConfig::host() {
            let output = Command::new(&exe).output_timeout_for_runtime(&case);
            assert_eq!(
                output.status.code(),
                Some(0),
                "{case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    });
}
