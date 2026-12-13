// SPDX-License-Identifier: GPL-3.0-or-later
use std::{fmt::Write, fs, process::Command};

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, TestWorkload, test_dir};

#[test]
fn wide_shift_runtime_matches_every_limb_boundary_in_all_pipelines() {
    let root = test_dir("wide_shift_runtime");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    let values = [
        0,
        1,
        u128::MAX,
        1 << 127,
        (1 << 64) - 1,
        0x1234_5678_9abc_def0_fedc_ba98_7654_3210,
        0xfedc_ba98_7654_3210_1234_5678_9abc_def0,
    ];
    let counts = [
        0, 1, 31, 32, 33, 63, 64, 65, 95, 96, 97, 126, 127, 128, 129, 255,
    ];
    let mut source = format!(
        r#"
using std::process;

extern fun __ashlti3(value: u128, count: i32) u128;
extern fun __lshrti3(value: u128, count: i32) u128;
extern fun __ashrti3(value: i128, count: i32) i128;

pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    let cases: [(u128, i32, u128, u128, i128); {}] = [
"#,
        values.len() * counts.len()
    );
    for value in values {
        for count in counts {
            let (left, right, signed) = if count >= 128 {
                (0, 0, if (value >> 127) != 0 { -1 } else { 0 })
            } else {
                (value << count, value >> count, (value as i128) >> count)
            };
            writeln!(
                source,
                "        ({value}u128, {count}i32, {}u128, {}u128, {}i128),",
                left, right, signed,
            )
            .unwrap();
        }
    }
    source.push_str(
        r#"    ];
    for &(value, count, left, right, signed) in &cases[..] {
        if __ashlti3(value, count) != left {
            return process::ExitCode(1)!;
        }
        if __lshrti3(value, count) != right {
            return process::ExitCode(2)!;
        }
        if __ashrti3(value as i128, count) != signed {
            return process::ExitCode(3)!;
        }
    }
    !()
}
"#,
    );
    fs::write(&main, source).expect("write wide shift source");
    for options in [
        &["-O0", "--lto", "off"][..],
        &["-O1", "--lto", "off"],
        &["-O2", "--lto", "off"],
        &["-O3", "--lto", "off"],
        &["-Os", "--lto", "off"],
        &["-Oz", "--lto", "off"],
        &["-Oz", "--lto", "thin"],
        &["-Oz", "--lto", "full"],
    ] {
        let output = support::nia_command()
            .args(["emit", "--exe"])
            .args(options)
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build("emit wide shift runtime executable");
        assert!(
            output.status.success(),
            "{options:?}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(&exe).status_timeout("run wide shift runtime executable");
        assert_eq!(run.code(), Some(0), "{options:?}");
    }
}

// A Nia static library carries its own copy of the support routines, and an
// executable linking it pulls that copy in for a routine only the library
// uses (`__floattidf` here). Both copies define `memcpy`, so the link only
// succeeds because support routines yield to other definitions of their names.
#[test]
fn support_routines_of_a_linked_nia_static_library_coexist_with_the_programs() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("support_routines_of_two_images");
    fs::create_dir_all(root.join("src")).expect("create source directory");
    fs::write(
        root.join("src/wide.nia"),
        r#"struct Block {
    bytes: [u8; 4096],
}

pub extern fun wide_half(value: u64) f64 {
    ((value as i128) * -1) as f64 / -2.0
}

pub extern fun wide_fill(out: &mut [u8; 4096], value: u8) () {
    let block = Block { bytes: [value; 4096] };
    out.* = block.bytes;
}
"#,
    )
    .expect("write library source");
    fs::write(
        root.join("src/main.nia"),
        r#"using std::process;

extern fun wide_half(value: u64) f64;
extern fun wide_fill(out: &mut [u8; 4096], value: u8) ();

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut block: [u8; 4096] = [0; 4096];
    wide_fill(&mut block, 7);
    let copy = block;
    if wide_half(7) != 3.5 or copy[4095] != 7 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write program source");
    fs::write(
        root.join("build.nia"),
        r#"using std::build;
using std::fs;

pub fun build(b: &mut build::Build) build::Error!() {
    let wide = b.addModule(
        build::ModuleOptions::init(&"wide", fs::PathView::init(&"src/wide.nia")),
    ).?;
    let archive = b.addStaticArchive(build::StaticArchiveOptions::init(&"wide", wide)).?;
    _ = b.addEmitStaticArchiveStep(&"wide", archive).?;
    let app = b.addModule(
        build::ModuleOptions::init(&"app", fs::PathView::init(&"src/main.nia")),
    ).?;
    let archives = [archive];
    let exe = b.addExecutable(
        build::ExecutableOptions::init(&"app", app).withStaticArchives(&archives[..]),
    ).?;
    _ = b.addEmitExecutableStep(&"app", exe).?;
    _ = b.addRunExecutableStep(&"run", build::RunOptions::init(exe)).?;
    !()
}
"#,
    )
    .expect("write build script");

    let output = support::nia_command()
        .args(["build", "run", "--root"])
        .arg(&root)
        .output_timeout_for_build("link a Nia static library into a Nia executable");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// A program may define a support routine itself, as a C library may. The
// definition is present though only generated code calls it, private or not,
// and it takes precedence over the program's support routine in every
// pipeline.
#[test]
fn a_program_definition_of_a_support_routine_takes_precedence() {
    let root = test_dir("program_defined_support_routine");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &main,
        r#"using std::process;

static mut calls: usize = 0;

// Copies one byte at a time; every function is compiled without library
// builtins, so the loop does not become a call to the routine it implements.
fun copyBytes(dest: &mut u8, source: &u8, len: usize) () {
    calls += 1;
    let mut index: usize = 0;
    while index < len {
        (((dest as usize) + index) as &mut u8).* = (((source as usize) + index) as &u8).*;
        index += 1;
    }
}

extern fun memcpy(dest: &mut u8, source: &u8, len: usize) &mut u8 {
    copyBytes(dest, source, len);
    dest
}

extern fun memmove(dest: &mut u8, source: &u8, len: usize) &mut u8 {
    if (dest as usize) <= (source as usize) {
        copyBytes(dest, source, len);
    } else {
        calls += 1;
        let mut index = len;
        while index > 0 {
            index -= 1;
            (((dest as usize) + index) as &mut u8).* = (((source as usize) + index) as &u8).*;
        }
    }
    dest
}

struct Block {
    bytes: [u8; 4096],
}

@[inlineNever]
fun copyBlock(to: &mut Block, from: &Block) () {
    to.* = from.*;
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let source = Block { bytes: [7; 4096] };
    let mut target = Block { bytes: [0; 4096] };
    copyBlock(&mut target, &source);
    if calls == 0 or target.bytes[4095] != 7 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write program defining memcpy");
    for options in [
        &["-O0", "--lto", "off"][..],
        &["-O2", "--lto", "off"],
        &["-O2", "--lto", "thin"],
        &["-O2", "--lto", "full"],
    ] {
        let output = support::nia_command()
            .args(["emit", "--exe"])
            .args(options)
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build("emit a program defining memcpy");
        assert!(
            output.status.success(),
            "{options:?}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(&exe).status_timeout("run a program defining memcpy");
        assert_eq!(run.code(), Some(0), "{options:?}");
    }
}

// A dependency's module can provide a support routine. Importing the module is
// what makes its external symbols part of the program, even when no path names
// it, so that import is not reported unused.
#[test]
fn an_imported_module_provides_support_routines_without_being_named() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = test_dir("imported_support_routine_provider");
    let library = root.join("memlib");
    let app = root.join("app");
    fs::create_dir_all(library.join("lib")).expect("create library directory");
    fs::create_dir_all(app.join("src")).expect("create program directory");
    fs::write(
        library.join("nia.toml"),
        "[package]\nname = \"memlib\"\nnamespace = \"test\"\nversion = \"0.1.0\"\n\
         protocol-epoch = 4\n\n[library]\npath = \"lib/root.nia\"\n",
    )
    .expect("write library manifest");
    fs::write(
        library.join("lib/root.nia"),
        r#"// Fills instead of copying, so a program can tell this memcpy ran.
extern fun memcpy(dest: &mut u8, source: &u8, len: usize) &mut u8 {
    _ = source;
    let mut index: usize = 0;
    while index < len {
        (((dest as usize) + index) as &mut u8).* = 9;
        index += 1;
    }
    dest
}
"#,
    )
    .expect("write library source");
    fs::write(
        app.join("nia.toml"),
        "[package]\nname = \"app\"\nnamespace = \"test\"\nversion = \"0.1.0\"\n\
         protocol-epoch = 4\n\n[[executable]]\nname = \"app\"\npath = \"src/main.nia\"\n\n\
         [dependencies]\nmemlib = { path = \"../memlib\" }\n",
    )
    .expect("write program manifest");
    let main = app.join("src/main.nia");
    fs::write(
        &main,
        r#"using std::process;
using memlib;

struct Block {
    bytes: [u8; 4096],
}

@[inlineNever]
fun copyBlock(to: &mut Block, from: &Block) () {
    to.* = from.*;
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let source = Block { bytes: [7; 4096] };
    let mut target = Block { bytes: [0; 4096] };
    copyBlock(&mut target, &source);
    if target.bytes[4095] != 9 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write program source");

    let output = support::nia_command()
        .args(["build", "run-app", "--root"])
        .arg(&app)
        .output_timeout_for_build("run a program whose memcpy an imported module provides");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .arg("-M")
        .arg(format!("memlib={}", library.join("lib/root.nia").display()))
        .output_timeout_for_build("check a program importing a support routine provider");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("W0201"), "{stderr}");
}
