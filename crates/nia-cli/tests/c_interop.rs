// SPDX-License-Identifier: GPL-3.0-or-later
//! Nia objects are ordinary platform objects: a C toolchain links them with its
//! own defaults, and only `extern` definitions become part of the result.
#![cfg(target_os = "linux")]

use crate::support;
use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

// Trait objects put function addresses in data, which a PIE link must be able
// to relocate at load time without writing to text.
const LIBRARY: &str = r#"
trait Shape {
    fun area(&self) i32;
}

struct Square { side: i32 }
struct Rect { w: i32, h: i32 }

extend Square : Shape {
    fun area(&self) i32 { self.side * self.side }
}

extend Rect : Shape {
    fun area(&self) i32 { self.w * self.h }
}

fun measure(shape: &Shape) i32 {
    shape.area()
}

static mut calls: i32 = 0;

pub extern fun shapes_area(side: i32, w: i32, h: i32) i32 {
    calls += 1;
    let square = Square { side };
    let rect = Rect { w, h };
    measure(&square) + measure(&rect) + calls
}
"#;

const PROGRAM: &str = r#"
int shapes_area(int, int, int);
int main(void) { return shapes_area(3, 4, 5) == 30 && shapes_area(3, 4, 5) == 31 ? 0 : 1; }
"#;

