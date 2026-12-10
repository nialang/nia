// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn emits_assignment_to_field_through_indexed_mut_slice() {
    let root = temp_dir("emits_assignment_to_field_through_indexed_mut_slice");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Item {
    state: i32,
}

fun set(items: &mut [Item], index: usize, state: i32) () {
    items[index].state = state;
}

fun main() i32 {
    let mut items: [Item; 2] = [
        Item { state: 1 },
        Item { state: 2 },
    ];
    set(&mut items[..], 1usize, 9);
    items[1].state
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
}

#[test]
fn emits_direct_function_calls() {
    let root = temp_dir("emits_direct_function_calls");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun add(a: i32, b: i32) i32 {
    a + b
}

fun main() i32 {
    add(20, 22)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("define hidden i32 @_N"));
    assert!(ir.contains("call i32 @_N"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_variadic_function_pointer_tail_arguments() {
    let root = temp_dir("emits_variadic_function_pointer_tail_arguments");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(first: i32, ...);

fun main() i32 {
    let callback: &extern fun(i32, ...) () = &log;
    callback(1, 2i32, 3i64);
    0
}
"#,
    )
    .expect("write test source");

    let codegen =
        codegen_program_for_target(main.to_string_lossy().into_owned(), "x86_64-unknown-linux");
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("call void (i32, ...)"), "{ir}");
    assert!(ir.contains("i32 1, i32 2, i64 3"), "{ir}");
}

#[test]
fn emits_explicit_import_and_export_symbol_names() {
    let root = temp_dir("emits_explicit_import_and_export_symbol_names");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
@[exportName("nia_test_add")]
extern fun add(a: i32, b: i32) i32 {
    a + b
}

@[linkName("nia_foreign_value")]
extern fun foreignValue() i32;

fun main() i32 {
    add(40, 2) + foreignValue()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("define i32 @nia_test_add("), "{ir}");
    assert!(ir.contains("declare i32 @nia_foreign_value("), "{ir}");
    assert_not_contains_mangled_symbol(ir, '@', "add");
    assert_not_contains_mangled_symbol(ir, '@', "foreignValue");
    assert!(ir.contains("call i32 @nia_test_add"), "{ir}");
    assert!(ir.contains("call i32 @nia_foreign_value"), "{ir}");

    let thin = emit_thin_lto_modules(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(thin.diagnostics.is_empty(), "{:?}", thin.diagnostics);
    assert_eq!(thin.linker_visible_symbols, ["nia_test_add"]);
}

// An `extern static` with an initializer defines C-visible storage, and
// `@[section]` places a definition in a named section: a vector table of
// function addresses is the typical use.
#[test]
fn defines_extern_statics_and_places_definitions_in_sections() {
    let root = temp_dir("defines_extern_statics_and_places_definitions_in_sections");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun reset() {}
extern fun tick() {}

@[section(".vectors")]
extern static vectors: [&extern fun(); 2] = [reset, tick];

@[exportName("app_counter")]
extern static mut counter: u32 = 5;

@[section(".text.boot")]
extern fun boot() {}

fun main() i32 {
    counter = counter + 1;
    0
}
"#,
    )
    .expect("write test source");

    let codegen =
        codegen_program_for_target(main.to_string_lossy().into_owned(), "x86_64-unknown-linux");
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("@vectors = constant [2 x ptr] [ptr @reset, ptr @tick], section \".vectors\""),
        "{ir}"
    );
    assert!(ir.contains("@app_counter = global i32 5"), "{ir}");
    assert!(
        ir.contains("define void @boot() section \".text.boot\""),
        "{ir}"
    );
    assert_not_contains_mangled_symbol(ir, '@', "counter");
    // Every external definition is a root of the linker's section collection;
    // nothing else is.
    let used = ir
        .lines()
        .find(|line| line.starts_with("@llvm.used = appending global"))
        .unwrap_or_else(|| panic!("no llvm.used:\n{ir}"));
    for symbol in ["reset", "tick", "boot", "vectors", "app_counter"] {
        assert!(used.contains(&format!("ptr @{symbol}")), "{used}");
    }
    assert_eq!(used.matches("ptr @").count(), 5, "{used}");
    assert!(used.ends_with("section \"llvm.metadata\""), "{used}");

    let thin = emit_thin_lto_modules(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(thin.diagnostics.is_empty(), "{:?}", thin.diagnostics);
    for symbol in ["app_counter", "vectors", "boot"] {
        assert!(
            thin.linker_visible_symbols
                .iter()
                .any(|visible| visible == symbol),
            "{symbol}: {:?}",
            thin.linker_visible_symbols
        );
    }
}

// Declarations of a symbol the same module defines refer to that definition:
// one LLVM value per external symbol, never a renamed copy.
#[test]
fn declarations_of_a_defined_symbol_share_its_definition() {
    let root = temp_dir("declarations_of_a_defined_symbol_share_its_definition");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern static mut state: u32 = 1;
@[linkName("state")]
extern static stateView: u32;

extern fun answer() i32 { 42 }
@[linkName("answer")]
extern fun answerAlias() i32;

fun main() i32 {
    state = 2;
    answerAlias() + stateView as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    // The mutable definition decides: the storage is not constant.
    assert!(ir.contains("@state = global i32 1"), "{ir}");
    assert!(ir.contains("define i32 @answer()"), "{ir}");
    assert!(ir.contains("call i32 @answer()"), "{ir}");
    assert!(
        !ir.contains("@state.1") && !ir.contains("@answer.1"),
        "{ir}"
    );
}

// Declarations sharing a symbol in one module share one LLVM value, so they
// must lower to the same type.
#[test]
fn rejects_conflicting_types_for_one_external_symbol() {
    let root = temp_dir("rejects_conflicting_types_for_one_external_symbol");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern static wide: u64 = 1;
@[linkName("wide")]
extern static narrow: u32;

fun main() i32 { narrow as i32 }
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    let conflict = output
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic.summary == "external symbol `wide` is declared with conflicting types"
        })
        .unwrap_or_else(|| panic!("{:?}", output.diagnostics));
    assert_eq!(
        conflict.category(),
        nia_diagnostic::DiagnosticCategory::User
    );
    assert_eq!(conflict.related.len(), 1, "{conflict:?}");
}

