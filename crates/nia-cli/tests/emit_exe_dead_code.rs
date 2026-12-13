// SPDX-License-Identifier: GPL-3.0-or-later
//! The linker drops the code and data a program never reaches.
//!
//! Every function and data object has a section of its own, and the link
//! keeps only the sections the entry reaches, plus the external definitions,
//! which users Nia cannot see may reference by name.

use std::path::Path;
use std::process::Command;

use crate::support;
use nia_test_support::{CommandExt, test_dir as temp_dir};

const MAIN: &str = r#"using std::process;

module report;

fun quiet() bool {
    true
}

pub fun main(init: process::Init) process::ExitCode!() {
    if not quiet() {
        report::shout();
    }
    process::ExitCode(report::count(init.args().len()))!
}
"#;

// `marker` shares its module, and the default data section of its object,
// with `calls`, which the program uses; only `shout` reads `marker`, and an
// optimized `main` never calls `shout`. `kept` is an external definition
// nothing references.
const REPORT: &str = r#"using std::io;

static mut calls: i32 = 0;
static mut marker: [u8; 15] = b"nia-dead-marker";

@[exportName("nia_kept_marker")]
extern static kept: [u8; 15] = b"nia-kept-marker";

pub fun shout() () {
    _ = io::debug("{}", [&marker[..]]);
}

pub fun count(args: usize) i32 {
    calls = calls + 1;
    if args > 9 { calls } else { 0 }
}
"#;

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn build(root: &Path, name: &str, options: &[&str]) -> Vec<u8> {
    let exe = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .args(options)
        .arg(root.join("main.nia"))
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("build dead-code program");
    assert!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe).output_timeout_for_runtime("run dead-code program");
    assert_eq!(
        run.status.code(),
        Some(0),
        "{name}: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.stderr.is_empty(), "{name}");
    std::fs::read(&exe).expect("read executable")
}

/// An unoptimized build calls `shout` and keeps its data. An optimized one
/// does not call it, and every LTO mode drops its data, including `--lto
/// off`, where only the linker can, because the object that defines it is
/// in use. The unreferenced external definition stays in every build.
#[test]
fn unreached_code_and_data_are_dropped_and_external_definitions_kept() {
    let _resources =
        nia_test_support::acquire_test_resources(nia_test_support::TestWorkload::Build);
    let root = temp_dir("emit_exe_dead_code");
    std::fs::write(root.join("main.nia"), MAIN).expect("write main");
    std::fs::write(root.join("report.nia"), REPORT).expect("write report");

    let debug = build(&root, "debug", &[]);
    assert!(contains(&debug, b"nia-dead-marker"), "debug");
    assert!(contains(&debug, b"nia-kept-marker"), "debug");

    for lto in ["off", "thin", "full"] {
        let name = format!("release-lto-{lto}");
        let image = build(&root, &name, &["--release", "--lto", lto]);
        assert!(!contains(&image, b"nia-dead-marker"), "{name}");
        assert!(contains(&image, b"nia-kept-marker"), "{name}");
    }
}
