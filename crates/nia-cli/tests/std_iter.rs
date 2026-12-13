// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn emit_exe_accepts_signed_integer_minimum_literals() {
    let root = temp_dir("emit_exe_accepts_signed_integer_minimum_literals");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let min32: i32 = -2147483648i32;
    let min64: i64 = -9223372036854775808i64;
    if min32 != i32::MIN or min64 != i64::MIN {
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
        .output_timeout_for_build("run nia emit signed integer minimum literals");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_for_each_accepts_borrowed_closure() {
    let root = temp_dir("emit_exe_std_iterator_for_each_accepts_borrowed_closure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

static mut invocationCount: i32 = 0;
static mut total: i32 = 0;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let offset = 1;
    (1..5).iter().forEach(&\[offset] value: i32 -> {
        invocationCount += 1;
        total += value + offset;
    });
    (1..3).iter().forEach(&\value: i32 -> {
        invocationCount += 1;
        total += value;
    });
    let mut values: [i32; 3] = [1, 2, 3];
    (&mut values).iterMut().forEach(&\value: &mut i32 -> {
        value.* += 1;
    });
    if invocationCount != 6 or total != 17
        or values[0] != 2 or values[1] != 3 or values[2] != 4
    {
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
        .output_timeout_for_build("run nia emit --exe std iterator forEach");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_map_lazily_transforms_items() {
    let root = temp_dir("emit_exe_std_iterator_map_lazily_transforms_items");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

fun square(value: i32) i32 { value * value }

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut squares = (1..5).iter().map(square);
    match squares.next() {
        ?value => if value != 1 { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    let sum = squares.fold(0, &\acc, value -> acc + value);
    if sum != 29 { return process::ExitCode(3)!; }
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
        .output_timeout_for_build("run nia emit --exe lazy iterator map");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_map_is_lazy_and_infers_closure_output() {
    let root = temp_dir("emit_exe_std_iterator_map_is_lazy_and_infers_closure_output");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

static mut mappedCount: i32 = 0;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let offset: i64 = 1;
    let mut incremented = (1..4).iter().map(\[offset] value: i32 -> {
        mappedCount += 1;
        value as i64 + offset
    });
    if mappedCount != 0 { return process::ExitCode(1)!; }
    match incremented.next() {
        ?value => if value != 2 { return process::ExitCode(2)!; },
        null => return process::ExitCode(3)!,
    }
    if mappedCount != 1 { return process::ExitCode(4)!; }
    let rest = incremented.fold(0i64, &\acc, value -> acc + value);
    if rest != 7 or mappedCount != 3 { return process::ExitCode(5)!; }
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
        .output_timeout_for_build("run nia emit --exe lazy map closure");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_fold_accepts_capturing_borrowed_closure() {
    let root = temp_dir("emit_exe_std_iterator_fold_accepts_capturing_borrowed_closure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let offset = 1;
    let total = (1..5).iter().fold(0, &\[offset] acc: i32, value: i32 -> {
        acc + value + offset
    });
    let summary = (1..5).iter().fold((0, 0), &\state: (i32, i32), value: i32 -> {
        (state.0 + value, state.1 + 1)
    });
    let prefix = (1..6).iter().take(3).fold(0, &\acc: i32, value: i32 -> {
        acc + value
    });
    if total != 14 or summary.0 != 10 or summary.1 != 4 or prefix != 6 {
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
        .output_timeout_for_build("run nia emit --exe std iterator fold");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_accepts_implicit_inline_callable_views() {
    let root = temp_dir("emit_exe_std_iterator_accepts_implicit_inline_callable_views");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let sum = (1..5).iter().fold(0, \acc, value -> acc + value);
    let target = 4;
    let index = (1..6).iter().position(\[target] value: i32 -> value == target);
    match index {
        ?found => if found != 3 { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    if sum != 10 { return process::ExitCode(3)!; }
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
        .output_timeout_for_build("run nia emit -- implicit inline callable views");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_callbacks_infer_projected_item_parameters() {
    let root = temp_dir("emit_exe_std_iterator_callbacks_infer_projected_item_parameters");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    // The range provider is loaded by builtin-trait demand, while `fold` is
    // an extension method and therefore remains explicitly imported.
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let squares = (1..5).iter().fold(0, &\acc, value -> acc + value * value);
    let add = \acc: i32, value: i32 -> acc + value;
    let sum = (1..5).iter().fold(0, &add);
    let inclusive = (1..=4).iter().fold(0, &\acc: i32, value -> acc + value);
    let wide = (1u64..4).iter().fold(0u64, &\acc, value -> acc + value);
    let prefix = (1..100).iter().take(3).fold(0, &\acc, value -> acc + value);
    let values: [i32; 3] = [1, 2, 3];
    let addItem = \acc: i32, value: &i32 -> acc + value.*;
    let sliceSum = (&values).iter().fold(0, &addItem);
    let sliceSquares = (&values).iter().fold(0, &\acc, value -> acc + value.* * value.*);
    let mut seen = 0;
    (1..4).iter().forEach(&\[&mut seen] value -> {
        seen.* += value;
    });
    if squares != 30 or sum != 10 or inclusive != 10 or wide != 6 or prefix != 6 or seen != 6
        or sliceSum != 6 or sliceSquares != 14
    {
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
        .output_timeout_for_build("run nia emit --exe std iterator callback inference");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn check_rejects_callable_view_stored_through_parameter_field() {
    let root = temp_dir("check_rejects_callable_view_stored_through_parameter_field");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::process;

struct Holder { callback: &Fun(i32) i32 }

fun retain(holder: &mut Holder) () {
    let callback = \value: i32 -> value;
    holder.callback = &callback;
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut holder = Holder { callback: &\value: i32 -> value };
    retain(&mut holder);
    !()
}
"#,
    )
    .expect("write closure escape source");

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("reject callable view stored through parameter field");
    assert!(
        !output.status.success(),
        "expected closure escape rejection"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("stack-backed callable view cannot be stored outside its local frame"),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn emit_exe_std_iterator_try_fold_preserves_error_and_stops_consuming() {
    let root = temp_dir("emit_exe_std_iterator_try_fold_preserves_error_and_stops_consuming");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::error;
using std::builtin;
using std::iter;
using std::process;

enum FoldError: i32 {
    Rejected = 7,
    _,
}

extend FoldError : builtin::IntoError[process::ExitCode] {
    const fun intoError(self) process::ExitCode {
        match self {
            FoldError::Rejected => {},
            _ => {},
        }
        process::ExitCode(9)
    }
}

static mut invocationCount: i32 = 0;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let offset = 1;
    let folded: FoldError!(i32, i32) = (1..5).iter().tryFold(
        (0, 0),
        &\[offset] state: (i32, i32), value: i32 -> {
            invocationCount += 1;
            !(state.0 + value + offset, state.1 + 1)
        },
    );
    let summary = folded.?;
    if summary.0 != 14 or summary.1 != 4 or invocationCount != 4 {
        return process::ExitCode(1)!;
    }

    invocationCount = 0;
    let failed = (1..6).iter().tryFold(
        0,
        &\sum: i32, value: i32 -> {
            invocationCount += 1;
            if value == 3 {
                FoldError::Rejected!
            } else {
                !(sum + value)
            }
        },
    );
    match failed {
        !value => {
            _ = value;
            return process::ExitCode(2)!;
        },
        FoldError::Rejected! => {},
        error! => {
            _ = error;
            return process::ExitCode(3)!;
        },
    }
    if invocationCount != 3 {
        return process::ExitCode(4)!;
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
        .output_timeout_for_build("run nia emit --exe std iterator tryFold");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_position_consumes_items_with_borrowed_predicate() {
    let root = temp_dir("emit_exe_std_iterator_position_consumes_items_with_borrowed_predicate");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

static mut predicateCount: i32 = 0;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let target = 4;
    let index = (1..6).iter().position(&\[target] value: i32 -> {
        predicateCount += 1;
        value == target
    });
    match index {
        ?found => if found != 3 {
            return process::ExitCode(1)!;
        },
        null => return process::ExitCode(2)!,
    }
    let missing = (1..4).iter().position(&\value: i32 -> {
        predicateCount += 1;
        value == 9
    });
    match missing {
        ?_ => return process::ExitCode(3)!,
        null => {},
    }
    if predicateCount != 7 {
        return process::ExitCode(4)!;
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
        .output_timeout_for_build("run nia emit --exe std iterator position");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_range_types_expose_canonical_constructors() {
    let root = temp_dir("emit_exe_std_range_types_expose_canonical_constructors");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

struct Counter {
    value: i32,
}

extend Counter : iter::Step {
    fun forwardChecked(self) ?Counter {
        if self.value == 5 { null } else { ?Counter { value: self.value + 1 } }
    }
}

extend Counter : iter::StepBack {
    fun backwardChecked(self) ?Counter {
        if self.value == 0 { null } else { ?Counter { value: self.value - 1 } }
    }
}

extend Counter : Eq[Counter] {
    fun eq(self, other: Counter) bool { self.value == other.value }
    fun ne(self, other: Counter) bool { self.value != other.value }
}

extend Counter : Ord[Counter] {
    fun lt(self, other: Counter) bool { self.value < other.value }
    fun le(self, other: Counter) bool { self.value <= other.value }
    fun gt(self, other: Counter) bool { self.value > other.value }
    fun ge(self, other: Counter) bool { self.value >= other.value }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    let mut half = iter::Range[Counter]::init(
        Counter { value: 1 },
        Counter { value: 4 },
    );
    match half.next() {
        ?value => if value.value != 1 { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    match half.nextBack() {
        ?value => if value.value != 3 { return process::ExitCode(3)!; },
        null => return process::ExitCode(4)!,
    }
    match half.next() {
        ?value => if value.value != 2 { return process::ExitCode(5)!; },
        null => return process::ExitCode(6)!,
    }
    if half.next() is ?_ { return process::ExitCode(7)!; }

    let mut inclusive = iter::RangeInclusive[Counter]::init(
        Counter { value: 2 },
        Counter { value: 3 },
    );
    match inclusive.nextBack() {
        ?value => if value.value != 3 { return process::ExitCode(8)!; },
        null => return process::ExitCode(9)!,
    }
    match inclusive.next() {
        ?value => if value.value != 2 { return process::ExitCode(10)!; },
        null => return process::ExitCode(11)!,
    }
    if inclusive.next() is ?_ { return process::ExitCode(12)!; }

    let mut empty = iter::RangeInclusive[Counter]::init(
        Counter { value: 4 },
        Counter { value: 3 },
    );
    if empty.next() is ?_ { return process::ExitCode(13)!; }

    let mut from = iter::RangeFrom[Counter]::init(Counter { value: 5 });
    match from.next() {
        ?value => if value.value != 5 { return process::ExitCode(14)!; },
        null => return process::ExitCode(15)!,
    }
    if from.next() is ?_ { return process::ExitCode(16)!; }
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
        .output_timeout_for_build("run nia emit --exe std range constructors");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_ranges_stop_when_custom_steps_cross_bounds() {
    let root = temp_dir("emit_exe_std_ranges_stop_when_custom_steps_cross_bounds");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;

struct Stride {
    value: i32,
}

extend Stride : iter::Step {
    fun forwardChecked(self) ?Stride {
        if self.value == 8 {
            ?self
        } else if self.value >= 9 {
            null
        } else {
            ?Stride { value: self.value + 2 }
        }
    }
}

extend Stride : iter::StepBack {
    fun backwardChecked(self) ?Stride {
        if self.value == 7 {
            ?self
        } else if self.value <= -3 {
            null
        } else {
            ?Stride { value: self.value - 2 }
        }
    }
}

extend Stride : Eq[Stride] {
    fun eq(self, other: Stride) bool { self.value == other.value }
    fun ne(self, other: Stride) bool { self.value != other.value }
}

extend Stride : Ord[Stride] {
    fun lt(self, other: Stride) bool { self.value < other.value }
    fun le(self, other: Stride) bool { self.value <= other.value }
    fun gt(self, other: Stride) bool { self.value > other.value }
    fun ge(self, other: Stride) bool { self.value >= other.value }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    let mut forward = iter::Range[Stride]::init(
        Stride { value: 0 },
        Stride { value: 5 },
    );
    match forward.next() {
        ?value => if value.value != 0 { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    match forward.next() {
        ?value => if value.value != 2 { return process::ExitCode(3)!; },
        null => return process::ExitCode(4)!,
    }
    match forward.next() {
        ?value => if value.value != 4 { return process::ExitCode(5)!; },
        null => return process::ExitCode(6)!,
    }
    if forward.next() is ?_ { return process::ExitCode(7)!; }
    if forward.start().value != 5 or forward.end().value != 5 {
        return process::ExitCode(8)!;
    }

    let mut backward = iter::Range[Stride]::init(
        Stride { value: 0 },
        Stride { value: 5 },
    );
    match backward.nextBack() {
        ?value => if value.value != 3 { return process::ExitCode(9)!; },
        null => return process::ExitCode(10)!,
    }
    match backward.nextBack() {
        ?value => if value.value != 1 { return process::ExitCode(11)!; },
        null => return process::ExitCode(12)!,
    }
    if backward.nextBack() is ?_ { return process::ExitCode(13)!; }
    if backward.start().value != 0 or backward.end().value != 0 {
        return process::ExitCode(14)!;
    }

    let mut inclusive = iter::RangeInclusive[Stride]::init(
        Stride { value: 0 },
        Stride { value: 5 },
    );
    match inclusive.next() {
        ?value => if value.value != 0 { return process::ExitCode(15)!; },
        null => return process::ExitCode(16)!,
    }
    match inclusive.next() {
        ?value => if value.value != 2 { return process::ExitCode(17)!; },
        null => return process::ExitCode(18)!,
    }
    match inclusive.next() {
        ?value => if value.value != 4 { return process::ExitCode(19)!; },
        null => return process::ExitCode(20)!,
    }
    if inclusive.next() is ?_ { return process::ExitCode(21)!; }

    let mut inclusiveBack = iter::RangeInclusive[Stride]::init(
        Stride { value: 0 },
        Stride { value: 5 },
    );
    match inclusiveBack.nextBack() {
        ?value => if value.value != 5 { return process::ExitCode(22)!; },
        null => return process::ExitCode(23)!,
    }
    match inclusiveBack.nextBack() {
        ?value => if value.value != 3 { return process::ExitCode(24)!; },
        null => return process::ExitCode(25)!,
    }
    match inclusiveBack.nextBack() {
        ?value => if value.value != 1 { return process::ExitCode(26)!; },
        null => return process::ExitCode(27)!,
    }
    if inclusiveBack.nextBack() is ?_ { return process::ExitCode(28)!; }

    let mut mixed = iter::RangeInclusive[Stride]::init(
        Stride { value: 0 },
        Stride { value: 5 },
    );
    match mixed.next() {
        ?value => if value.value != 0 { return process::ExitCode(29)!; },
        null => return process::ExitCode(30)!,
    }
    match mixed.nextBack() {
        ?value => if value.value != 5 { return process::ExitCode(31)!; },
        null => return process::ExitCode(32)!,
    }
    match mixed.next() {
        ?value => if value.value != 2 { return process::ExitCode(33)!; },
        null => return process::ExitCode(34)!,
    }
    if mixed.nextBack() is ?_ { return process::ExitCode(35)!; }

    let mut stalled = iter::RangeInclusive[Stride]::init(
        Stride { value: 8 },
        Stride { value: 9 },
    );
    match stalled.next() {
        ?value => if value.value != 8 { return process::ExitCode(36)!; },
        null => return process::ExitCode(37)!,
    }
    if stalled.next() is ?_ { return process::ExitCode(38)!; }

    let mut stalledBack = iter::Range[Stride]::init(
        Stride { value: 0 },
        Stride { value: 7 },
    );
    if stalledBack.nextBack() is ?_ { return process::ExitCode(39)!; }

    let mut absentBack = iter::Range[Stride]::init(
        Stride { value: -5 },
        Stride { value: -3 },
    );
    if absentBack.nextBack() is ?_ { return process::ExitCode(40)!; }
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
        .output_timeout_for_build("run nia emit --exe custom range steps");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_u128_ranges_cover_integer_endpoints() {
    let root = temp_dir("emit_exe_std_u128_ranges_cover_integer_endpoints");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let first = u128::MAX - 2u128;

    let mut half = iter::Range[u128]::init(first, u128::MAX);
    match half.next() {
        ?value => if value != first { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    match half.nextBack() {
        ?value => if value != u128::MAX - 1u128 { return process::ExitCode(3)!; },
        null => return process::ExitCode(4)!,
    }
    if half.next() is ?_ { return process::ExitCode(5)!; }

    let mut inclusive = (first..=u128::MAX).iter();
    match inclusive.nextBack() {
        ?value => if value != u128::MAX { return process::ExitCode(6)!; },
        null => return process::ExitCode(7)!,
    }
    match inclusive.next() {
        ?value => if value != first { return process::ExitCode(8)!; },
        null => return process::ExitCode(9)!,
    }
    match inclusive.next() {
        ?value => if value != u128::MAX - 1u128 { return process::ExitCode(10)!; },
        null => return process::ExitCode(11)!,
    }
    if inclusive.next() is ?_ { return process::ExitCode(12)!; }

    let mut from = iter::RangeFrom[u128]::init(u128::MAX);
    match from.next() {
        ?value => if value != u128::MAX { return process::ExitCode(13)!; },
        null => return process::ExitCode(14)!,
    }
    if from.next() is ?_ { return process::ExitCode(15)!; }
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
        .output_timeout_for_build("run nia emit --exe u128 ranges");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_owned_iterator_adapters_expose_constructors() {
    let root = temp_dir("emit_exe_std_owned_iterator_adapters_expose_constructors");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    let mut take = iter::Take[iter::Range[i32]]::init(
        iter::Range[i32]::init(1, 5),
        2,
    );
    match take.next() {
        ?value => if value != 1 { return process::ExitCode(1)!; },
        null => return process::ExitCode(2)!,
    }
    match take.next() {
        ?value => if value != 2 { return process::ExitCode(3)!; },
        null => return process::ExitCode(4)!,
    }
    if take.next() is ?_ { return process::ExitCode(5)!; }

    let mut rev = iter::Rev[iter::RangeInclusive[i32]]::init(
        iter::RangeInclusive[i32]::init(1, 3),
    );
    match rev.next() {
        ?value => if value != 3 { return process::ExitCode(6)!; },
        null => return process::ExitCode(7)!,
    }
    match rev.nextBack() {
        ?value => if value != 1 { return process::ExitCode(8)!; },
        null => return process::ExitCode(9)!,
    }
    match rev.next() {
        ?value => if value != 2 { return process::ExitCode(10)!; },
        null => return process::ExitCode(11)!,
    }
    if rev.next() is ?_ { return process::ExitCode(12)!; }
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
        .output_timeout_for_build("run nia emit --exe owned iterator constructors");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_adapters_compose_and_consume() {
    let root = temp_dir("emit_exe_std_iterator_adapters_compose_and_consume");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::option;
using std::process;
using std::slice;

static mut tested: i32 = 0;

fun some(value: ?i32, expected: i32) bool {
    if value is ?actual {
        return actual == expected;
    }
    false
}

fun check(condition: bool, code: i32) process::ExitCode!() {
    if not condition {
        return process::ExitCode(code)!;
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let values = [3, 1, 4, 1, 5, 9, 2, 6];
    let items = &values[..];

    let evenSum = items.iter().filter(\x -> x.* % 2 == 0).fold(0, &\total, x -> total + x.*);
    check(evenSum == 12, 1).?;
    let squares = items.iter().filterMap(\x -> if x.* > 4 { ?(x.* * x.*) } else { null })
        .fold(0, &\total, x -> total + x);
    check(squares == 25 + 81 + 36, 2).?;

    let mut positions: usize = 0;
    for (index, &value) in items.iter().enumerate() {
        if value == 1 {
            positions += index;
        }
    }
    check(positions == 1 + 3, 3).?;

    let names = ["a", "b", "c"];
    let mut zipped = 0;
    for (&value, name) in items.iter().zip((&names[..]).iter()) {
        _ = name;
        zipped += value;
    }
    check(zipped == 3 + 1 + 4, 4).?;

    let chained = (0..3).iter().chain((10..12).iter()).fold(0, &\total, x -> total + x);
    check(chained == 0 + 1 + 2 + 10 + 11, 5).?;
    check((0..10).iter().skip(7).count() == 3, 6).?;
    check((0..10).iter().stepBy(3).fold(0, &\total, x -> total + x) == 0 + 3 + 6 + 9, 7).?;
    check(items.iter().takeWhile(\x -> x.* < 5).count() == 4, 8).?;
    check(items.iter().skipWhile(\x -> x.* < 5).count() == 4, 9).?;
    check(some((0..10).iter().take(3).last(), 2), 10).?;

    check(items.iter().any(&\x -> x.* == 9), 11).?;
    check(not items.iter().any(&\x -> x.* == 7), 12).?;
    check(items.iter().all(&\x -> x.* > 0), 13).?;
    check((0..0).iter().all(&\x -> x > 5), 14).?;
    check(some(items.iter().find(&\x -> x.* > 4).map(\x -> x.*), 5), 15).?;
    check(some(items.iter().findMap(&\x -> if x.* > 5 { ?(x.* * 10) } else { null }), 90), 16).?;
    check(some((0..10).iter().nth(4), 4), 17).?;
    check(some((0..10).iter().last(), 9), 18).?;
    check(not (0..0).iter().last().isPresent(), 19).?;
    let position = items.iter().position(&\x -> x.* == 4);
    check(if position is ?index { index == 2 } else { false }, 20).?;

    // Map and Filter keep their source's double-endedness.
    check((0..10).iter().filter(\x -> x % 3 == 0).rev().fold(0, &\total, x -> total * 10 + x) == 9630, 21).?;
    check(items.iter().map(\x -> x.* + 1).rev().fold(0, &\total, x -> total * 10 + x) == 74062524, 22).?;
    check(some(items.iter().map(\x -> x.*).min(), 1), 23).?;
    check(some(items.iter().map(\x -> x.*).max(), 9), 24).?;
    check(some(items.iter().copied().min(), 1), 25).?;
    check(items.iter().copied().rev().fold(0, &\total, x -> total * 10 + x) == 62951413, 26).?;

    // Adapters are lazy: the predicate runs only as items are pulled.
    let mut large = items.iter().filter(\x -> {
        tested += 1;
        x.* > 4
    });
    check(tested == 0, 27).?;
    check(some(large.next().map(\x -> x.*), 5), 28).?;
    check(tested == 5, 29).?;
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
        .output_timeout_for_build("run nia emit --exe iterator adapters");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_iterator_bounds_bind_the_supertrait_item() {
    let root = temp_dir("emit_exe_std_iterator_bounds_bind_the_supertrait_item");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    // `T` is determined only by the binding of `Iterator`'s `Item`, which
    // needs the slice iterator's implementation loaded on demand.
    std::fs::write(
        &main,
        r#"
using std::iter;
using std::process;
using std::slice;

fun lastOf[I, T](items: I) ?T
where I: iter::DoubleEndedIterator[[Self as Iterator]::Item = &T], T: Sized
{
    let mut items = items;
    if items.nextBack() is ?item { ?item.* } else { null }
}

fun firstOf[I, T](items: I) ?T
where I: iter::DoubleEndedIterator + Iterator[Item = &T], T: Sized
{
    let mut items = items;
    if items.next() is ?item { ?item.* } else { null }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let values = [3, 1, 4];
    if lastOf((&values[..]).iter()) != ?4 { return process::ExitCode(1)!; }
    if firstOf((&values[..]).iter()) != ?3 { return process::ExitCode(2)!; }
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
        .output_timeout_for_build("run nia emit --exe supertrait item bounds");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}