// A Mach-O section is named `segment,section`; LLVM aborts on any other form,
// so code generation rejects it first.
#[test]
fn mach_o_sections_name_a_segment() {
    let root = temp_dir("mach_o_sections_name_a_segment");
    let main = root.join("main.nia");
    let mach_o = LlvmCodegenOptions {
        target: nia_target::TargetConfig::parse("aarch64-apple-macos").expect("maintained target"),
        ..LlvmCodegenOptions::default()
    };
    std::fs::write(
        &main,
        r#"
@[section("__DATA,__vectors")]
extern static good: u32 = 1;

fun main() i32 { 0 }
"#,
    )
    .expect("write test source");
    let codegen =
        codegen_program_for_target(main.to_string_lossy().into_owned(), "aarch64-apple-macos");
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir_with_options(&codegen.backend_lowering, &codegen.type_store, mach_o);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert!(
        output.modules[0]
            .ir
            .contains("section \"__DATA,__vectors\""),
        "{}",
        output.modules[0].ir
    );

    for section in [
        ".vectors",
        "__DATA,",
        "__DATA,__vectors,regular",
        "__DATA,__a_very_long_name",
    ] {
        std::fs::write(
            &main,
            format!(
                "@[section(\"{section}\")]\nextern static bad: u32 = 1;\n\nfun main() i32 {{ 0 }}\n"
            ),
        )
        .expect("write test source");
        let codegen =
            codegen_program_for_target(main.to_string_lossy().into_owned(), "aarch64-apple-macos");
        assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
        let output =
            emit_llvm_ir_with_options(&codegen.backend_lowering, &codegen.type_store, mach_o);
        assert!(
            output.diagnostics.iter().any(|diagnostic| {
                diagnostic.category() == nia_diagnostic::DiagnosticCategory::User
                    && diagnostic.summary
                        == format!("section `{section}` is not a Mach-O section name")
            }),
            "{section}: {:?} {:?}",
            output.diagnostics,
            output
                .modules
                .iter()
                .map(|module| module.ir.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn emits_extern_struct_return_calls_in_c_abi_registers() {
    let root = temp_dir("emits_extern_struct_return_calls_in_c_abi_registers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern struct NiaString {
    ptr: &u8,
    len: usize,
}

extern fun make_string() NiaString;

fun main() NiaString {
    make_string()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    // x86_64 System V returns the two INTEGER eightbytes in rax:rdx as a
    // literal struct, which is reread as the Nia struct in the caller's
    // result slot.
    assert!(ir.contains("declare { ptr, i64 } @make_string()"), "{ir}");
    assert_substrings_in_order(
        ir,
        &[
            "%c.call = call { ptr, i64 } @make_string()",
            "store { ptr, i64 } %c.call, ptr %c.abi.coerce",
            "call void @llvm.memcpy.p0.p0.i64(ptr align 8 %0, ptr align 8 %c.abi.coerce, i64 16",
        ],
    );
    assert!(!ir.contains("call void @make_string"), "{ir}");
}

#[test]
fn emits_freestanding_start_entry_as_extern_start_calling_entry_main() {
    let root = temp_dir("emits_freestanding_start_entry_as_extern_start_calling_entry_main");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_freestanding_executable_with_options(
        main.to_string_lossy().into_owned(),
        NiaOptimizationLevel::default(),
    );
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = output
        .modules
        .iter()
        .map(|module| module.ir.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ir.contains("define void @_start("), "{ir}");
    assert!(ir.contains("define hidden void @_N"), "{ir}");
    assert!(ir.contains("call void @_N"), "{ir}");
}

#[cfg(target_os = "linux")]
#[test]
fn emits_std_file_writer_without_runtime_backend_plumbing() {
    let root = temp_dir("emits_std_file_writer_without_runtime_backend_plumbing");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 0] = [];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    match stdout.writeAll(&b"nia\n") {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_freestanding_executable_with_options(
        main.to_string_lossy().into_owned(),
        NiaOptimizationLevel::default(),
    );
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = output
        .modules
        .iter()
        .map(|module| module.ir.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ir.contains("syscall"), "{ir}");
    assert!(ir.contains(&mangled_symbol(&ir, '@', "writeSome")), "{ir}");
    assert!(ir.contains(&mangled_symbol(&ir, '%', "FileWriter")), "{ir}");
}

#[test]
fn emits_std_buffered_file_writer_flush() {
    let root = temp_dir("emits_std_buffered_file_writer_flush");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 64] = [0; 64];
    let mut raw_buffer: [u8; 0] = [];
    let mut raw = io::FileWriter::stdout(&mut raw_buffer[..]);
    let mut stdout = io::BufferedWriter[io::FileWriter]::init(&mut raw, &mut buffer[..]);
    match stdout.writeAll(&b"nia\n") {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    match stdout.flush() {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(2)!;
        },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_freestanding_executable_with_options(
        main.to_string_lossy().into_owned(),
        NiaOptimizationLevel::default(),
    );
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = output
        .modules
        .iter()
        .map(|module| module.ir.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        ir.contains(&mangled_symbol(&ir, '%', "BufferedWriter")),
        "{ir}"
    );
    assert!(ir.contains(&mangled_symbol(&ir, '@', "flush")), "{ir}");
    assert!(ir.contains(&mangled_symbol(&ir, '@', "writeSome")), "{ir}");
}

#[test]
fn emits_ref_receiver_method_with_struct_arg_and_nested_tagged_payload() {
    let root = temp_dir("emits_ref_receiver_method_with_struct_arg_and_nested_tagged_payload");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Layout {
    len: usize,
    align: usize,
}

struct Z {}

enum Error: i32 {
    Bad = 1,
    _
}

extend Layout {
    fun init(len: usize, align: usize) Error!Layout {
        !Layout { len, align }
    }

    fun len(&self) usize {
        self.len
    }
}

extend Z {
    fun init() Z {
        Self {}
    }

    fun alloc(&self, layout: Layout) Error!?Layout {
        if layout.len() == 0 {
            !null
        } else {
            !(?layout)
        }
    }
}

fun main() i32 {
    let mut z = Z::init();
    let mut layout: Layout;
    match Layout::init(7, 1) {
        !value => {
            layout = value;
        },
        error! => {
            return 1;
        },
    }
    match z.alloc(layout) {
        !maybe => {
            match maybe {
                ?value => {
                    return value.len() as i32;
                },
                null => {
                    return 2;
                },
            }
        },
        error! => {
            return 3;
        },
    }
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("call void @_N"), "{ir}");
    assert!(ir.contains("tagged.payload"), "{ir}");
}

#[test]
fn emits_slice_len_ptr_and_indexing() {
    let root = temp_dir("emits_slice_len_ptr_and_indexing");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"

fun first(xs: & [i32]) i32 {
    xs[0]
}

fun main() i32 {
    let mut xs: [i32; 4] = [1, 2, 3, 4];
    let mut s = & xs[1..=2];
    let mut p = s.ptr();
    let mut single = & p[..];
    first(s) + s.len() as i32 + single.len() as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("insertvalue"));
    assert!(ir.contains("extractvalue"));
    assert!(ir.contains("getelementptr"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_inherent_range_bound_methods() {
    let root = temp_dir("emits_inherent_range_bound_methods");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extend[T] T..T {
    fun projectedEnd(&self) T {
        self.end()
    }
}

fun rangeSum(start: usize, end: usize) usize {
    let range = start..end;
    range.start() + range.projectedEnd()
}

fun main() usize {
    rangeSum(20usize, 22usize)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert_eq!(
        ir.matches(&format!(
            "extractvalue {{ {}, {} }}",
            native_llvm_int(),
            native_llvm_int()
        ))
        .count(),
        2,
        "{ir}"
    );
}

/// A slice of an array or slice has its bounds checked, which proves its
/// length cannot wrap, so the length and an inclusive end are computed with
/// `nuw` and the optimizer can carry the base's bounds into the slice. A
/// pointer base's range is not checked and claims nothing.
#[test]
fn checked_slice_bounds_compute_lengths_without_wrapping() {
    let root = temp_dir("checked_slice_bounds_compute_lengths_without_wrapping");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun window(bytes: &[u8], start: usize) &[u8] { &bytes[start..] }
fun closed(bytes: &[u8], start: usize, last: usize) &[u8] { &bytes[start..=last] }
fun claimed(bytes: &u8, len: usize) &[u8] { &bytes[1..len] }
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert_eq!(ir.matches("%slicelen = sub nuw i64").count(), 2, "{ir}");
    assert!(ir.contains("%sliceend = add nuw i64"), "{ir}");
    assert_eq!(ir.matches("%slicelen = sub i64").count(), 1, "{ir}");
}

#[test]
fn emits_ptr_methods_on_slice_parameters() {
    let root = temp_dir("emits_ptr_methods_on_slice_parameters");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun read_ptr(xs: &[u8]) &u8 {
    xs.ptr()
}

fun write_ptr(xs: &mut [u8]) &mut u8 {
    xs.ptrMut()
}

fun main() usize {
    let mut ro: [u8; 2] = [1, 2];
    let mut rw: [u8; 2] = [3, 4];
    let mut read = read_ptr(&ro[..]);
    let mut write = write_ptr(&mut rw[..]);
    read.* as usize + write.* as usize
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
}

#[test]
fn emits_array_to_slice_coercions() {
    let root = temp_dir("emits_array_to_slice_coercions");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun first(xs: & [i32]) i32 {
    xs[0]
}

fun first_byte(xs: & [u8]) i32 {
    xs[0] as i32
}

fun first_char(xs: & [char]) i32 {
    if xs[0] == 'r' { 1 } else { 0 }
}

fun overwrite(xs: &mut [i32]) i32 {
    xs[1] = 9;
    xs[1]
}

fun main() i32 {
    let mut xs: [i32; 3] = [1, 2, 3];
    let mut borrow = & xs[..];
    let mut literal: & [i32] = &[4, 5, 6];
    let bytes = b"hi";
    first(borrow) + first(literal) + first(&xs) + first(&[7, 8]) + first(&([10, 11, 12])) + first_byte(&bytes) + first_byte(&b"ok") + first_char(&"run") + overwrite(&mut xs) + overwrite(&mut [6, 7])
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    // A string literal is copied into its binding from a private image.
    assert!(ir.contains("%bytes = alloca [2 x i8]"), "{ir}");
    assert!(
        ir.contains("@const.image = private unnamed_addr constant [2 x i8] c\"hi\""),
        "{ir}"
    );
    assert!(
        ir.contains(
            "call void @llvm.memcpy.p0.p0.i64(ptr align 1 %bytes, ptr align 1 @const.image, i64 2"
        ),
        "{ir}"
    );
    assert!(ir.contains("insertvalue"), "{ir}");
    assert!(ir.contains("getelementptr"), "{ir}");
}

#[test]
fn emits_zero_length_array_slice_without_indexing_empty_storage() {
    let root = temp_dir("emits_zero_length_array_slice_without_indexing_empty_storage");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"

fun main() usize {
    let mut bytes: [u8; 0] = [];
    let mut slice = &mut bytes[..];
    slice.len()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("%zst.local = alloca i8"), "{ir}");
    assert!(!ir.contains("getelementptr {}, ptr %zst.local"), "{ir}");
}

#[test]
fn zero_length_slice_storage_dominates_repeated_defer_expansions() {
    let root = temp_dir("zero_length_slice_storage_dominates_repeated_defer_expansions");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun consume(values: &[&i32]) () {
    _ = values;
}

fun main(flag: bool) i32 {
    defer consume(&[]);
    if flag {
        return 1;
    }
    0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let storage = ir
        .find("%zst.local = alloca i8")
        .expect("ZST identity storage");
    let defer_entry = ir.find("defer.entry:").expect("defer entry block");
    assert!(storage < defer_entry, "{ir}");
    assert_eq!(ir.matches("call void").count(), 1, "{ir}");
}

#[test]
fn emits_global_string_pointer_call() {
    let root = temp_dir("emits_global_string_pointer_call");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun puts(s: & u8) i32;
static hello: [u8; 6] = b"hello\0";

fun main() i32 {
    _ = puts(&hello[0]);
    0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("declare i32 @puts"));
    assert!(ir.contains("c\"hello\\00\""));
    assert!(ir.contains("call i32 @puts"));
    assert!(ir.contains("@_N"));
}

#[test]
fn emits_address_of_checked_places_from_function_ir() {
    let root = temp_dir("emits_address_of_checked_places_from_function_ir");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun read(ptr: & i32) i32 {
    ptr.*
}

fun main(i: usize) i32 {
    let mut pair = Pair { a: 10, b: 20 };
    let mut xs: [i32; 2] = [30, 40];
    read(& pair.b) + read(& xs[i])
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("getelementptr"), "{ir}");
    let read = mangled_symbol(ir, '@', "read");
    assert!(ir.contains(&format!("call i32 {read}")), "{ir}");
}

#[test]
fn emits_explicit_byte_string_first_element_pointers() {
    let root = temp_dir("emits_explicit_byte_string_first_element_pointers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun puts(s: & u8) i32;

fun first(ptr: &mut u8) i32 {
    ptr.* = b'J';
    ptr.* as i32
}

fun main() i32 {
    let mut mutable: [u8; 8] = b"mutable\0";
    let hello = b"hello\0";
    let world = b"world\0";
    let split_bytes = (
        b"multi\n"
        b"line"
    );
    let mut direct: & u8 = &hello[0];
    let mut writable: &mut u8 = &mut mutable[0];
    _ = puts(&world[0]);
    _ = puts(&split_bytes[0]);
    first(writable) + direct.* as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("declare i32 @puts"));
    assert!(ir.contains("getelementptr"));
    assert!(ir.contains("call i32 @puts"));
    assert!(ir.contains("[6 x i8] c\"hello\\00\""), "{ir}");
    assert!(ir.contains("[8 x i8] c\"mutable\\00\""), "{ir}");
}
