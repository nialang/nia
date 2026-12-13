use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn emit_exe_tuple_values_projections_and_patterns() {
    let root = temp_dir("emit_exe_tuple_values_projections_and_patterns");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

const fun const_select(value: (usize, (bool, usize))) usize {
    match value {
        (left, (true, right)) => left + right,
        (_, (_, fallback)) => fallback,
    }
}

fun runtime_select(pair: (i32, (bool, i32))) i32 {
    if pair is (40, (true, value)) {
        value
    } else {
        match pair {
            (left, (false, right)) => left + right,
            (_, (_, fallback)) => fallback,
        }
    }
}

const width: usize = const_select((3usize, (true, 5usize)));

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut pair = (40, (true, 2));
    pair.0 += pair.1.1;
    let (answer, (enabled, tail)) = pair;
    if answer != 42 or not enabled or tail != 2 {
        return process::ExitCode(1)!;
    }
    if runtime_select((40, (true, 7))) != 7 {
        return process::ExitCode(2)!;
    }
    if width != 8 {
        return process::ExitCode(3)!;
    }
    let () = ();
    !()
}
"#,
    )
    .expect("write tuple executable source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit tuple executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run tuple executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_nominal_struct_patterns_match_runtime_and_const_values() {
    let root = temp_dir("emit_exe_nominal_struct_patterns_match_runtime_and_const_values");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

struct Point { x: i32, y: i32 }
struct Box[T] { value: T, tag: i32 }
enum Event { Stop, Resize { wide: bool, height: i32 } }

const fun constSum(point: Point) i32 {
    let mut Point { y, x } = point;
    x += 1;
    x + y
}

fun runtimeSum(point: Point) i32 {
    let Point { y: second, x } = point;
    x + second
}

fun unbox[T](boxed: Box[T]) T {
    let Box { value, .. } = boxed;
    value
}

fun classify(point: Point) i32 {
    match point {
        Point { x: 0, .. } => 7,
        Point { .. } => 9,
    }
}

fun readOptional(point: ?Point) i32 {
    if point is ?Point { x, .. } {
        x
    } else {
        0
    }
}

fun eventScore(event: Event) i32 {
    match event {
        Event::Stop => 0,
        Event::Resize { wide: true, .. } => 1,
        Event::Resize { wide: false, .. } => 2,
    }
}

const total: i32 = constSum(Point { x: 19, y: 22 });

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if total != 42 {
        return process::ExitCode(1)!;
    }
    if runtimeSum(Point { x: 20, y: 22 }) != 42 {
        return process::ExitCode(2)!;
    }
    if unbox[i32](Box[i32] { value: 42, tag: 7 }) != 42 {
        return process::ExitCode(3)!;
    }
    if classify(Point { x: 0, y: 7 }) != 7 {
        return process::ExitCode(4)!;
    }
    if classify(Point { x: 1, y: 7 }) != 9 {
        return process::ExitCode(5)!;
    }
    if readOptional(?Point { x: 42, y: 0 }) != 42 {
        return process::ExitCode(6)!;
    }
    if eventScore(Event::Resize { wide: false, height: 99 }) != 2 {
        return process::ExitCode(7)!;
    }
    !()
}
"#,
    )
    .expect("write nominal struct pattern executable source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit nominal struct pattern executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run nominal struct pattern executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_match_destructuring_matches_const_semantics() {
    let root = temp_dir("emit_exe_match_destructuring_matches_const_semantics");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

fun read_optional(value: ?i32) i32 {
    match value {
        ?payload => payload,
        null => 0,
    }
}

fun boundary(value: i32) i32 {
    match value {
        i32::MAX => 1,
        i32::MIN..=-1 => 2,
        _ => 0,
    }
}

fun read_error(value: i32!i32) i32 {
    match value {
        !payload => payload,
        error! => error,
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if read_optional(?4) != 4 {
        return process::ExitCode(1)!;
    }
    if read_optional(null) != 0 {
        return process::ExitCode(2)!;
    }
    if read_error(!7) != 7 {
        return process::ExitCode(3)!;
    }
    if read_error(5!) != 5 {
        return process::ExitCode(4)!;
    }
    if boundary(i32::MAX) != 1 or boundary(i32::MIN) != 2 or boundary(0) != 0 {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write match destructuring source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit match destructuring executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run match destructuring executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_error_propagation_converts_with_into_error() {
    let root = temp_dir("emit_exe_error_propagation_converts_with_into_error");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::builtin;
using std::process;

enum SourceError: i32 {
    Failed = 1,
    _,
}

enum TargetError: i32 {
    Converted = 2,
    Unknown = 3,
    _,
}

struct EmptySourceError {}
struct EmptyTargetError {}

static mut conversionCount: i32 = 0;
static mut sourceCount: i32 = 0;

extend SourceError : builtin::IntoError[TargetError] {
    fun intoError(self) TargetError {
        conversionCount += 1;
        match self {
            SourceError::Failed => TargetError::Converted,
            _ => TargetError::Unknown,
        }
    }
}

extend EmptySourceError : builtin::IntoError[EmptyTargetError] {
    fun intoError(self) EmptyTargetError {
        conversionCount += 1;
        {}
    }
}

fun failVoid() SourceError!() {
    SourceError::Failed!
}

fun failEmpty() EmptySourceError!() {
    EmptySourceError {}!
}

fun propagateWithDefer() TargetError!() {
    defer conversionCount *= 10;
    failVoid().?;
    !()
}

fun propagateEmpty() EmptyTargetError!() {
    failEmpty().?;
    !()
}

fun source(succeed: bool) SourceError!i32 {
    sourceCount += 1;
    if succeed {
        !41
    } else {
        SourceError::Failed!
    }
}

fun propagate[Source, Target](value: Source!i32) Target!i32
where Source: builtin::IntoError[Target]
{
    !(value.? + 1)
}

fun largeSource(succeed: bool) SourceError![u8; 64] {
    if succeed {
        ![7; 64]
    } else {
        SourceError::Failed!
    }
}

fun propagateLarge(succeed: bool) TargetError![u8; 64] {
    let value = largeSource(succeed).?;
    !value
}

fun largeOptional(succeed: bool) ?[u8; 64] {
    if succeed { ?[9; 64] } else { null }
}

fun propagateLargeOptional(succeed: bool) ?[u8; 64] {
    let value = largeOptional(succeed).?;
    ?value
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    match propagate[SourceError, TargetError](source(true)) {
        !value => {
            if value != 42 {
                return process::ExitCode(1)!;
            }
        },
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }
    if conversionCount != 0 {
        return process::ExitCode(5)!;
    }
    if sourceCount != 1 {
        return process::ExitCode(12)!;
    }
    match propagate[SourceError, TargetError](source(false)) {
        !value => {
            _ = value;
            return process::ExitCode(3)!;
        },
        TargetError::Converted! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
    }
    if conversionCount != 1 {
        return process::ExitCode(6)!;
    }
    if sourceCount != 2 {
        return process::ExitCode(13)!;
    }
    conversionCount = 0;
    match propagateWithDefer() {
        !ok => {
            _ = ok;
            return process::ExitCode(7)!;
        },
        TargetError::Converted! => {},
        error! => {
            _ = error;
            return process::ExitCode(8)!;
        },
    }
    if conversionCount != 10 {
        return process::ExitCode(9)!;
    }
    conversionCount = 0;
    match propagateEmpty() {
        !ok => {
            _ = ok;
            return process::ExitCode(10)!;
        },
        error! => { _ = error; },
    }
    if conversionCount != 1 {
        return process::ExitCode(11)!;
    }
    conversionCount = 0;
    match propagateLarge(true) {
        !value => {
            if value[0] != 7 or value[63] != 7 {
                return process::ExitCode(14)!;
            }
        },
        error! => {
            _ = error;
            return process::ExitCode(15)!;
        },
    }
    if conversionCount != 0 {
        return process::ExitCode(16)!;
    }
    match propagateLarge(false) {
        !value => {
            _ = value;
            return process::ExitCode(17)!;
        },
        TargetError::Converted! => {},
        error! => {
            _ = error;
            return process::ExitCode(18)!;
        },
    }
    if conversionCount != 1 {
        return process::ExitCode(19)!;
    }
    match propagateLargeOptional(true) {
        ?value => {
            if value[0] != 9 or value[63] != 9 {
                return process::ExitCode(20)!;
            }
        },
        null => return process::ExitCode(21)!,
    }
    match propagateLargeOptional(false) {
        ?value => {
            _ = value;
            return process::ExitCode(22)!;
        },
        null => {},
    }
    !()
}
"#,
    )
    .expect("write IntoError propagation source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit IntoError propagation executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run IntoError propagation executable");
    assert_eq!(status.code(), Some(0));
}
