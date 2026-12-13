// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn atomic_std_facade_checks_emits_and_runs() {
    let root = temp_dir("atomic_std_facade_checks_emits_and_runs");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::atomic;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut value = std::Atomic[usize]::init(1usize);
    let old = value.fetchAddMonotonic(2usize);
    let now = value.loadAcquire();
    if old != 1usize or now != 3usize {
        return process::ExitCode(1)!;
    }
    if value.fetchOrSeqCst(4usize) != 3usize {
        return process::ExitCode(2)!;
    }
    if value.fetchAndSeqCst(6usize) != 7usize {
        return process::ExitCode(3)!;
    }
    if value.fetchXorSeqCst(2usize) != 6usize {
        return process::ExitCode(4)!;
    }
    match value.cmpxchgStrongSeqCst(4usize, 5usize) {
        ?actual => { _ = actual;
                return process::ExitCode(5)!; },
        null => { },
    }
    match value.cmpxchgStrongSeqCst(4usize, 5usize) {
        ?actual => { if actual != 5usize {
                    return process::ExitCode(6)!;
                } },
        null => { return process::ExitCode(7)!; },
    }
    atomic::fenceSeqCst();
    !()
}
"#,
    )
    .expect("write test source");

    let check = support::nia_command()
        .arg("check")
        .arg(&main)
        .arg("--runtime")
        .arg("freestanding")
        .output_timeout_for_compiler("run nia check --runtime freestanding atomic");
    assert!(
        check.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let llvm = support::nia_command()
        .arg("emit")
        .arg("--llvm")
        .arg(&main)
        .output_timeout_for_build("run nia emit --llvm atomic");
    assert!(
        llvm.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&llvm.stderr)
    );
    let stdout = String::from_utf8_lossy(&llvm.stdout);
    assert!(stdout.contains("atomicrmw add"), "{stdout}");
    assert!(stdout.contains("atomicrmw or"), "{stdout}");
    assert!(stdout.contains("atomicrmw and"), "{stdout}");
    assert!(stdout.contains("atomicrmw xor"), "{stdout}");
    assert!(stdout.contains("load atomic"), "{stdout}");
    assert!(stdout.contains("cmpxchg"), "{stdout}");
    assert!(stdout.contains("fence seq_cst"), "{stdout}");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe atomic");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted atomic executable");
    assert_eq!(status.code(), Some(0));
}
