// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

const COUNTER_ITERATOR: &str = r#"
struct Counter {
    current: i32,
    end: i32,
}

extend Counter : Iterator {
    type Item = i32;

    fun next(&mut self) ?i32 {
        if self.current >= self.end {
            null
        } else {
            let value = self.current;
            self.current += 1;
            ?value
        }
    }
}
"#;

#[test]
fn emits_short_circuit_logical_operators() {
    let root = temp_dir("emits_short_circuit_logical_operators");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main(a: bool, b: bool) i32 {
    let mut x = a and b;
    let mut y = a or b;
    if x or y { 1 } else { 0 }
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    assert!(ir.contains("logic.rhs"));
    assert!(ir.contains("logic.end"));
    assert!(ir.contains("phi i1"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_for_break_and_continue() {
    let root = temp_dir("emits_for_break_and_continue");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        format!(
            "{COUNTER_ITERATOR}\n{}",
            r#"
fun main() i32 {
    let mut sum = 0;
    let mut iter = Counter { current: 0, end: 10 };
    for i in iter {
        if i == 3 {
            continue;
        }
        if i == 8 {
            break;
        }
        sum += i;
    }
    sum
}
"#,
        ),
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("fir.bb"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("br label"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_for_over_range_value() {
    let root = temp_dir("emits_for_over_range_value");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    let mut sum = 0;
    for i in 1usize..4usize {
        sum += i as i32;
    }
    sum
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    assert!(ir.contains("extractvalue"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_for_over_explicit_iterator_value() {
    let root = temp_dir("emits_for_over_explicit_iterator_value");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        format!(
            "{COUNTER_ITERATOR}\n{}",
            r#"
fun main() i32 {
    let mut iter = Counter { current: 1, end: 4 };
    let mut sum = 0;
    for i in iter {
        sum += i;
    }
    sum
}
"#,
        ),
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("extractvalue"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_for_over_error_union_iterator_item() {
    let root = temp_dir("emits_for_over_error_union_iterator_item");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Bad = 1,
    _
}

struct Counter {
    current: i32,
    end: i32,
}

extend Counter : Iterator {
    type Item = Error!i32;

    fun next(&mut self) ?(Error!i32) {
        if self.current >= self.end {
            null
        } else {
            let value = self.current;
            self.current += 1;
            ?(!value)
        }
    }
}

fun main() i32 {
    let mut iter = Counter { current: 1, end: 4 };
    let mut sum = 0;
    for result in iter {
        let value = match result {
            !item => {
                item
            },
            error! => {
                return 100;
            },
        };
        sum += value;
    }
    sum
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("extractvalue"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_for_over_cross_module_composite_iterator_items() {
    let root = temp_dir("emits_for_over_cross_module_composite_iterator_items");
    let main = root.join("main.nia");
    let iter = root.join("iter.nia");
    std::fs::write(
        &iter,
        r#"
pub enum Error: i32 {
    Bad = 1,
    _
}

pub struct Payload {
    value: i32,
}

pub struct Box[T] {
    value: T,
}

pub struct StructIter {
    index: i32,
}

extend StructIter : Iterator {
    type Item = Payload;

    pub fun next(&mut self) ?Payload {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?Payload { value: 2 }
        }
    }
}

pub struct ArrayIter {
    index: i32,
}

extend ArrayIter : Iterator {
    type Item = [i32; 2];

    pub fun next(&mut self) ?[i32; 2] {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?[3, 4]
        }
    }
}

pub struct OptionalIter {
    index: i32,
}

extend OptionalIter : Iterator {
    type Item = ?Payload;

    pub fun next(&mut self) ??Payload {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ??Payload { value: 5 }
        }
    }
}

pub struct ErrorIter {
    index: i32,
}

extend ErrorIter : Iterator {
    type Item = Error!Payload;

    pub fun next(&mut self) ?(Error!Payload) {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?(!Payload { value: 6 })
        }
    }
}

pub struct OptionalErrorIter {
    index: i32,
}

extend OptionalErrorIter : Iterator {
    type Item = ?(Error!Payload);

    pub fun next(&mut self) ??(Error!Payload) {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ??(!Payload { value: 7 })
        }
    }
}

pub struct ErrorOptionalIter {
    index: i32,
}

extend ErrorOptionalIter : Iterator {
    type Item = Error!?Payload;

    pub fun next(&mut self) ?(Error!?Payload) {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?(!?Payload { value: 8 })
        }
    }
}

pub struct SliceIter {
    index: i32,
    data: [i32; 2],
}

extend SliceIter : Iterator {
    type Item = &[i32];

    pub fun next(&mut self) ?&[i32] {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?&self.data[..]
        }
    }
}

pub struct GenericIter {
    index: i32,
}

extend GenericIter : Iterator {
    type Item = Box[Payload];

    pub fun next(&mut self) ?Box[Payload] {
        if self.index >= 1 {
            null
        } else {
            self.index += 1;
            ?Box[Payload] { value: Payload { value: 11 } }
        }
    }
}
"#,
    )
    .expect("write iter source");
    std::fs::write(
        &main,
        r#"
module iter;
using root::iter;

fun main() i32 {
    let mut total = 0;

    let mut struct_iter = iter::StructIter { index: 0 };
    for item in struct_iter {
        total += item.value;
    }

    let mut array_iter = iter::ArrayIter { index: 0 };
    for item in array_iter {
        total += item[0] + item[1];
    }

    let mut optional_iter = iter::OptionalIter { index: 0 };
    for item in optional_iter {
        match item {
            ?value => {
                total += value.value;
            },
            null => {
                total += 100;
            },
        }
    }

    let mut error_iter = iter::ErrorIter { index: 0 };
    for item in error_iter {
        match item {
            !value => {
                total += value.value;
            },
            error! => {
                total += 1000;
            },
        }
    }

    let mut optional_error_iter = iter::OptionalErrorIter { index: 0 };
    for item in optional_error_iter {
        match item {
            ?result => {
                match result {
                    !value => {
                        total += value.value;
                    },
                    error! => {
                        total += 1000;
                    },
                }
            },
            null => {
                total += 100;
            },
        }
    }

    let mut error_optional_iter = iter::ErrorOptionalIter { index: 0 };
    for item in error_optional_iter {
        match item {
            !maybe => {
                match maybe {
                    ?value => {
                        total += value.value;
                    },
                    null => {
                        total += 100;
                    },
                }
            },
            error! => {
                total += 1000;
            },
        }
    }

    let mut slice_iter = iter::SliceIter { index: 0, data: [9, 10] };
    for item in slice_iter {
        total += item[0] + item[1];
    }

    let mut generic_iter = iter::GenericIter { index: 0 };
    for item in generic_iter {
        total += item.value.value;
    }

    total
}
"#,
    )
    .expect("write main source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = output
        .modules
        .iter()
        .map(|module| module.ir.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ir.contains("extractvalue"));
    assert!(ir.contains("br i1"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_defer_before_return_and_block_exit() {
    let root = temp_dir("emits_defer_before_return_and_block_exit");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(x: i32);

fun inner(x: i32) i32 {
    defer log(10);
    if x == 0 {
        defer log(11);
        return 1;
    }
    {
        defer log(12);
        x + 1
    }
}

fun main() i32 {
    inner(0)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert_substrings_in_order(ir, &["call void @log(i32 11)", "call void @log(i32 10)"]);
    assert!(ir.contains("call void @log(i32 12)") || ir.contains("call void @log(i32 12,"));
    assert!(ir.contains("store i32 1, ptr %return.cleanup"));
    assert!(ir.contains("ret i32 %return.cleanup.value"));
}

#[test]
fn emits_defer_registered_after_earlier_return_branch() {
    let root = temp_dir("emits_defer_registered_after_earlier_return_branch");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun fclose(file: &opaque) i32;
extern fun fopen(path: & u8, mode: & u8) &opaque;

fun inspect(path: & u8) i32 {
    let mode = b"rb\0";
    let mut file = fopen(path, &mode[0]);

    if file as usize == 0 {
        return 1;
    }

    defer _ = fclose(file);

    0
}

fun run(argv: & & u8) i32 {
    inspect(argv[0])
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("call ptr @fopen"));
    assert!(ir.contains("call i32 @fclose"));
    assert!(ir.contains("ret i32 1"));
    assert!(ir.contains("store i32 0, ptr %return.cleanup"));
    assert!(ir.contains("ret i32 %return.cleanup.value"));
}

#[test]
fn emits_deferred_block_cleanup() {
    let root = temp_dir("emits_deferred_block_cleanup");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun cleanup() () {}

fun main() i32 {
    defer {
        cleanup();
    };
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
    let cleanup = mangled_symbol(ir, '@', "cleanup");
    assert_substrings_in_order(
        ir,
        &[
            "store i32 0, ptr %return.cleanup",
            &format!("call void {cleanup}()"),
            "%return.cleanup.value = load i32",
            "ret i32 %return.cleanup.value",
        ],
    );
}

#[test]
fn emits_deferred_return_as_ordinary_delayed_control_flow() {
    let root = temp_dir("emits_deferred_return_as_ordinary_delayed_control_flow");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    defer {
        return 7;
    };
    return 1;
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("defer.entry"), "{ir}");
    assert!(ir.contains("ret i32 7"), "{ir}");
}

#[test]
fn emits_deferred_break_and_continue_to_outer_loop_targets() {
    let root = temp_dir("emits_deferred_break_and_continue_to_outer_loop_targets");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(x: i32);

fun break_from_defer() i32 {
    loop {
        defer {
            log(1);
            break;
        };
        continue;
    }
    10
}

fun continue_from_defer() i32 {
    let mut i = 0;
    loop {
        i += 1;
        defer {
            log(2);
            continue;
        };
        break;
    }
    i
}

fun main() i32 {
    break_from_defer() + continue_from_defer()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program_with_options(
        main.to_string_lossy().into_owned(),
        NiaOptimizationLevel::O1,
    );
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("call void @log(i32 1)"), "{ir}");
    assert!(ir.contains("call void @log(i32 2)"), "{ir}");
    assert!(ir.contains("defer.entry"), "{ir}");
    assert!(ir.contains("br label"), "{ir}");
}

#[test]
fn emits_diverging_loop_for_non_unit_function() {
    let root = temp_dir("emits_diverging_loop_for_non_unit_function");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun spin() i32 {
    loop {}
}

fun main() i32 {
    spin()
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert!(output.modules[0].ir.contains("unreachable"));
}

#[test]
fn emits_deferred_try_propagation() {
    let root = temp_dir("emits_deferred_try_propagation");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Bad = 1,
    _
}

fun cleanup(fail: bool) Error!() {
    if fail {
        Error::Bad!
    } else {
        !()
    }
}

fun main(fail: bool) Error!i32 {
    defer cleanup(fail).?;
    !1
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("defer.try.failure"), "{ir}");
    assert!(ir.contains("defer.try.failed"), "{ir}");
    // The deferred failure replaces the result already in the caller's slot.
    assert_substrings_in_order(
        ir,
        &[
            "defer.try.failure:",
            "%try.failure.tag = getelementptr inbounds nuw { i8, { i32 } }, ptr %0, i32 0, i32 0",
            "store i8 1, ptr %try.failure.tag",
            "ret void",
        ],
    );
    assert!(ir.contains("ret void"), "{ir}");
}

#[test]
fn writes_indirect_try_failure_directly_into_output_storage_without_defers() {
    let root = temp_dir("writes_indirect_try_failure_directly_into_output_storage_without_defers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Bad = 1,
    _
}

fun step(fail: bool) Error![u8; 64] {
    if fail { Error::Bad! } else { ![0; 64] }
}

fun run(fail: bool) Error![u8; 64] {
    _ = step(fail).?;
    ![1; 64]
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    assert!(ir.contains("try.failure"), "{ir}");
    assert!(!ir.contains("%try.return = alloca"), "{ir}");
    assert!(!ir.contains("%try.return.value = load"), "{ir}");
    assert!(!ir.contains("%tagged.union = load"), "{ir}");
    assert!(!ir.contains("%tagged.payload.copy"), "{ir}");
    assert!(ir.contains("%try.failure.tag = getelementptr"), "{ir}");
    assert!(ir.contains("store i8 1, ptr %try.failure.tag"), "{ir}");
}

#[test]
fn writes_indirect_optional_failure_directly_into_output_storage_without_defers() {
    let root =
        temp_dir("writes_indirect_optional_failure_directly_into_output_storage_without_defers");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun step(fail: bool) ?[u8; 64] {
    if fail { null } else { ?[0; 64] }
}

fun run(fail: bool) ?[u8; 64] {
    _ = step(fail).?;
    ?[1; 64]
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    assert!(ir.contains("try.failure"), "{ir}");
    assert!(!ir.contains("%try.return = alloca"), "{ir}");
    assert!(!ir.contains("%try.return.value = load"), "{ir}");
    assert!(!ir.contains("%tagged.union = load"), "{ir}");
    assert!(!ir.contains("%tagged.payload.copy"), "{ir}");
    assert!(ir.contains("store i8 0, ptr %try.failure.tag"), "{ir}");
}

#[test]
fn reads_tagged_union_match_operands_directly_from_local_storage() {
    let root = temp_dir("reads_tagged_union_match_operands_directly_from_local_storage");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Failed = 1,
    _
}

fun readOptional(value: ?[u8; 64]) u8 {
    match value {
        ?payload => payload[0],
        null => 0,
    }
}

fun readResult(value: Error![u8; 64]) u8 {
    match value {
        !payload => payload[0],
        error! => error as u8,
    }
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    assert!(!ir.contains("%tagged.union"), "{ir}");
    assert!(!ir.contains("%tagged.payload.copy"), "{ir}");
    assert!(ir.contains("%tagged.tag = getelementptr"), "{ir}");
    assert!(ir.contains("%tagged.payload.ptr = getelementptr"), "{ir}");
}

#[test]
fn converts_error_before_writing_indirect_try_failure_into_output_storage() {
    let root = temp_dir("converts_error_before_writing_indirect_try_failure_into_output_storage");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::builtin;

enum SourceError: i32 {
    Failed = 1,
    _
}

enum TargetError: i32 {
    Converted = 2,
    _
}

extend SourceError : builtin::IntoError[TargetError] {
    fun intoError(self) TargetError {
        _ = self;
        TargetError::Converted
    }
}

fun step(fail: bool) SourceError![u8; 64] {
    if fail { SourceError::Failed! } else { ![0; 64] }
}

fun run(fail: bool) TargetError![u8; 64] {
    _ = step(fail).?;
    ![1; 64]
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    let into_error = mangled_symbol(ir, '@', "intoError");
    assert_substrings_in_order(
        ir,
        &[
            &format!("call i32 {into_error}"),
            "store i32 %calltmp, ptr %tagged.payload.ptr",
            "store i8 1, ptr %try.failure.tag",
            "ret void",
        ],
    );
    assert!(!ir.contains("%try.return = alloca"), "{ir}");
}

#[test]
fn shares_function_return_defer_cleanup_across_propagation_sites() {
    let root = temp_dir("shares_function_return_defer_cleanup_across_propagation_sites");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Failed = 1,
    _
}

extern fun cleanup();

fun step(fail: bool) Error!() {
    if fail { Error::Failed! } else { !() }
}

fun run(fail: bool) Error!i32 {
    defer cleanup();
    defer cleanup();
    defer cleanup();
    defer cleanup();
    defer cleanup();
    defer cleanup();
    defer cleanup();
    defer cleanup();
    step(fail).?;
    step(fail).?;
    step(fail).?;
    step(fail).?;
    step(fail).?;
    step(fail).?;
    step(fail).?;
    step(fail).?;
    !0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    let defer_entries = ir
        .lines()
        .filter(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|label| label.starts_with("defer.entry") && label.ends_with(':'))
        })
        .count();
    assert_eq!(defer_entries, 8, "{ir}");
}

#[test]
fn shares_incremental_function_return_defer_cleanup_suffixes() {
    let root = temp_dir("shares_incremental_function_return_defer_cleanup_suffixes");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Error: i32 {
    Failed = 1,
    _
}

extern fun cleanup();

fun step(fail: bool) Error!() {
    if fail { Error::Failed! } else { !() }
}

fun run(fail: bool) Error!i32 {
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    defer cleanup();
    step(fail).?;
    !0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = source_module_ir(&output, "main.nia");
    let defer_entries = ir
        .lines()
        .filter(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|label| label.starts_with("defer.entry") && label.ends_with(':'))
        })
        .count();
    assert_eq!(defer_entries, 8, "{ir}");
}

#[test]
fn instantiates_generic_calls_from_defer_tail_expr() {
    let root = temp_dir("instantiates_generic_calls_from_defer_tail_expr");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(value: i32);

fun id[T](value: T) T {
    value
}

fun main() i32 {
    defer {
        log(id[i32](7))
    };
    0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let module = codegen
        .backend_lowering
        .program
        .modules
        .get(0)
        .expect("backend test module");
    assert!(
        module
            .function_instances
            .iter()
            .any(|instance| instance.name == sym("id")),
        "{:?}",
        module.function_instances
    );

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let id = mangled_symbol(ir, '@', "id__inst__t_i32");
    assert!(ir.contains(&format!("define hidden i32 {id}")), "{ir}");
    assert!(ir.contains(&format!("call i32 {id}(i32 7)")), "{ir}");
    assert!(ir.contains("call void @log(i32 %calltmp)"), "{ir}");
    assert!(ir.contains("ret i32 %return.cleanup.value"), "{ir}");
}

#[test]
fn emits_defer_lifo_for_normal_nested_block_exit() {
    let root = temp_dir("emits_defer_lifo_for_normal_nested_block_exit");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(x: i32);

fun main() i32 {
    defer log(1);
    defer log(2);
    {
        defer log(3);
        defer log(4);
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
    assert_substrings_in_order(
        ir,
        &[
            "call void @log(i32 4)",
            "call void @log(i32 3)",
            "call void @log(i32 2)",
            "call void @log(i32 1)",
        ],
    );
}

#[test]
fn emits_defer_before_loop_break_and_continue() {
    let root = temp_dir("emits_defer_before_loop_break_and_continue");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(x: i32);

fun main() i32 {
    let mut i = 0;
    loop {
        defer log(20);
        if i == 0 {
            defer log(21);
            i = 1;
            continue;
        }
        defer log(22);
        break;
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
    assert_substrings_in_order(ir, &["call void @log(i32 21)", "call void @log(i32 20)"]);
    assert!(ir.contains("call void @log(i32 22)"));
    assert!(ir.contains("br label"));
}

#[test]
fn emits_switch_statements() {
    let root = temp_dir("emits_switch_statements");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
enum Color: u8 {
    Red,
    Green,
    Blue,
}

fun main(c: Color) i32 {
    match c {
        Color::Red => return 1,
        Color::Green => {
            return 2;
        }
        _ => return 3,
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
    assert!(ir.contains("switch i8"));
    assert!(ir.contains("fir.bb"));
    assert!(ir.contains("ret i32 1"));
    assert!(ir.contains("ret i32 2"));
    assert!(ir.contains("ret i32 3"));
}

#[test]
fn emits_switch_expressions() {
    let root = temp_dir("emits_switch_expressions");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun pick(x: u32) i32 {
    match x {
        0 => 10,
        1 => 20,
        _ => 30,
    }
}

fun early(x: u32) i32 {
    match x {
        0 => return 1,
        _ => 2,
    }
}

fun main() i32 {
    pick(1) + early(2)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("switch i32"));
    assert!(ir.contains("store i32 10"));
    assert!(ir.contains("store i32 20"));
    assert!(ir.contains("store i32 30"));
    assert!(!ir.contains("switchtmp"));
    assert!(!ir.contains("phi i32"));
    assert!(ir.contains("ret i32 1"));
}

#[test]
fn a_return_from_cleanup_shares_the_original_return_suffix() {
    let root = temp_dir("return_from_cleanup_shares_suffix");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun log(x:i32);
fun main() i32 {
    defer log(1);
    defer { return 42; };
    return 0;
}
"#,
    )
    .expect("write test source");
    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert_eq!(ir.matches("call void @log(i32 1)").count(), 1, "{ir}");
    assert_substrings_in_order(
        ir,
        &[
            "store i32 0, ptr %return.cleanup",
            "store i32 42, ptr %return.cleanup",
            "call void @log(i32 1)",
            "ret i32 %return.cleanup.value",
        ],
    );
}
