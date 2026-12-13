// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn emit_exe_std_cmp_max_is_generic() {
    let root = temp_dir("emit_exe_std_cmp_max_is_generic");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::cmp;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if cmp::max(3i32, 7i32) != 7i32 {
        return process::ExitCode(1)!;
    }
    if cmp::min(3i32, 7i32) != 3i32 {
        return process::ExitCode(4)!;
    }
    if cmp::max(12usize, 5usize) != 12usize {
        return process::ExitCode(2)!;
    }
    if cmp::min(12usize, 5usize) != 5usize {
        return process::ExitCode(5)!;
    }
    if cmp::max(9u64, 9u64) != 9u64 {
        return process::ExitCode(3)!;
    }
    if cmp::min(9u64, 9u64) != 9u64 {
        return process::ExitCode(6)!;
    }
    !()
}
"#,
    )
    .expect("write cmp max source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- cmp max");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted cmp max executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn emit_exe_std_tuples_and_arrays_compare_element_by_element() {
    let root = temp_dir("emit_exe_std_tuples_and_arrays_compare_element_by_element");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    // No `using std::cmp;`: the implementations apply wherever `Eq` is visible.
    std::fs::write(
        &main,
        r#"
using std::process;

enum Color {
    Red,
    Green,
}

fun check(condition: bool, code: i32) process::ExitCode!() {
    if not condition {
        return process::ExitCode(code)!;
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    let pair: (u8, bool) = (1, true);
    check(pair == (1, true), 1).?;
    check((1, true) == pair, 2).?;
    check(pair != (1, false), 3).?;
    check(() == (), 4).?;
    check((5,) == (5,), 5).?;
    let wide: (u8, i16, u32, i64, char, bool, Color, usize) = (1, -2, 3, -4, 'e', true, .Green, 8);
    check(wide == (1, -2, 3, -4, 'e', true, .Green, 8), 6).?;
    check(wide != (1, -2, 3, -4, 'e', true, .Red, 8), 7).?;

    let bytes: [u8; 3] = [1, 2, 3];
    check(bytes == [1, 2, 3], 8).?;
    check(bytes != [1, 2, 4], 9).?;
    check([0u8; 3] != bytes, 10).?;
    let grid: [[u16; 2]; 2] = [[1, 2], [3, 4]];
    check(grid == [[1, 2], [3, 4]], 11).?;
    let empty: [u8; 0] = [];
    check(empty == [], 12).?;

    let nested: ((u8, [u8; 2]), ?(u16, u16)) = ((1, [2, 3]), ?(4, 5));
    check(nested == ((1, [2, 3]), ?(4, 5)), 13).?;
    check(nested != ((1, [2, 3]), null), 14).?;

    // A literal branch takes its type from the other branch.
    let other = init.args().len() > 100;
    let chosen = if other { (7, false) } else { pair };
    check(chosen == pair, 15).?;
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
        .output_timeout_for_build("run nia emit --exe tuple and array equality");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}

#[test]
fn check_rejects_tuple_and_array_equality_without_element_equality() {
    let root = temp_dir("check_rejects_tuple_and_array_equality_without_element_equality");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Point {
    x: i32,
}

fun sameTuple(a: (i32, Point), b: (i32, Point)) bool {
    a == b
}

fun sameArray(a: [Point; 2], b: [Point; 2]) bool {
    a == b
}

fun main() i32 {
    0
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check on tuple and array equality");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "stderr:\n{stderr}");
    assert!(
        stderr.contains("(i32, Point): Eq[(i32, Point)]")
            && stderr.contains("[Point; 2]: Eq[[Point; 2]]"),
        "stderr:\n{stderr}"
    );
}
