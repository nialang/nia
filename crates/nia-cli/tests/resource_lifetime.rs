// SPDX-License-Identifier: GPL-3.0-or-later
//! Exercise the real CLI harness across independent libtest processes.

use std::{env, fs, path::Path, process::Command};

use nia_test_support::{CommandExt, TestWorkload, acquire_test_resources, test_dir};

use crate::support;

const PACKAGE: &str = "std_package::current_package_fields_match_nia_toml";
const EMIT: &str = "standalone_emit::standalone_restores_only_complete_matching_actions";
const RUNNER: &str = "std_build_probes::runner_cache_status_reports_cold_hit_and_invalid_record";

fn worker(storage: &Path) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", "--nocapture", "--test-threads=3"])
        .env("NIA_TEST_TEMP_ROOT", storage)
        .env("NIA_TEST_RESOURCE_TRACE", "1");
    command
}

#[test]
#[ignore = "runs three real CLI workloads in successive test processes"]
fn mixed_workloads_recover_and_stabilize() {
    const INTERRUPT: &str = "NIA_TEST_INTERRUPT_MIXED_WORKER";
    if env::var_os(INTERRUPT).is_some() {
        let _session = acquire_test_resources(TestWorkload::Build);
        let scratch = test_dir("interrupted");
        let _compiler = support::nia_command();
        fs::write(scratch.join("unfinished"), b"partial").unwrap();
        // Leave scratch, compiler and slot files behind without running destructors.
        std::process::exit(81);
    }

    let storage = test_dir("mixed");
    let interrupted = worker(&storage)
        .args([
            "--ignored",
            "resource_lifetime::mixed_workloads_recover_and_stabilize",
        ])
        .env(INTERRUPT, "1")
        .output_timeout_for_runtime("interrupt isolated test worker");
    assert_eq!(interrupted.status.code(), Some(81), "{interrupted:?}");
    let registry = fs::read_dir(&storage)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.file_name().to_string_lossy().starts_with("nia-"))
        .unwrap()
        .path();
    let process_root = || {
        let files: Vec<_> = fs::read_dir(&registry)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 3, "{files:?}");
        assert!(registry.join("registry.lock").is_file());
        let root = files.into_iter().find(|path| path.is_dir()).unwrap();
        assert!(root.with_extension("lease").is_file());
        root
    };
    let abandoned = process_root();
    assert!(
        fs::read_dir(&abandoned)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("unfinished")
            .is_file()
    );

    let mut baseline = None;
    for round in 1..=3 {
        let result = worker(&storage)
            .args([PACKAGE, EMIT, RUNNER])
            .output_timeout_for_runtime("run isolated mixed CLI workloads");
        let trace = String::from_utf8_lossy(&result.stderr);
        assert!(
            result.status.success(),
            "{}\n{trace}",
            String::from_utf8_lossy(&result.stdout)
        );
        for test in [PACKAGE, EMIT, RUNNER] {
            let prefix = format!("[nia-test-resources] scratch test={test} ");
            let mut cleanups = trace.lines().filter(|line| line.starts_with(&prefix));
            let cleanup = cleanups
                .next()
                .unwrap_or_else(|| panic!("missing cleanup for {test}: {trace}"));
            assert!(
                cleanup.contains(" status=ok ") && cleanups.next().is_none(),
                "{cleanup}"
            );
            eprintln!("round={round} {cleanup}");
        }
        for test in [PACKAGE, EMIT] {
            assert!(
                trace.contains(&format!("permit test={test} pool=runtime ")),
                "no runtime reservation for {test}"
            );
        }
        let current = process_root();
        assert!(fs::read_dir(&current).unwrap().next().is_none());
        let cache = storage.join("nia_test_artifact_caches");
        let entries = support::inventory(&cache);
        let bytes = entries.values().flatten().sum::<u64>();
        assert!(bytes > 0);
        eprintln!("round={round} entries={} bytes={bytes}", entries.len());
        let first = baseline.get_or_insert_with(|| entries.clone());
        assert_eq!(first.len(), entries.len());
        for (path, size) in entries {
            assert_eq!(first.get(&path), Some(&size), "{}", path.display());
        }
    }
}
