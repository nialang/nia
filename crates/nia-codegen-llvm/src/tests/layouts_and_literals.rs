// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn emits_payload_enum_layout_construction_and_matching() {
    let root = temp_dir("emits_payload_enum_layout_construction_and_matching");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Event {
    Closed,
    Data(i32),
    Move(i32, i32),
    Resize { width: i32, height: i32 },
}

fun score(event: Event) i32 {
    match event {
        Event::Closed => 0,
        Event::Data(value) => value,
        Event::Move(x, y) => x + y,
        Event::Resize { width, height: h } => width + h,
    }
}

fun main() i32 {
    score(Event::Data(2))
        + score(Event::Move(3, 4))
        + score(Event::Resize { height: 5, width: 6 })
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let score = mangled_symbol(ir, '@', "score");
    assert!(ir.contains("{ i8, [3 x i8], { i32, [4 x i8] } }"), "{ir}");
    assert!(
        ir.contains(&format!("define hidden i32 {score}(ptr %0)")),
        "{ir}"
    );
    // Variants are built in the argument copy and read through its address.
    assert!(ir.contains("store i8 1, ptr %enum.tag.ptr"), "{ir}");
    assert!(ir.contains("%enum.tag = load i8"), "{ir}");
    assert!(ir.contains("enum.byte.ptr"), "{ir}");
}

#[test]
fn emits_nia_structs_in_physical_layout_order() {
    let root = temp_dir("emits_nia_structs_in_physical_layout_order");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Mixed {
    a: u8,
    b: i64,
    c: u8,
}

static mixed: Mixed = Mixed { a: 1, b: 2, c: 3 };

fun main() i32 {
    let mut local = Mixed { a: 4, b: 5, c: 6 };
    mixed.a as i32 + mixed.c as i32 + local.a as i32 + local.c as i32 + local.b as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let mixed_ty = mangled_symbol(ir, '%', "Mixed");
    let mixed_global = mangled_symbol(ir, '@', "mixed");
    assert!(
        ir.contains(&format!("{mixed_ty} = type {{ i64, i8, i8 }}")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!(
            "{mixed_global} = hidden constant {mixed_ty} {{ i64 2, i8 1, i8 3 }}"
        )),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("ptr {mixed_global}, i32 0, i32 1")),
        "{ir}"
    );
    assert!(ir.contains("ptr %local, i32 0, i32 2"), "{ir}");
    assert!(ir.contains("ptr %local, i32 0, i32 0"), "{ir}");
}

