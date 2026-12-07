// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

mod support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn emit_exe_fallible_closure_context_preserves_direct_error_conversion() {
    let root = temp_dir("emit_exe_fallible_closure_context_preserves_direct_error_conversion");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::builtin;
using std::process;
using std::result;

enum SourceError: i32 { Missing = 1, _ }
enum TargetError: i32 { Converted = 37, Unexpected = 38, _ }

extend SourceError : builtin::IntoError[TargetError] {
    const fun intoError(self) TargetError {
        if self == SourceError::Missing { TargetError::Converted } else { TargetError::Unexpected }
    }
}

fun fail[Value]() SourceError!Value { SourceError::Missing! }

fun borrowed(callback: &Fun(SourceError!i64) TargetError!i64) TargetError!i64 {
    callback(!42i64)
}

fun generic[Callback](callback: Callback) TargetError!i64
where Callback: Fun(SourceError!i64) TargetError!i64
{
    callback(!42i64)
}

trait Reader {
    fun read(&self) SourceError!i64;

    fun mapped(&self) TargetError!i64 {
        self.read().mapError(\cause -> {
            if cause == SourceError::Missing { TargetError::Converted } else { TargetError::Unexpected }
        })
    }
}

struct Input {}
extend Input : Reader {
    fun read(&self) SourceError!i64 { SourceError::Missing! }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let callback = \input -> {
        let identity = \value -> value;
        let value = identity(input.?);
        _ = value;
        !(fail().?)
    };
    match borrowed(callback) {
        TargetError::Converted! => {},
        _ => return process::ExitCode(1)!,
    }
    match generic(callback) {
        TargetError::Converted! => {},
        _ => return process::ExitCode(2)!,
    }
    let input = Input {};
    match input.mapped() {
        TargetError::Converted! => {},
        _ => return process::ExitCode(3)!,
    }
    !()
}
"#,
    )
    .expect("write fallible closure context source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit fallible closure context executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe).status_timeout("run fallible closure context executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_error_map_error_maps_only_failure_arm() {
    let root = temp_dir("emit_exe_std_error_map_error_maps_only_failure_arm");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::builtin;
using std::result;
using std::process;

enum SourceError: i32 {
    Missing = 1,
    _,
}

enum TargetError: i32 {
    Wrapped = 2,
    Unexpected = 3,
    _,
}

fun source(ok: bool) SourceError!(i32, i32) {
    if ok {
        !(40, 2)
    } else {
        SourceError::Missing!
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let offset = 1;
    let success = source(true).mapError(\cause: SourceError -> {
        _ = cause;
        std::builtin::trap();
        TargetError::Wrapped
    });
    match success {
        !(left, right) => {
            if left + right != 42 {
                return process::ExitCode(1)!;
            }
        },
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }

    let failure = source(false).mapError(\[offset] cause -> {
        if cause == SourceError::Missing and offset == 1 {
            TargetError::Wrapped
        } else {
            TargetError::Unexpected
        }
    });
    match failure {
        !value => {
            _ = value;
            return process::ExitCode(3)!;
        },
        TargetError::Wrapped! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std error mapError");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_error_map_error_accepts_enum_constructor_views() {
    let root = temp_dir("emit_exe_std_error_map_error_accepts_enum_constructor_views");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;
using std::result;

enum SourceError { Missing }
enum TargetError { Allocation(SourceError) }

fun source(fail: bool) SourceError!i32 {
    if fail { SourceError::Missing! } else { !7 }
}

fun qualified(value: SourceError!i32) TargetError!i32 {
    let mapped = value.mapError(TargetError::Allocation).?;
    !mapped
}

fun omitted(value: SourceError!i32) TargetError!i32 {
    let mapped = value.mapError(.Allocation).?;
    !mapped
}

fun explicit(value: SourceError!i32) TargetError!i32 {
    let mapped = value.mapError(&TargetError::Allocation).?;
    !mapped
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    match qualified(source(true)) {
        TargetError::Allocation(SourceError::Missing)! => {},
        _ => return process::ExitCode(1)!,
    }
    match omitted(source(true)) {
        TargetError::Allocation(SourceError::Missing)! => {},
        _ => return process::ExitCode(2)!,
    }
    match explicit(source(true)) {
        TargetError::Allocation(SourceError::Missing)! => {},
        _ => return process::ExitCode(3)!,
    }
    match qualified(source(false)) {
        !value => {
            if value != 7 {
                return process::ExitCode(4)!;
            }
        },
        _ => return process::ExitCode(5)!,
    }
    !()
}
"#,
    )
    .expect("write enum constructor callable source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run enum constructor callable views");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe).status_timeout("run enum constructor callable views");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_error_or_else_recovers_or_replaces_failure() {
    let root = temp_dir("emit_exe_std_error_or_else_recovers_or_replaces_failure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::result;
using std::process;

enum SourceError: i32 {
    Missing = 1,
    _,
}

enum TargetError: i32 {
    Wrapped = 2,
    Unexpected = 3,
    _,
}

fun source(ok: bool) SourceError!(i32, i32) {
    if ok {
        !(20, 22)
    } else {
        SourceError::Missing!
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let success = source(true).orElse(\cause: SourceError -> {
        _ = cause;
        std::builtin::trap();
        TargetError::Unexpected!
    });
    match success {
        !(left, right) => if left + right != 42 {
            return process::ExitCode(1)!;
        },
        cause! => {
            _ = cause;
            return process::ExitCode(2)!;
        },
    }

    let offset = 2;
    let recovered = source(false).orElse(\[offset] cause -> {
        if cause == SourceError::Missing {
            !(40, offset)
        } else {
            TargetError::Unexpected!
        }
    });
    match recovered {
        !(left, right) => if left + right != 42 {
            return process::ExitCode(3)!;
        },
        cause! => {
            _ = cause;
            return process::ExitCode(4)!;
        },
    }

    let replaced = source(false).orElse(&\cause -> {
        if cause == SourceError::Missing {
            TargetError::Wrapped!
        } else {
            TargetError::Unexpected!
        }
    });
    match replaced {
        !value => {
            _ = value;
            return process::ExitCode(5)!;
        },
        TargetError::Wrapped! => {},
        cause! => {
            _ = cause;
            return process::ExitCode(6)!;
        },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std error orElse");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_error_map_and_then_transform_success_only() {
    let root = temp_dir("emit_exe_std_error_map_and_then_transform_success_only");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::result;
using std::process;

enum Failure: i32 {
    Bad = 1,
    _,
}

fun fallible(value: Failure!i32) Failure!i32 {
    value.map(\value: i32 -> value + 1).andThen(\value: i32 -> {
        if value == 3 { Failure::Bad! } else { !(value * 2) }
    })
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let success = fallible(!20);
    if not success.isSuccess() or success.isError() {
        return process::ExitCode(1)!;
    }
    match success {
        !value => if value != 42 { return process::ExitCode(1)!; },
        error! => return process::ExitCode(2)!,
    }
    let failure = fallible(Failure::Bad!);
    if not failure.isError() or failure.isSuccess() {
        return process::ExitCode(3)!;
    }
    match failure {
        Failure::Bad! => {},
        !value => { _ = value; return process::ExitCode(3)!; },
        error! => { _ = error; return process::ExitCode(4)!; },
    }
    !()
}
"#,
    )
    .expect("write error map/andThen source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- error map andThen");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted error map/andThen executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_error_inspect_error_observes_only_failures() {
    let root = temp_dir("emit_exe_std_error_inspect_error_observes_only_failures");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;
using std::result;

enum Failure: i32 {
    Missing = 1,
    _,
}

fun source(calls: &mut usize, succeeds: bool) Failure!usize {
    calls.* += 1usize;
    if succeeds { !42usize } else { Failure::Missing! }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut calls = 0usize;
    let mut observed = 0usize;

    let success = source(&mut calls, true).inspectError(\[&mut observed] cause: Failure -> {
        _ = cause;
        observed.* += 1usize;
    });
    match success {
        !value => if value != 42usize {
            return process::ExitCode(1)!;
        },
        error! => return process::ExitCode(2)!,
    }
    if calls != 1usize or observed != 0usize {
        return process::ExitCode(3)!;
    }

    let failure = source(&mut calls, false).inspectError(\[&mut observed] cause -> {
        if cause == Failure::Missing {
            observed.* += 10usize;
        }
    });
    match failure {
        Failure::Missing! => {},
        !value => {
            _ = value;
            return process::ExitCode(4)!;
        },
        error! => return process::ExitCode(5)!,
    }
    if calls != 2usize or observed != 10usize {
        return process::ExitCode(6)!;
    }
    !()
}
"#,
    )
    .expect("write inspectError source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- std error inspectError");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted inspectError executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_into_error_is_const_propagation_protocol() {
    let root = temp_dir("emit_exe_std_into_error_is_const_propagation_protocol");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::builtin;
using std::fs;
using std::process;

enum SourceError: i32 {
    Missing = 1,
    _,
}

enum TargetError: i32 {
    Wrapped = 2,
    Unexpected = 3,
    _,
}

extend SourceError : builtin::IntoError[TargetError] {
    const fun intoError(self) TargetError {
        match self {
            SourceError::Missing => TargetError::Wrapped,
            _ => TargetError::Unexpected,
        }
    }
}

const fun propagate(value: SourceError!(usize, usize)) TargetError!(usize, usize) {
    !(value.?)
}

const fun propagateStd(value: fs::Error!usize) process::ExitCode!usize {
    !(value.?)
}

const success = propagate(!(20, 22));
const failure = propagate(SourceError::Missing!);
const standardFailure = propagateStd(fs::Error::NotFound!);
const width: usize = match success {
    !(left, right) => left + right,
    cause! => 0,
} + match failure {
    !value => value.0 + value.1,
    TargetError::Wrapped! => 8,
    cause! => 0,
} + match standardFailure {
    !value => value,
    cause! => cause.0 as usize,
};

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if width != 52 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe const std IntoError propagation");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_cleanup_after_runs_cleanup_and_preserves_primary_failure() {
    let root = temp_dir("emit_exe_std_cleanup_after_runs_cleanup_and_preserves_primary_failure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::process;

enum Failure: i32 {
    Primary = 1,
    Cleanup = 2,
    _,
}

fun operation(order: &mut usize, succeeds: bool) Failure!usize {
    order.* = order.* * 10usize + 1usize;
    if succeeds { !7usize } else { Failure::Primary! }
}

fun cleanup(order: &mut usize, succeeds: bool) Failure!() {
    order.* = order.* * 10usize + 2usize;
    if succeeds { !() } else { Failure::Cleanup! }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut order = 0usize;
    match operation(&mut order, true).cleanupAfter(cleanup(&mut order, true)) {
        !value => { if value != 7usize { return process::ExitCode(1)!; } },
        failure! => { _ = failure; return process::ExitCode(2)!; },
    }
    if order != 12usize { return process::ExitCode(3)!; }

    order = 0usize;
    match operation(&mut order, true).cleanupAfter(cleanup(&mut order, false)) {
        Failure::Cleanup! => {},
        !value => { _ = value; return process::ExitCode(4)!; },
        failure! => { _ = failure; return process::ExitCode(5)!; },
    }
    if order != 12usize { return process::ExitCode(6)!; }

    order = 0usize;
    match operation(&mut order, false).cleanupAfter(cleanup(&mut order, true)) {
        Failure::Primary! => {},
        !value => { _ = value; return process::ExitCode(7)!; },
        failure! => { _ = failure; return process::ExitCode(8)!; },
    }
    if order != 12usize { return process::ExitCode(9)!; }

    order = 0usize;
    match operation(&mut order, false).cleanupAfter(cleanup(&mut order, false)) {
        Failure::Primary! => {},
        !value => { _ = value; return process::ExitCode(10)!; },
        failure! => { _ = failure; return process::ExitCode(11)!; },
    }
    if order != 12usize { return process::ExitCode(12)!; }
    !()
}
"#,
    )
    .expect("write cleanupAfter source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- cleanupAfter");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted cleanupAfter executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_cleanup_accumulator_runs_all_and_keeps_first_failure() {
    let root = temp_dir("emit_exe_std_cleanup_accumulator_runs_all_and_keeps_first_failure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::process;

enum Failure: i32 {
    First = 1,
    Second = 2,
    _,
}

fun first(counter: &mut usize) Failure!() {
    counter.* += 1usize;
    Failure::First!
}

fun second(counter: &mut usize) Failure!() {
    counter.* += 1usize;
    Failure::Second!
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut counter: usize = 0;
    let mut cleanup = error::cleanup::CleanupAccumulator[Failure]::init();
    cleanup.attempt(first(&mut counter));
    cleanup.attempt(second(&mut counter));
    if counter != 2usize or cleanup.isClean() {
        return process::ExitCode(1)!;
    }
    match cleanup.finish() {
        Failure::First! => {},
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
        !value => {
            _ = value;
            return process::ExitCode(3)!;
        },
    }

    let mut success = error::CleanupAccumulator[Failure]::init();
    success.attempt(!());
    if not success.isClean() {
        return process::ExitCode(4)!;
    }
    match success.finish() {
        !ok => {
            _ = ok;
        },
        error! => {
            _ = error;
            return process::ExitCode(5)!;
        },
    }
    !()
}
"#,
    )
    .expect("write cleanup accumulator source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- cleanup accumulator");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted cleanup accumulator executable");
    assert_eq!(run.code(), Some(0));
}

/// Each std error type formats itself; a compound error reads its parts from
/// outer to inner, separated by `/`. The system error vocabulary has one
/// owner, `os::Error`, and the filesystem, I/O, and process errors that share
/// its values read the same.
#[test]
fn emit_exe_std_errors_format_through_their_owners() {
    let root = temp_dir("emit_exe_std_errors_format_through_their_owners");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::fs;
using std::io;
using std::mem;
using std::os;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let path: fs::OperationError = .Path { operation: .CreateFile, cause: .ContainsNul };
    let system: fs::OperationError = .System { operation: .OpenDir, cause: .SymlinkLoop };
    let spawn: process::Error = .Spawn(.Exec(.NotFound));
    let close: process::Error = .Close { stream: .Stdout, cause: .System(.BadFd) };
    let environment: process::Error = .Environment { index: 1, cause: .DuplicateName(0) };
    _ = io::debugPrint("{}\n{}\n", [path, system]).?;
    _ = io::debugPrint("{}\n{}\n{}\n", [spawn, close, environment]).?;
    _ = io::debugPrint("{}|{}|{}\n", [os::Error::NoChild, process::SystemError::NoChild, 77 as fs::Error]).?;
    _ = io::debugPrint("{}|{}|{}\n", [mem::Error::Leak, fmt::Error::NonFinite, io::Error::EndOfStream]).?;
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit std error formatting executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).output_timeout_for_runtime("run std error formatting executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "create file/path/contains NUL\n\
         open directory/symlink loop\n\
         spawn/executable/not found\n\
         close/stdout/bad file descriptor\n\
         environment[1]/duplicates environment[0]\n\
         no child process|no child process|unknown system error 77\n\
         memory leak|non-finite value|end of stream\n"
    );
}