fn emit_objects(root: &Path, target: &str) -> Vec<PathBuf> {
    let source = root.join("shapes.nia");
    std::fs::write(&source, LIBRARY).expect("write Nia library source");
    let objects = root.join(format!("objects-{target}"));
    let output = support::nia_command()
        .args(["--target", target, "emit", "--obj"])
        .arg(&source)
        .args(["--runtime", "bare", "--out-dir"])
        .arg(&objects)
        .output_timeout_for_build("emit Nia library objects");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut paths = std::fs::read_dir(&objects)
        .expect("read emitted objects")
        .map(|entry| entry.expect("object entry").path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

fn cc(root: &Path, flags: &[&str], inputs: &[PathBuf], output: &Path) {
    let program = root.join("main.c");
    std::fs::write(&program, PROGRAM).expect("write C program");
    let status = Command::new("cc")
        .args(flags)
        // Relocations against read-only segments are errors, not warnings.
        .arg("-Wl,-z,text")
        .arg(&program)
        .args(inputs)
        .arg("-o")
        .arg(output)
        .status_timeout("link Nia objects with the C toolchain");
    assert!(status.success(), "cc {flags:?} failed: {status}");
}

fn dynamic_exports(library: &Path) -> Vec<String> {
    // The dynamic symbol table is exactly the exported interface.
    let output = Command::new("nm")
        .args(["-D", "--defined-only"])
        .arg(library)
        .output_timeout_for_runtime("list shared library exports");
    assert!(output.status.success(), "nm failed");
    let mut exports = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    exports.sort();
    exports
}

#[test]
fn c_programs_link_nia_objects_with_their_default_pie_toolchain() {
    for (target, flags) in [
        ("x86_64-unknown-linux", &[][..]),
        ("x86-unknown-linux", &["-m32"][..]),
    ] {
        let root = temp_dir(&format!("c_interop_pie_{target}"));
        let objects = emit_objects(&root, target);
        let program = root.join("program");
        cc(&root, flags, &objects, &program);
        let status = Command::new(&program).status_timeout("run C program");
        assert_eq!(status.code(), Some(0), "{target}");
    }
}

#[test]
fn shared_libraries_export_only_extern_definitions() {
    for (target, flags) in [
        ("x86_64-unknown-linux", &["-shared"][..]),
        ("x86-unknown-linux", &["-m32", "-shared"][..]),
    ] {
        let root = temp_dir(&format!("c_interop_shared_{target}"));
        let objects = emit_objects(&root, target);
        let library = root.join("libshapes.so");
        let status = Command::new("cc")
            .args(flags)
            .arg("-Wl,-z,text")
            .args(&objects)
            .arg("-o")
            .arg(&library)
            .status_timeout("link Nia objects as a shared library");
        assert!(status.success(), "{target}: {status}");
        assert_eq!(dynamic_exports(&library), ["shapes_area"], "{target}");
    }
}

// A C library linked after the Nia objects defines `memcpy` beside a function
// the program needs, so the linker pulls that member in after the Nia support
// object. Its `memcpy` must take precedence instead of colliding.
const C_LIBRARY: &str = r#"
#include <stddef.h>
int c_memcpy_calls;
void *memcpy(void *dst, const void *src, size_t len) {
    unsigned char *out = dst;
    const unsigned char *in = src;
    c_memcpy_calls++;
    while (len--) *out++ = *in++;
    return dst;
}
int c_marker(void) { return 1; }
"#;

const C_LIBRARY_PROGRAM: &str = r#"
#include <string.h>
extern int c_memcpy_calls;
int c_marker(void);
int shapes_area(int, int, int);
int main(int argc, char **argv) {
    char from[64] = "nia", to[64];
    (void)argv;
    memcpy(to, from, (size_t)argc + 40);
    return shapes_area(3, 4, 5) == 30 && c_marker() && c_memcpy_calls > 0 ? 0 : 1;
}
"#;

#[test]
fn a_c_library_definition_of_a_support_routine_takes_precedence() {
    let root = temp_dir("c_interop_support_routine_precedence");
    let objects = emit_objects(&root, "x86_64-unknown-linux");
    std::fs::write(root.join("cmem.c"), C_LIBRARY).expect("write C library source");
    std::fs::write(root.join("main.c"), C_LIBRARY_PROGRAM).expect("write C program");
    let status = Command::new("cc")
        .args(["-c", "-O0", "-fno-builtin", "-o"])
        .arg(root.join("cmem.o"))
        .arg(root.join("cmem.c"))
        .status_timeout("compile the C library");
    assert!(status.success(), "cc -c failed: {status}");
    let status = Command::new("ar")
        .arg("rcs")
        .arg(root.join("libcmem.a"))
        .arg(root.join("cmem.o"))
        .status_timeout("archive the C library");
    assert!(status.success(), "ar failed: {status}");
    let program = root.join("program");
    let status = Command::new("cc")
        .args(["-O0", "-fno-builtin"])
        .arg(root.join("main.c"))
        .args(&objects)
        .arg(root.join("libcmem.a"))
        .arg("-o")
        .arg(&program)
        .status_timeout("link Nia objects before a C library defining memcpy");
    assert!(status.success(), "cc failed: {status}");
    let status = Command::new(&program).status_timeout("run C program");
    assert_eq!(status.code(), Some(0));
}

// An `extern fun` definition is a C symbol whatever its visibility or module:
// one that only C code calls, in a child module, is still in the objects.
// Storage defined by `extern static` belongs to the program even when only
// C code reads it, and `@[section]` places it where the linker collects it.
#[test]
fn extern_static_definitions_are_c_data_in_their_sections() {
    let root = temp_dir("c_interop_extern_static_definitions");
    std::fs::write(root.join("root.nia"), "module data;\n").expect("write Nia root");
    std::fs::write(
        root.join("data.nia"),
        r#"extern fun answer() i32 { 42 }

@[section("nia_vectors")]
extern static vectors: [&extern fun() i32; 1] = [answer];

@[exportName("nia_counter")]
extern static mut counter: i32 = 40;

extern static nia_table: [i32; 3] = [1, 2, 3];
"#,
    )
    .expect("write Nia child module");
    let objects = root.join("objects");
    let output = support::nia_command()
        .args(["--target", "x86_64-unknown-linux", "emit", "--obj"])
        .arg(root.join("root.nia"))
        .args(["--runtime", "bare", "--out-dir"])
        .arg(&objects)
        .output_timeout_for_build("emit Nia objects");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inputs = std::fs::read_dir(&objects)
        .expect("read emitted objects")
        .map(|entry| entry.expect("object entry").path())
        .collect::<Vec<_>>();
    std::fs::write(
        root.join("main.c"),
        r#"extern int nia_counter;
extern const int nia_table[3];
extern int (*const vectors[1])(void);
extern int (*const __start_nia_vectors[])(void);
int main(void) {
    nia_counter += nia_table[2];
    if (nia_counter != 43) return 1;
    if (__start_nia_vectors != vectors) return 2;
    return __start_nia_vectors[0]() == 42 ? 0 : 3;
}
"#,
    )
    .expect("write C program");
    let program = root.join("program");
    let status = Command::new("cc")
        .arg(root.join("main.c"))
        .args(&inputs)
        .arg("-o")
        .arg(&program)
        .status_timeout("link a C program reading Nia statics");
    assert!(status.success(), "cc failed: {status}");
    let status = Command::new(&program).status_timeout("run C program");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn extern_definitions_only_c_code_calls_are_emitted() {
    let root = temp_dir("c_interop_extern_definitions_only_c_calls");
    std::fs::write(root.join("root.nia"), "module callbacks;\n").expect("write Nia root");
    std::fs::write(
        root.join("callbacks.nia"),
        "extern fun nia_double(value: i32) i32 {\n    value * 2\n}\n",
    )
    .expect("write Nia child module");
    let objects = root.join("objects");
    let output = support::nia_command()
        .args(["--target", "x86_64-unknown-linux", "emit", "--obj"])
        .arg(root.join("root.nia"))
        .args(["--runtime", "bare", "--out-dir"])
        .arg(&objects)
        .output_timeout_for_build("emit Nia objects");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inputs = std::fs::read_dir(&objects)
        .expect("read emitted objects")
        .map(|entry| entry.expect("object entry").path())
        .collect::<Vec<_>>();
    std::fs::write(
        root.join("main.c"),
        "int nia_double(int);\nint main(void) { return nia_double(21) == 42 ? 0 : 1; }\n",
    )
    .expect("write C program");
    let program = root.join("program");
    let status = Command::new("cc")
        .arg(root.join("main.c"))
        .args(&inputs)
        .arg("-o")
        .arg(&program)
        .status_timeout("link a C program calling a Nia callback");
    assert!(status.success(), "cc failed: {status}");
    let status = Command::new(&program).status_timeout("run C program");
    assert_eq!(status.code(), Some(0));
}