#[test]
fn emits_nia_function_aggregate_parameter_and_return_abi() {
    let root = temp_dir("emits_nia_function_aggregate_parameter_and_return_abi");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun id(pair: Pair) Pair {
    pair
}

fun sum(pair: Pair) i32 {
    pair.a + pair.b
}

fun main() i32 {
    let mut pair = Pair { a: 10, b: 20 };
    let mut copied = id(pair);
    sum(copied)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let id = mangled_symbol(ir, '@', "id");
    let sum = mangled_symbol(ir, '@', "sum");
    assert!(
        ir.contains(&format!("define hidden void {id}(ptr %0, ptr %1)")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("define hidden i32 {sum}(ptr %0)")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("call void {id}(ptr %copied, ptr %arg.copy")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("call i32 {sum}(ptr %arg.copy")),
        "{ir}"
    );
}

#[test]
fn emits_aggregate_literal_indirect_args_without_extra_literal_temps() {
    let root = temp_dir("emits_aggregate_literal_indirect_args_without_extra_literal_temps");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun sum_array(values: [i32; 2]) i32 {
    values[0] + values[1]
}

fun main() i32 {
    sum_pair(Pair { a: 10, b: 20 }) + sum_array([30, 40])
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let sum_pair = mangled_symbol(ir, '@', "sum_pair");
    let sum_array = mangled_symbol(ir, '@', "sum_array");
    assert!(
        ir.contains(&format!("call i32 {sum_pair}(ptr %arg.copy")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("call i32 {sum_array}(ptr %arg.copy")),
        "{ir}"
    );
    assert!(!ir.contains("structtmp"), "{ir}");
    assert!(!ir.contains("arraytmp"), "{ir}");
}

#[test]
fn emits_aggregate_literal_local_stores_without_extra_literal_temps() {
    let root = temp_dir("emits_aggregate_literal_local_stores_without_extra_literal_temps");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun sum_array(values: [i32; 2]) i32 {
    values[0] + values[1]
}

fun main() i32 {
    let mut pair = Pair { a: 10, b: 20 };
    pair = Pair { a: 30, b: 40 };
    let mut values: [i32; 2] = [50, 60];
    values = [70, 80];
    sum_pair(pair) + sum_array(values)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("%pair = alloca"), "{ir}");
    assert!(ir.contains("%values = alloca"), "{ir}");
    assert!(!ir.contains("structtmp"), "{ir}");
    assert!(!ir.contains("arraytmp"), "{ir}");
}

#[test]
fn lowers_large_runtime_array_repeats_to_constant_size_loops() {
    let root = temp_dir("lowers_large_runtime_array_repeats_to_constant_size_loops");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    first: i32,
    second: i32,
}

fun byte_array(value: u8) [u8; 4096] {
    [value; 4096]
}

fun int_array(value: i64) [i64; 256] {
    [value; 256]
}

fun pair_array(value: i32) [Pair; 64] {
    [Pair { first: value, second: value + 1 }; 64]
}

fun store_array(value: i32) i32 {
    let mut pairs: [Pair; 64] = [Pair { first: value, second: value + 1 }; 64];
    pairs[63].second
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert_eq!(ir.matches("\narray.repeat.body:").count(), 4, "{ir}");
    assert_eq!(
        ir.matches("%array.repeat.elem = getelementptr").count(),
        4,
        "{ir}"
    );
    let usize_ir = native_llvm_int();
    assert!(
        ir.contains(&format!("icmp ult {usize_ir} %array.repeat.index, 4096")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("icmp ult {usize_ir} %array.repeat.index, 256")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("icmp ult {usize_ir} %array.repeat.index, 64")),
        "{ir}"
    );
    assert!(!ir.contains("%structtmp = alloca"), "{ir}");
    assert!(
        ir.lines().count() < 250,
        "large repeats emitted too much IR: {ir}"
    );
}

#[test]
fn emits_aggregate_call_results_directly_into_local_stores() {
    let root = temp_dir("emits_aggregate_call_results_directly_into_local_stores");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun make_pair(a: i32, b: i32) Pair {
    Pair { a, b }
}

fun make_array(a: i32, b: i32) [i32; 2] {
    [a, b]
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun sum_array(values: [i32; 2]) i32 {
    values[0] + values[1]
}

fun main() i32 {
    let mut pair: Pair = make_pair(10, 20);
    pair = make_pair(30, 40);
    let mut values: [i32; 2] = make_array(50, 60);
    values = make_array(70, 80);
    sum_pair(pair) + sum_array(values)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(!ir.contains("call.out"), "{ir}");
    let make_pair = mangled_symbol(ir, '@', "make_pair");
    let make_array = mangled_symbol(ir, '@', "make_array");
    assert_substrings_in_order(ir, &["%pair = alloca", &format!("{make_pair}(ptr %pair")]);
    assert_substrings_in_order(
        ir,
        &["%values = alloca", &format!("{make_array}(ptr %values")],
    );
}

#[test]
fn emits_aggregate_literal_returns_directly_without_defers() {
    let root = temp_dir("emits_aggregate_literal_returns_directly_without_defers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun make_pair() Pair {
    Pair { a: 10, b: 20 }
}

fun make_array() [i32; 2] {
    [30, 40]
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun sum_array(values: [i32; 2]) i32 {
    values[0] + values[1]
}

fun main() i32 {
    sum_pair(make_pair()) + sum_array(make_array())
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(!ir.contains("return.copy"), "{ir}");
    assert!(!ir.contains("call.out"), "{ir}");
    let make_pair = mangled_symbol(ir, '@', "make_pair");
    let make_array = mangled_symbol(ir, '@', "make_array");
    assert_substrings_in_order(
        ir,
        &["%arg.copy = alloca", &format!("{make_pair}(ptr %arg.copy)")],
    );
    assert_substrings_in_order(
        ir,
        &[
            "%arg.copy1 = alloca",
            &format!("{make_array}(ptr %arg.copy1)"),
        ],
    );
    assert!(!ir.contains("structtmp"), "{ir}");
    assert!(!ir.contains("arraytmp"), "{ir}");
}

#[test]
fn optimized_large_array_repeat_return_stays_compact() {
    let root = temp_dir("optimized_large_array_repeat_return_stays_compact");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
pub fun make(value: u8) [u8; 4096] {
    [value; 4096]
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program_with_options(
        main.to_string_lossy().into_owned(),
        NiaOptimizationLevel::O2,
    );
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir_with_options(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions {
            optimization: codegen.optimization,
            ..LlvmCodegenOptions::default()
        },
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");

    assert!(!ir.contains("return.copy"), "{ir}");
    assert!(!ir.contains("insertvalue [4096 x i8]"), "{ir}");
    assert!(
        ir.lines().count() < 500,
        "optimized repeat return emitted too much IR: {ir}"
    );
}

#[test]
fn aggregate_literal_return_preserves_initializer_and_defer_order() {
    let root = temp_dir("aggregate_literal_return_preserves_initializer_and_defer_order");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(value: i32) i32;

struct Pair {
    a: i32,
    b: i32,
}

fun cleanup(value: i32) () {
    _ = log(value);
}

fun make_pair() Pair {
    defer cleanup(2);
    Pair { a: log(1), b: 3 }
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun main() i32 {
    sum_pair(make_pair())
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    // The result is complete in the caller's slot before deferred code runs.
    let cleanup = mangled_symbol(ir, '@', "cleanup");
    assert_substrings_in_order(
        ir,
        &[
            "call i32 @log(i32 1)",
            "store i32 %c.call, ptr %fieldptr",
            "store i32 3, ptr %fieldptr1",
            &format!("{cleanup}(i32 2)"),
            "ret void",
        ],
    );
    assert!(!ir.contains("return.slot"), "{ir}");
}

#[test]
fn emits_aggregate_call_returns_directly_without_defers() {
    let root = temp_dir("emits_aggregate_call_returns_directly_without_defers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Pair {
    a: i32,
    b: i32,
}

fun make_pair(a: i32, b: i32) Pair {
    Pair { a, b }
}

fun forward_pair() Pair {
    make_pair(10, 20)
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun main() i32 {
    sum_pair(forward_pair())
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(!ir.contains("call.out"), "{ir}");
    let forward_pair = mangled_symbol(ir, '@', "forward_pair");
    let make_pair = mangled_symbol(ir, '@', "make_pair");
    assert_substrings_in_order(
        ir,
        &[
            &format!("define hidden void {forward_pair}(ptr %0)"),
            &format!("call void {make_pair}(ptr %0, i32 10, i32 20)"),
            "ret void",
        ],
    );
}

#[test]
fn aggregate_call_return_with_defer_builds_the_result_before_the_defer() {
    let root = temp_dir("aggregate_call_return_with_defer_builds_the_result_before_the_defer");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(value: i32) i32;

struct Pair {
    a: i32,
    b: i32,
}

fun cleanup(value: i32) () {
    _ = log(value);
}

fun make_pair(a: i32, b: i32) Pair {
    Pair { a, b }
}

fun forward_pair() Pair {
    defer cleanup(1);
    make_pair(10, 20)
}

fun sum_pair(pair: Pair) i32 {
    pair.a + pair.b
}

fun main() i32 {
    sum_pair(forward_pair())
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    // The callee builds the result in the caller's slot, and deferred code
    // runs after it.
    let forward_pair = mangled_symbol(ir, '@', "forward_pair");
    let make_pair = mangled_symbol(ir, '@', "make_pair");
    let cleanup = mangled_symbol(ir, '@', "cleanup");
    assert_substrings_in_order(
        ir,
        &[
            &format!("define hidden void {forward_pair}(ptr %0)"),
            &format!("call void {make_pair}(ptr %0, i32 10, i32 20)"),
            &format!("{cleanup}(i32 1)"),
            "ret void",
        ],
    );
}

#[test]
fn emits_unary_cast_float_and_enum_values() {
    let root = temp_dir("emits_unary_cast_float_and_enum_values");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Color: u8 {
    Red,
    Blue = 3,
}

fun main(ptr: & i32) i32 {
    let mut x = -1;
    let mut y = not false;
    let mut n = 1;
    let mut z: f64 = n as f64;
    let mut w: i32 = z as i32;
    let mut addr = ptr as usize;
    let mut again = addr as &i32;
    x + w + again.* + Color::Blue as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("sitofp"));
    assert!(ir.contains("fptosi"));
    assert!(ir.contains("ptrtoint"));
    assert!(ir.contains("inttoptr"));
    assert!(ir.contains("ret i32"));
    assert!(ir.contains("store i1 true") || ir.contains("store i1 -2"));
}

#[test]
fn emits_local_string_char_and_byte_char_literals() {
    let root = temp_dir("emits_local_string_char_and_byte_char_literals");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    let mut text = "A\0";
    let mut bytes = b"A\0";
    let mut nul_bytes = b"A\0";
    let mut ch = 'A';
    let mut byte = b'A';
    _ = bytes;
    _ = nul_bytes;
    text[0] as u32 as i32 + ch as u32 as i32 + byte as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("[2 x i32]"));
    assert!(ir.contains("[2 x i8] c\"A\\00\"") || ir.contains("[2 x i8] [i8 65, i8 0]"));
    assert!(ir.contains("store i32 65"));
    assert!(ir.contains("store i8 65"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn size_levels_emit_repeated_byte_static_initializers_as_strings() {
    let root = temp_dir("size_levels_emit_repeated_byte_static_initializers_as_strings");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
static bytes: [u8; 4] = b"aaaa";

fun main() i32 {
    bytes[0] as i32
}
"#,
    )
    .expect("write test source");

    for level in [NiaOptimizationLevel::Os, NiaOptimizationLevel::Oz] {
        let codegen = codegen_program_with_options(main.to_string_lossy().into_owned(), level);
        assert!(
            codegen.diagnostics.is_empty(),
            "{level:?}: {:?}",
            codegen.diagnostics
        );
        let output = emit_llvm_ir_with_options(
            &codegen.backend_lowering,
            &codegen.type_store,
            LlvmCodegenOptions {
                optimization: codegen.optimization,
                ..LlvmCodegenOptions::default()
            },
        );
        assert!(
            output.diagnostics.is_empty(),
            "{level:?}: {:?}",
            output.diagnostics
        );
        let ir = &output.modules[0].ir;

        let bytes = mangled_symbol(ir, '@', "bytes");
        assert!(
            ir.contains(&format!("{bytes} = hidden constant [4 x i8] c\"aaaa\"")),
            "{level:?}\n{ir}"
        );
    }
}

#[test]
fn emits_inferred_global_string_family_arrays() {
    let root = temp_dir("emits_inferred_global_string_family_arrays");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
static bytes = b"nia";
static text = "ok";

fun main() i32 {
    bytes[0] as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;

    let bytes = mangled_symbol(ir, '@', "bytes");
    let text = mangled_symbol(ir, '@', "text");
    assert!(
        ir.contains(&format!("{bytes} = hidden constant [3 x i8]")),
        "{ir}"
    );
    assert!(
        ir.contains(&format!("{text} = hidden constant [2 x i32]")),
        "{ir}"
    );
}

#[test]
fn emits_adjacent_string_literal_concatenation() {
    let root = temp_dir("emits_adjacent_string_literal_concatenation");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun printf(fmt: & u8, ...);

static fmt: [u8; 104] = (
    b""
    b"  #  Type      Offset             VirtAddr           FileSiz"
    b""
    b"            MemSiz"
    b""
    b"             Flags Align\n\0"
    );

fun main() i32 {
    let mut text = "中" "" "a" "" "b" "" "c" "";
    let mut bytes = b"" b"n" b"" b"i" b"" b"a" b"" b"\0";
    let inline_fmt = (
        b""
        b"  #  Type      Offset             VirtAddr           FileSiz"
        b""
        b"            MemSiz"
        b""
        b"             Flags Align\n\0"
    );
    _ = text;
    _ = bytes;
    printf(&inline_fmt[0]);
    printf(&fmt[0]);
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
    assert!(ir.contains("[4 x i32]"), "{ir}");
    assert!(
        ir.contains("[4 x i8] c\"nia\\00\"")
            || ir.contains("[4 x i8] [i8 110, i8 105, i8 97, i8 0]"),
        "{ir}"
    );
    assert!(ir.contains("MemSiz"));
    assert!(ir.contains("Flags Align\\0A\\00"));
    assert!(ir.contains("@printf"));
}

#[test]
fn returned_local_is_built_in_the_result_slot_unless_deferred_code_runs() {
    let root = temp_dir("returned_local_is_built_in_the_result_slot_unless_deferred_code_runs");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Big {
    words: [u64; 64],
    len: usize,
}

fun filled(seed: u64) Big {
    let mut big: Big;
    big.len = 1;
    big.words[0] = seed;
    big
}

fun deferred() Big {
    let mut big: Big;
    big.len = 1;
    defer big.len = 2;
    big
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let function = |name: &str| {
        let symbol = mangled_symbol(ir, '@', name);
        let start = ir
            .find(&format!("define hidden void {symbol}("))
            .unwrap_or_else(|| panic!("missing {name}:\n{ir}"));
        let end = ir[start..].find("\n}").expect("function end") + start;
        ir[start..end].to_owned()
    };
    // `big` is the caller's result slot, so the return copies nothing.
    let filled = function("filled");
    assert!(!filled.contains("%big = alloca"), "{filled}");
    assert!(!filled.contains("llvm.memcpy"), "{filled}");
    // The deferred write must not reach the result, so `big` keeps its own
    // storage and the return copies it before the deferred code runs.
    let deferred = function("deferred");
    assert_substrings_in_order(
        &deferred,
        &[
            "%big = alloca",
            "call void @llvm.memcpy.p0.p0.i64(ptr align 8 %0, ptr align 8 %big, i64 520",
            "store i64 2",
            "ret void",
        ],
    );
}
