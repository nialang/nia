// SPDX-License-Identifier: GPL-3.0-or-later
//! `std::log`: leveled records sent to an explicit sink.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, test_dir as temp_dir};

/// Builds `source` as `main` under `root` with `options` and returns the
/// executable.
fn build(root: &Path, source: &str, options: &[&str]) -> PathBuf {
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&main, source).expect("write log source");
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .args(options)
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("build log program");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
}

/// A writer sink writes `location: level: message` lines; a level filter
/// passes the records its threshold allows and asks its sink too; the
/// discarding sink and a failing writer stop nothing. Each failing check
/// exits with its own code.
#[test]
fn records_reach_the_sink_their_level_allows() {
    let _resources =
        nia_test_support::acquire_test_resources(nia_test_support::TestWorkload::Build);
    let root = temp_dir("std_log_records");
    let exe = build(
        &root,
        r#"using std::fmt;
using std::io;
using std::log;
using std::process;

// Logs one record at every level, from the most severe.
fun everyLevel[S](sink: &mut S) ()
where S: log::Sink
{
    sink.error("e{}", [1]);
    sink.warn("w{}", [2]);
    sink.info("i{}", [3]);
    sink.debug("d{}", [4]);
    sink.trace("t{}", [5]);
}

// A tracked helper: its records name its caller.
@[trackCaller]
fun note[S](sink: &mut S, value: i32) ()
where S: log::Sink
{
    sink.info("note {}", [value]);
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut buffer: [u8; 256] = [0; 256];
    let mut stderr = io::FileWriter::stderr(buffer);
    let mut lines: log::WriterSink[io::FileWriter] = .init(stderr);
    let mut filtered = lines.atLeast(.Warn);
    everyLevel(filtered);
    filtered.setThreshold(.Trace);
    filtered.log(.Debug, "{>*}|{{}} {}", ["ab", 4usize, 5]);
    note(filtered, 9);
    // Nested filters: the stricter one decides.
    let mut outer = filtered.atLeast(.Error);
    if outer.enabled(.Warn) or not outer.enabled(.Error) {
        return process::ExitCode(1)!;
    }
    filtered.setThreshold(.Error);
    let mut loose = filtered.atLeast(.Trace);
    if loose.enabled(.Warn) {
        return process::ExitCode(2)!;
    }
    lines.status().?;

    let mut quiet = log::DiscardingSink::init();
    if quiet.enabled(.Error) {
        return process::ExitCode(3)!;
    }
    everyLevel(quiet);

    // A writer that runs out of space: the first failure is kept, and
    // logging carries on.
    let mut small: [u8; 0] = [];
    let mut full = io::FixedBufferWriter::init(small);
    let mut failing: log::WriterSink[io::FixedBufferWriter] = .init(full);
    failing.status().?;
    everyLevel(failing);
    let keptWrite = if failing.status() is .Write! { true } else { false };
    if not keptWrite or full.len() != 0 {
        return process::ExitCode(4)!;
    }

    // A template that does not match its arguments is a failure too.
    // The record includes the source path. Keep writer capacity independent
    // of the checkout and scratch directory when testing formatting failures.
    let mut discard = io::DiscardingWriter::init();
    let mut strict: log::WriterSink[io::DiscardingWriter] = .init(discard);
    // Even a large prefix must not mask the missing second argument.
    strict.info("{>256} {}", [1]);
    strict.info("{", []);
    let keptMissing = if strict.status() is .MissingArgument! { true } else { false };
    if not keptMissing {
        return process::ExitCode(5)!;
    }

    if not log::Level::Info.allows(.Warn) or log::Level::Info.allows(.Debug) {
        return process::ExitCode(6)!;
    }
    if log::Level::fromName("debug") != ?log::Level::Debug
        or log::Level::fromName("Debug") != null
    {
        return process::ExitCode(7)!;
    }

    let mut observed = CountingSink { emitted: 0 };
    let mut inner = observed.atLeast(.Info);
    let mut outer = inner.atLeast(.Warn);
    outer.debug("filtered by threshold", []);
    outer.warn("accepted", []);
    outer.error("rejected by sink", []);
    if queries != 2 or observed.emitted != 1 {
        return process::ExitCode(8)!;
    }
    !()
}

static mut queries: usize = 0;

struct CountingSink { emitted: usize }

extend CountingSink : log::Sink {
    fun enabled(&self, level: log::Level) bool {
        queries += 1;
        level as u8 == log::Level::Warn as u8
    }

    fun emit(&mut self, record: &log::Record) () {
        _ = record;
        self.emitted += 1;
    }
}
"#,
        &[],
    );
    let output = Command::new(&exe).output_timeout_for_runtime("run log program");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    // Locations use the source's display path, here the absolute path.
    let lines: Vec<&str> = stderr
        .lines()
        .map(|line| {
            line.split_once("main.nia:")
                .map_or(line, |(_, located)| located)
        })
        .collect();
    assert_eq!(
        lines,
        [
            "10:5: error: e1",
            "11:5: warn: w2",
            "33:5: debug:   ab|{} 5",
            "34:5: info: note 9",
        ],
        "{stderr}"
    );
}

/// A discarding sink produces no output in a release build.
#[test]
fn a_discarding_sink_produces_no_output_in_release() {
    let _resources =
        nia_test_support::acquire_test_resources(nia_test_support::TestWorkload::Build);
    let root = temp_dir("std_log_discarding");
    let exe = build(
        &root,
        r#"using std::log;
using std::process;

fun work[S](sink: &mut S, value: usize) usize
where S: log::Sink
{
    sink.info("discarded-info {}", [value]);
    sink.trace("discarded-trace {} {}", [value, value * 2]);
    value * 2
}

pub fun main(init: process::Init) process::ExitCode!() {
    let mut sink = log::DiscardingSink::init();
    if work(sink, init.args().len()) == 7 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
        &["--release"],
    );
    let output = Command::new(&exe).output_timeout_for_runtime("run quiet log program");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}
