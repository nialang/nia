// SPDX-License-Identifier: GPL-3.0-or-later
//! Values that live in memory (structs, tuples, arrays, optionals, error
//! unions, and enums with payloads) keep value semantics however they are
//! built, copied, passed, and returned, at every optimization level.

use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

fn run_at_each_level(name: &str, source: &str) {
    let root = temp_dir(name);
    let main = root.join("main.nia");
    std::fs::write(&main, source).expect("write executable source");
    for level in ["-O0", "-O2"] {
        let exe = root.join(format!(
            "main{}{}",
            level.trim_start_matches('-'),
            std::env::consts::EXE_SUFFIX
        ));
        let output = support::nia_command()
            .arg(level)
            .args(["emit", "--exe"])
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build("emit aggregate executable");
        assert!(
            output.status.success(),
            "{level} stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = Command::new(&exe).status_timeout("run aggregate executable");
        assert_eq!(status.code(), Some(0), "{level}");
    }
}

#[test]
fn emit_exe_assignments_read_their_source_before_writing() {
    run_at_each_level(
        "emit_exe_assignments_read_their_source_before_writing",
        r#"
using std::process;

struct Pair {
    a: u64,
    b: u64,
    pad: [u64; 4],
}

fun swapped(p: &Pair) Pair {
    Pair { a: p.b, b: p.a, pad: p.pad }
}

fun bumped(p: &mut Pair) usize {
    p.a += 10;
    1
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    // The callee reads `s` while building its result.
    let mut s = Pair { a: 1, b: 2, pad: [0; 4] };
    s = swapped(&s);
    if s.a != 2 or s.b != 1 {
        return process::ExitCode(1)!;
    }
    // The literal reads `t.a` after it would have written it.
    let mut t = Pair { a: 1, b: 2, pad: [0; 4] };
    t = Pair { a: t.b, b: t.a, pad: t.pad };
    if t.a != 2 or t.b != 1 {
        return process::ExitCode(2)!;
    }
    // The right-hand side is read before the index changes it.
    let mut source = Pair { a: 5, b: 6, pad: [0; 4] };
    let mut slots = [Pair { a: 0, b: 0, pad: [0; 4] }; 2];
    slots[bumped(&mut source)] = source;
    if slots[1].a != 5 or source.a != 15 {
        return process::ExitCode(3)!;
    }
    // A copy is independent of its source.
    let mut copy = slots[1];
    copy.b = 60;
    if slots[1].b != 6 or copy.b != 60 {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_arguments_and_results_are_copies() {
    run_at_each_level(
        "emit_exe_arguments_and_results_are_copies",
        r#"
using std::process;

struct Big {
    words: [u64; 1000],
    tag: u64,
}

fun first_word(big: Big) u64 {
    big.words[0] + big.tag
}

fun both(before: Big, after: u64) u64 {
    before.tag * 100 + after
}

fun retag(big: &mut Big, tag: u64) u64 {
    big.tag = tag;
    tag
}

fun made(seed: u64) Big {
    Big { words: [seed; 1000], tag: seed + 1 }
}

fun maybe(present: bool) ?Big {
    if present { ?made(3) } else { null }
}

fun relayed(present: bool) ?Big {
    let big = maybe(present).?;
    ?big
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    // An 8 KB argument copied on every iteration must not grow the stack.
    let big = made(1);
    let mut total: u64 = 0;
    let mut round: u64 = 0;
    while round < 100000 {
        total += first_word(big);
        round += 1;
    }
    if total != 300000 {
        return process::ExitCode(1)!;
    }
    // The first argument is copied before the second changes its source.
    let mut changing = made(4);
    if both(changing, retag(&mut changing, 9)) != 509 or changing.tag != 9 {
        return process::ExitCode(2)!;
    }
    // Optional results propagate through `.?` with their payload intact.
    if relayed(true) is ?found {
        if found.words[999] != 3 or found.tag != 4 {
            return process::ExitCode(3)!;
        }
    } else {
        return process::ExitCode(4)!;
    }
    if relayed(false) is ?_ {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_deferred_code_runs_after_the_result_is_built() {
    run_at_each_level(
        "emit_exe_deferred_code_runs_after_the_result_is_built",
        r#"
using std::process;

struct Report {
    count: u64,
    marks: [u8; 32],
}

fun counted() Report {
    let mut count: u64 = 1;
    defer count = 100;
    Report { count: count, marks: [7; 32] }
}

fun overridden() Report {
    defer {
        return Report { count: 2, marks: [0; 32] };
    };
    Report { count: 1, marks: [1; 32] }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let report = counted();
    if report.count != 1 or report.marks[31] != 7 {
        return process::ExitCode(1)!;
    }
    let replaced = overridden();
    if replaced.count != 2 or replaced.marks[0] != 0 {
        return process::ExitCode(2)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_static_temporaries_live_as_long_as_the_program() {
    run_at_each_level(
        "emit_exe_static_temporaries_live_as_long_as_the_program",
        r#"
using std::process;

const limit: i32 = 7;

fun twice(value: i32) i32 {
    value * 2
}

struct Entry {
    name: &[char],
    bytes: &[u8],
    value: &i32,
}

static names: [&[char]; 3] = ["alpha", "\u{3b2}eta", ""];
static table: [(&[char], u64); 2] = [("a/b", 3), ("c", 0)];
static entries: [Entry; 2] = [
    Entry { name: "one", bytes: b"\x01\x02", value: &limit },
    Entry { name: "two", bytes: b"", value: &41 },
];
static nested: &[&[char]] = &["x", "yz"];
static first: &mut [i32] = &mut [1, 2];
static second: &mut [i32] = &mut [1, 2];
static calls: &[&fun(i32) i32] = &[twice];
static backing: [u8; 3] = [9, 8, 7];
static whole: &[u8] = backing;

fun inner() &[char] {
    static words: [&[char]; 2] = ["in", "fn"];
    words[1]
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if names[0].len() != 5 or names[1][0] != '\u{3b2}' or names[2].len() != 0 {
        return process::ExitCode(1)!;
    }
    if table[0].0[1] != '/' or table[0].1 != 3 or table[1].0.len() != 1 {
        return process::ExitCode(2)!;
    }
    if entries[0].name[2] != 'e' or entries[0].bytes[1] != 2 or entries[0].value.* != 7 {
        return process::ExitCode(3)!;
    }
    if entries[1].bytes.len() != 0 or entries[1].value.* != 41 {
        return process::ExitCode(4)!;
    }
    if nested.len() != 2 or nested[1][1] != 'z' {
        return process::ExitCode(5)!;
    }
    // Each `&mut` temporary is storage of its own.
    first[0] = 10;
    if first[0] != 10 or second[0] != 1 {
        return process::ExitCode(6)!;
    }
    if calls[0](5) != 10 or whole.len() != 3 or whole[2] != 7 or inner()[0] != 'f' {
        return process::ExitCode(7)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_literal_arrays_are_fresh_copies() {
    run_at_each_level(
        "emit_exe_literal_arrays_are_fresh_copies",
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut word = "abc";
    let other = "abc";
    word[0] = 'x';
    if word[0] != 'x' or other[0] != 'a' or word[2] != 'c' {
        return process::ExitCode(1)!;
    }
    let mut bytes = b"hi";
    bytes[1] = b'o';
    if bytes[1] != b'o' {
        return process::ExitCode(2)!;
    }
    let zeros: [u32; 64] = [0; 64];
    let sevens: [u8; 9] = [7; 9];
    let mut seed: u16 = 300;
    let repeated: [u16; 5] = [seed; 5];
    seed = 1;
    if zeros[63] != 0 or sevens[8] != 7 or repeated[4] != 300 or seed != 1 {
        return process::ExitCode(3)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_arrays_without_storage_index_like_other_arrays() {
    // A zero-length array and an array of zero-sized elements occupy no
    // storage, yet index, build, and loop like any array.
    run_at_each_level(
        "emit_exe_arrays_without_storage_index_like_other_arrays",
        r#"
using std::process;

struct Unit {}

fun pick(units: [Unit; 3], index: usize) Unit {
    units[index]
}

fun sum(values: [u8; 0]) usize {
    let mut total: usize = 0;
    for index in 0..values.len() {
        total += values[index] as usize;
    }
    total
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let unit = Unit {};
    let mut units: [Unit; 3] = [unit, unit, unit];
    let repeated: [Unit; 4] = [unit; 4];
    units[1] = pick(units, 2);
    _ = repeated[3];
    let empty: [u8; 0] = [];
    if sum(empty) != 0 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_returned_locals_keep_value_semantics() {
    run_at_each_level(
        "emit_exe_returned_locals_keep_value_semantics",
        r#"
using std::process;

struct Big {
    words: [u64; 100],
    len: usize,
}

fun fill(big: &mut Big, seed: u64) () {
    big.words[99] = seed;
    big.len = 100;
}

// The returned local is written through a pointer before it is returned.
fun filled(seed: u64) Big {
    let mut big: Big;
    big.len = 0;
    fill(&mut big, seed);
    big
}

// Deferred code runs after the return has taken the value.
fun deferred(seed: u64) Big {
    let mut big = filled(seed);
    defer big.len = 7;
    big
}

// The result depends on the argument, which the caller assigns back to.
fun next(previous: &Big) Big {
    let mut big = previous.*;
    big.words[99] += 1;
    big
}

// Each iteration rebinds the returned local.
fun last(rounds: u64) Big {
    let mut round: u64 = 0;
    loop {
        let big = filled(round);
        round += 1;
        if round == rounds {
            return big;
        }
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let first = filled(5);
    if first.words[99] != 5 or first.len != 100 {
        return process::ExitCode(1)!;
    }
    let kept = deferred(6);
    if kept.words[99] != 6 or kept.len != 100 {
        return process::ExitCode(2)!;
    }
    let mut counter = filled(10);
    counter = next(&counter);
    counter = next(&counter);
    if counter.words[99] != 12 {
        return process::ExitCode(3)!;
    }
    if last(4).words[99] != 3 {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    );
}

#[test]
fn emit_exe_arrays_as_elements_of_slices_and_generic_containers() {
    run_at_each_level(
        "emit_exe_arrays_as_elements_of_slices_and_generic_containers",
        r#"
using std::mem;
using std::process;

fun run[T](ptr: &T, len: usize) &[T] {
    &ptr[0..len]
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let rows: [[u8; 3]; 2] = [[1, 2, 3], [4, 5, 6]];
    // A std generic instantiated with an array type written here: its
    // length expression belongs to this module.
    let mut total: u32 = 0;
    for &row in &rows[..] {
        total += row[2] as u32;
    }
    if total != 9 {
        return process::ExitCode(1)!;
    }
    let mut page: mem::PageAllocator = .init();
    let mut allocator: mem::GeneralPurposeAllocator = .init(page);
    defer _ = allocator.deinitWithoutLeakCheck();
    let mut list: std::ArrayList[[u8; 3]] = .init();
    defer _ = list.deinit(allocator);
    list.push(allocator, [7, 8, 9]).?;
    if list.asSlice()[0][1] != 8 {
        return process::ExitCode(2)!;
    }
    // A range over a pointer to an array is a run of whole arrays, written
    // directly or through a type parameter.
    let first = &rows[0];
    let direct: &[[u8; 3]] = &first[0..2];
    let generic: &[[u8; 3]] = run[[u8; 3]](first, 2);
    if direct[1][2] != 6 or generic[1][2] != 6 {
        return process::ExitCode(3)!;
    }
    // Converting it where a slice of its elements is expected views the
    // array's own elements.
    let elements: &[u8] = first;
    if elements.len() != 3 or elements[2] != 3 {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    );
}

#[test]
fn cleanup_overrides_resume_the_remaining_lexical_chain() {
    run_at_each_level(
        "defer-exit-chain",
        r#"
using std::process;

fun cancelledReturn() i32 {
    defer {
        loop {
            defer { break; };
            return 1;
        }
    };
    42
}

fun cancelledAggregate() [i32;2] {
    defer {
        loop {
            defer { break; };
            return [1,2];
        }
    };
    [40,2]
}

fun onlyReturn() i32 { defer { return 42; }; }

fun overrideReturn() i32 {
    defer { return 42; };
    defer { return 1; };
    return 2;
}

fun overrideBreak() i32 {
    loop {
        defer { break; };
        defer { return 3; };
        continue;
    }
    42
}

fun overrideContinue() i32 {
    let mut i:i32=0;
    while i<2 {
        i+=1;
        defer { if i==1 { continue; } };
        return i;
    }
    0
}

fun nested(trace:&mut i32) i32 {
    defer { trace.* = trace.* * 10 + 1; };
    {
        defer { trace.* = trace.* * 10 + 2; };
        defer {
            defer { trace.* = trace.* * 10 + 3; };
            return 42;
        };
    }
    0
}

fun keepOuter(trace:&mut i32) i32 {
    defer { trace.* = trace.* * 10 + 1; };
    loop {
        defer { trace.* = trace.* * 10 + 2; };
        defer { break; };
        return 0;
    }
    trace.*
}

fun propagate(trace:&mut i32) ?i32 {
    defer { trace.*+=1; };
    let missing:?i32=null;
    defer _ = missing.?;
    ?42
}

pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    if cancelledReturn()!=42 { return process::ExitCode(9)!; }
    if cancelledAggregate()[0]!=40 { return process::ExitCode(10)!; }
    if onlyReturn()!=42 { return process::ExitCode(8)!; }
    if overrideReturn()!=42 { return process::ExitCode(1)!; }
    if overrideBreak()!=42 { return process::ExitCode(2)!; }
    if overrideContinue()!=2 { return process::ExitCode(3)!; }
    let mut trace:i32=0;
    if nested(&mut trace)!=42 or trace!=321 { return process::ExitCode(4)!; }
    trace=0;
    if keepOuter(&mut trace)!=2 or trace!=21 { return process::ExitCode(5)!; }
    trace=0;
    match propagate(&mut trace) {
        null => {},
        _ => return process::ExitCode(6)!,
    }
    if trace!=1 { return process::ExitCode(7)!; }
    process::ExitCode(0)!
}
"#,
    );
}
