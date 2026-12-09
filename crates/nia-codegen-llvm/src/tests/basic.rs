// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct AlwaysHitObjectCache {
    loads: AtomicUsize,
    publishes: AtomicUsize,
}

struct AlwaysHitLtoModuleCache {
    loads: AtomicUsize,
    publishes: AtomicUsize,
}

impl crate::LtoModuleWorkProductCache for AlwaysHitLtoModuleCache {
    fn load(
        &self,
        _mode: crate::LtoMode,
        _key: &CodegenUnitKey,
        _fingerprints: crate::CodegenUnitFingerprintSet,
    ) -> io::Result<crate::CodegenWorkProductLookup> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        Ok(crate::CodegenWorkProductLookup::Hit(
            b"cached-prelink-bitcode".to_vec(),
        ))
    }

    fn publish(
        &self,
        _mode: crate::LtoMode,
        _key: &CodegenUnitKey,
        _fingerprints: crate::CodegenUnitFingerprintSet,
        _bytes: &[u8],
    ) -> io::Result<()> {
        self.publishes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl crate::ObjectWorkProductCache for AlwaysHitObjectCache {
    fn load(
        &self,
        _key: &CodegenUnitKey,
        _fingerprints: crate::CodegenUnitFingerprintSet,
    ) -> io::Result<crate::CodegenWorkProductLookup> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        Ok(crate::CodegenWorkProductLookup::Hit(
            b"cached-object".to_vec(),
        ))
    }

    fn publish(
        &self,
        _key: &CodegenUnitKey,
        _fingerprints: crate::CodegenUnitFingerprintSet,
        _bytes: &[u8],
    ) -> io::Result<()> {
        self.publishes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn native_object_cache_hit_skips_emission_and_publish() {
    let root = temp_dir("native_object_cache_hit_skips_emission_and_publish");
    let main = root.join("main.nia");
    std::fs::write(&main, "fun main() i32 { 1 }").expect("write source");
    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let cache = Arc::new(AlwaysHitObjectCache {
        loads: AtomicUsize::new(0),
        publishes: AtomicUsize::new(0),
    });

    let output = crate::emit_native_objects(
        Arc::clone(&codegen.backend_lowering),
        Arc::clone(&codegen.type_store),
        &nia_query::QuerySession::new().expect("create query session"),
        LlvmCodegenOptions::default(),
        Some(cache.clone()),
    );

    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    // The program object and the compiler-builtins object.
    assert_eq!(output.link_inputs.len(), 2);
    assert!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .all(|input| input.object.bytes == b"cached-object")
    );
    assert_eq!(cache.loads.load(Ordering::Relaxed), 2);
    assert_eq!(cache.publishes.load(Ordering::Relaxed), 0);
}

#[test]
fn lto_module_cache_hit_skips_prelink_emission_and_publish() {
    let root = temp_dir("lto_module_cache_hit_skips_prelink_emission_and_publish");
    let main = root.join("main.nia");
    std::fs::write(&main, "fun main() i32 { 1 }").expect("write source");
    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let cache = Arc::new(AlwaysHitLtoModuleCache {
        loads: AtomicUsize::new(0),
        publishes: AtomicUsize::new(0),
    });

    let output = crate::emit_lto_modules(
        Arc::clone(&codegen.backend_lowering),
        Arc::clone(&codegen.type_store),
        &nia_query::QuerySession::new().expect("create query session"),
        LlvmCodegenOptions::default(),
        crate::LtoMode::Thin,
        crate::LtoWorkProductCaches {
            modules: Some(cache.clone()),
            support: None,
        },
    );

    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    // Only the program module is an LTO input; the support object stays native.
    assert_eq!(output.modules.len(), 1);
    assert!(
        output
            .modules
            .iter()
            .all(|module| module.bitcode == b"cached-prelink-bitcode")
    );
    assert!(output.support_object.is_some());
    assert_eq!(cache.loads.load(Ordering::Relaxed), 1);
    assert_eq!(cache.publishes.load(Ordering::Relaxed), 0);
}

#[test]
fn emits_only_referenced_declarations_for_codegen_program() {
    let root = temp_dir("emits_declarations_for_codegen_program");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun puts(s: &u8) i32;
static hello: [u8; 6] = b"hello\0";

extern struct Point {
    x: i32,
    y: i32,
}

extern fun use_point(p: Point) i32;

fun main() i32 {
    _ = puts(&hello[0]);
    let mut x = 40;
    let mut y = 2;
    x + y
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
    assert!(!ir.contains("@use_point"), "{ir}");
    assert!(contains_mangled_kind(ir, '@', MangleSymbolKind::Function));
    assert!(!ir.contains("%_N"), "{ir}");
    assert!(ir.contains("define hidden i32 @"));
    assert!(ir.contains("alloca i32"));
    assert!(ir.contains("store i32 40"));
    assert!(ir.contains("llvm.sadd.with.overflow.i32"));
    assert!(ir.contains("ret i32"));
}

#[test]
fn emits_primitive_vector_param_and_return_types() {
    let root = temp_dir("emits_primitive_vector_param_and_return_types");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun id(v: u8x16) u8x16 {
    v
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("define hidden <16 x i8> @"),
        "expected vector return type in IR:\n{ir}"
    );
    assert!(
        ir.contains("<16 x i8> %"),
        "expected vector parameter type in IR:\n{ir}"
    );
}

#[test]
fn emits_splat_builtin() {
    let root = temp_dir("emits_splat_builtin");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun make(value: u8) u8x16 {
    std::builtin::splat[u8x16](value)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("define hidden <16 x i8> @"),
        "expected vector return type in IR:\n{ir}"
    );
    assert!(ir.contains("i8 %"), "expected scalar parameter:\n{ir}");
    assert!(
        ir.contains("shufflevector"),
        "expected splat shuffle:\n{ir}"
    );
    assert!(ir.contains("<16 x i32>"), "expected vector mask:\n{ir}");
}

#[test]
fn emits_named_const_vectors_in_static_data() {
    let root = temp_dir("emits_named_const_vectors_in_static_data");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
const filled: u8x4 = std::builtin::splat[u8x4](3);
const changed: u8x4 = std::builtin::insert(filled, 2, 9);
static copy: u8x4 = changed;
static copies: [u8x4; 2] = [filled, changed];

fun main() u8 {
    std::builtin::extract(copy, 2) + std::builtin::extract(copies[0], 0)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("<4 x i8>"), "{ir}");
    assert!(ir.contains("[2 x <4 x i8>]"), "{ir}");
}

#[test]
fn emits_tuple_static_data() {
    let root = temp_dir("emits_tuple_static_data");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
const pair: (i32, bool) = (7, true);
static named: (i32, bool) = pair;
static direct: (i32, bool) = (9, false);
static pairs: [(i32, bool); 2] = [pair, (11, true)];
pub static zeroSized: ((), ()) = ((), ());

fun main() i32 {
    named.0 + direct.0 + pairs[1].0
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("{ i32, i1 }"), "{ir}");
    assert!(ir.contains("[2 x { i32, i1 }]"), "{ir}");
    assert!(ir.contains("constant {} zeroinitializer"), "{ir}");
}

#[test]
fn emits_vector_lane_builtins() {
    let root = temp_dir("emits_vector_lane_builtins");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun lane(v: u8x16, i: usize) u8 {
    std::builtin::extract(v, i)
}

fun changed(v: u8x16, i: usize, x: u8) u8x16 {
    std::builtin::insert(v, i, x)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("extractelement <16 x i8>"),
        "expected vector lane extract:\n{ir}"
    );
    assert!(
        ir.contains("insertelement <16 x i8>"),
        "expected vector lane insert:\n{ir}"
    );
    assert!(
        ir.matches(&format!("icmp ult {}", native_llvm_int()))
            .count()
            >= 2
            && ir.contains("extract.trap")
            && ir.contains("insert.trap")
            && ir.contains("llvm.trap"),
        "expected checked SIMD lane indexes:\n{ir}"
    );
}

#[test]
fn vector_union_storage_uses_shared_native_alignment() {
    let root = temp_dir("vector_union_storage_uses_shared_native_alignment");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
union WideSlot {
    vector: u8x32,
    bytes: [u8; 32],
}

fun wrap(vector: u8x32) WideSlot {
    WideSlot { vector }
}

fun read(slot: WideSlot) u8x32 {
    slot.vector
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("store <32 x i8> %loadtmp, ptr %0, align 32")
            && ir.contains("load <32 x i8>, ptr %1, align 32"),
        "expected 32-byte vector union storage alignment:\n{ir}"
    );
}

#[test]
fn emits_vector_builtin_operators() {
    let root = temp_dir("emits_vector_builtin_operators");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun add_u8(lhs: u8x16, rhs: u8x16) u8x16 {
    lhs + rhs
}

fun sub_i8(lhs: i8x16, rhs: i8x16) i8x16 {
    lhs - rhs
}

fun mul_u8(lhs: u8x16, rhs: u8x16) u8x16 {
    lhs * rhs
}

fun neg_i8(value: i8x16) i8x16 {
    -value
}

fun and_mask(lhs: boolx16, rhs: boolx16) boolx16 {
    lhs & rhs
}

fun cmp_f32(lhs: f32x4, rhs: f32x4) boolx4 {
    lhs < rhs
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("llvm.uadd.with.overflow.v16i8"),
        "expected checked vector add:\n{ir}"
    );
    assert!(
        ir.contains("llvm.ssub.with.overflow.v16i8"),
        "expected checked vector sub and negation:\n{ir}"
    );
    assert!(
        ir.contains("llvm.umul.with.overflow.v16i8"),
        "expected checked vector multiply:\n{ir}"
    );
    assert!(
        ir.contains("bitcast <16 x i1>")
            && ir.contains("arith.overflow.any")
            && ir.contains("arith.trap"),
        "expected any-lane overflow trap:\n{ir}"
    );
    assert!(ir.contains("and <16 x i1>"), "expected vector and:\n{ir}");
    assert!(
        ir.contains("fcmp olt <4 x float>"),
        "expected vector float compare:\n{ir}"
    );
    assert!(
        ir.contains("define hidden <4 x i1> @"),
        "expected vector comparison mask return:\n{ir}"
    );
}

#[test]
fn emits_vector_bitmask_builtin() {
    let root = temp_dir("emits_vector_bitmask_builtin");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun matching(v: u8x16, tag: u8) u16 {
    std::builtin::bitmask(v == std::builtin::splat[u8x16](tag))
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("icmp eq <16 x i8>"),
        "expected vector integer compare:\n{ir}"
    );
    assert!(
        ir.contains("bitcast <16 x i1>"),
        "expected vector mask bitcast:\n{ir}"
    );
    // Sixteen lanes pack into a `u16` exactly, with no widening.
    assert!(
        ir.contains("ret i16") && !ir.contains("zext i16"),
        "expected the mask returned as its own i16:\n{ir}"
    );
}

#[test]
fn emits_bit_intrinsic_builtins() {
    let root = temp_dir("emits_bit_intrinsic_builtins");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun scan(mask: usize) usize {
    std::builtin::ctz[usize](mask) + std::builtin::clz[usize](mask) + std::builtin::popcount[usize](mask)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains(&format!("@llvm.cttz.{}", native_llvm_int())),
        "expected ctz intrinsic:\n{ir}"
    );
    assert!(
        ir.contains(&format!("@llvm.ctlz.{}", native_llvm_int())),
        "expected clz intrinsic:\n{ir}"
    );
    assert!(
        ir.contains(&format!("@llvm.ctpop.{}", native_llvm_int())),
        "expected popcount intrinsic:\n{ir}"
    );
    assert!(
        ir.contains(&format!(
            "call {} @llvm.cttz.{}({} %",
            native_llvm_int(),
            native_llvm_int(),
            native_llvm_int()
        )) && ir.contains("i1 false"),
        "expected zero-defined ctz call:\n{ir}"
    );
}

#[test]
fn emits_wide_integer_shift_with_narrow_count() {
    let root = temp_dir("emits_wide_integer_shift_with_narrow_count");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun high(value: u128, count: u32) u128 {
    value >> count
}

fun low(value: u128, count: u32) u128 {
    value << count
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("zext i32") && ir.contains("to i128"),
        "expected shift count extension:\n{ir}"
    );
    assert!(
        ir.contains("lshr i128"),
        "expected logical right shift:\n{ir}"
    );
    assert!(
        ir.contains("shl i256"),
        "expected checked wide left shift:\n{ir}"
    );
}

#[test]
fn scalar_integer_shifts_validate_counts_and_left_overflow() {
    let root = temp_dir("scalar_integer_shifts_validate_counts_and_left_overflow");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun unsignedLeft(lhs: u8, count: u128) u8 { lhs << count }
fun signedLeft(lhs: i8, count: i16) i8 { lhs << count }
fun signedRight(lhs: i8, count: i16) i8 { lhs >> count }
fun unsignedRight(lhs: u8, count: u16) u8 { lhs >> count }

fun compoundLeft(lhs: u8, count: u16) u8 {
    let mut value = lhs;
    value <<= count;
    value
}

fun compoundRight(lhs: i8, count: i16) i8 {
    let mut value = lhs;
    value >>= count;
    value
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("icmp uge i128") && ir.contains(", 8"),
        "wide counts must be checked before truncation:\n{ir}"
    );
    assert!(
        ir.contains("icmp slt i16") && ir.contains("shift.count.negative"),
        "signed negative counts must trap:\n{ir}"
    );
    assert!(
        ir.contains("shift.count.trap") && ir.contains("call void @llvm.trap()"),
        "invalid counts must reach a trap block:\n{ir}"
    );
    assert!(
        ir.contains("shl i16")
            && ir.contains("shift.result.overflow")
            && ir.contains("shift.overflow.trap"),
        "left shifts must check an exact widened result:\n{ir}"
    );
    assert!(
        ir.contains("ashr i8"),
        "expected arithmetic right shift:\n{ir}"
    );
    assert!(
        ir.contains("lshr i8"),
        "expected logical right shift:\n{ir}"
    );
    assert!(
        ir.matches("shift.count.out_of_range").count() >= 6,
        "ordinary and compound shifts must share count validation:\n{ir}"
    );
}

#[test]
fn vector_integer_shifts_trap_on_any_invalid_lane() {
    let root = temp_dir("vector_integer_shifts_trap_on_any_invalid_lane");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun unsignedLeft(lhs: u8x16, rhs: u8x16) u8x16 { lhs << rhs }
fun signedLeft(lhs: i8x16, rhs: i8x16) i8x16 { lhs << rhs }
fun unsignedRight(lhs: u8x16, rhs: u8x16) u8x16 { lhs >> rhs }
fun signedRight(lhs: i8x16, rhs: i8x16) i8x16 { lhs >> rhs }

fun compoundLeft(lhs: u8x16, rhs: u8x16) u8x16 {
    let mut value = lhs;
    value <<= rhs;
    value
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("icmp uge <16 x i8>")
            && ir.contains("shift.count.invalid.any")
            && ir.contains("shift.count.trap"),
        "expected any-lane vector count validation:\n{ir}"
    );
    assert!(
        ir.contains("icmp slt <16 x i8>") && ir.contains("shift.count.negative"),
        "expected signed vector count validation:\n{ir}"
    );
    assert!(
        ir.contains("shl <16 x i16>")
            && ir.contains("shift.result.overflow.any")
            && ir.contains("shift.overflow.trap"),
        "expected exact widened vector left shift:\n{ir}"
    );
    assert!(
        ir.contains("ashr <16 x i8>"),
        "expected arithmetic vector right shift:\n{ir}"
    );
    assert!(
        ir.contains("lshr <16 x i8>"),
        "expected logical vector right shift:\n{ir}"
    );
    assert!(
        ir.matches("shift.result.overflow.any").count() >= 3,
        "compound left shift must share vector checks:\n{ir}"
    );
}

#[test]
fn integer_division_and_remainder_trap_before_llvm_undefined_behavior() {
    let root = temp_dir("integer_division_and_remainder_trap_before_llvm_undefined_behavior");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun signedDiv(lhs: i32, rhs: i32) i32 {
    lhs / rhs
}

fun signedRem(lhs: i32, rhs: i32) i32 {
    lhs % rhs
}

fun unsignedDiv(lhs: u32, rhs: u32) u32 {
    lhs / rhs
}

fun unsignedRem(lhs: u32, rhs: u32) u32 {
    lhs % rhs
}

fun compoundDiv(lhs: i32, rhs: i32) i32 {
    let mut value = lhs;
    value /= rhs;
    value
}

fun compoundRem(lhs: u32, rhs: u32) u32 {
    let mut value = lhs;
    value %= rhs;
    value
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(ir.contains("divrem.zero"), "expected zero checks:\n{ir}");
    assert!(
        ir.contains("divrem.min"),
        "expected signed-min checks:\n{ir}"
    );
    assert!(
        ir.contains("divrem.negative_one"),
        "expected signed negative-one checks:\n{ir}"
    );
    assert!(
        ir.contains("divrem.trap") && ir.contains("call void @llvm.trap()"),
        "expected checked div/rem trap blocks:\n{ir}"
    );
    assert!(ir.contains("sdiv i32"), "expected signed division:\n{ir}");
    assert!(ir.contains("srem i32"), "expected signed remainder:\n{ir}");
    assert!(ir.contains("udiv i32"), "expected unsigned division:\n{ir}");
    assert!(
        ir.contains("urem i32"),
        "expected unsigned remainder:\n{ir}"
    );
}

#[test]
fn vector_integer_division_and_remainder_trap_on_any_invalid_lane() {
    let root = temp_dir("vector_integer_division_and_remainder_trap_on_any_invalid_lane");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun signedDiv(lhs: i8x16, rhs: i8x16) i8x16 { lhs / rhs }
fun signedRem(lhs: i8x16, rhs: i8x16) i8x16 { lhs % rhs }
fun unsignedDiv(lhs: u8x16, rhs: u8x16) u8x16 { lhs / rhs }
fun unsignedRem(lhs: u8x16, rhs: u8x16) u8x16 { lhs % rhs }

fun compoundDiv(lhs: i8x16, rhs: i8x16) i8x16 {
    let mut value = lhs;
    value /= rhs;
    value
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("icmp eq <16 x i8>")
            && ir.contains("divrem.min")
            && ir.contains("divrem.negative_one"),
        "expected lane-wise vector div/rem checks:\n{ir}"
    );
    assert!(
        ir.contains("divrem.traps.any")
            && ir.contains("bitcast <16 x i1>")
            && ir.contains("divrem.trap"),
        "expected any-lane vector div/rem trap:\n{ir}"
    );
    assert!(ir.contains("sdiv <16 x i8>"), "expected signed div:\n{ir}");
    assert!(ir.contains("srem <16 x i8>"), "expected signed rem:\n{ir}");
    assert!(
        ir.contains("udiv <16 x i8>"),
        "expected unsigned div:\n{ir}"
    );
    assert!(
        ir.contains("urem <16 x i8>"),
        "expected unsigned rem:\n{ir}"
    );
    assert!(
        ir.matches("divrem.traps.any").count() >= 5,
        "compound div must share vector checks:\n{ir}"
    );
}

#[test]
fn scalar_integer_arithmetic_traps_on_overflow() {
    let root = temp_dir("scalar_integer_arithmetic_traps_on_overflow");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun signedAdd(lhs: i8, rhs: i8) i8 { lhs + rhs }
fun unsignedAdd(lhs: u8, rhs: u8) u8 { lhs + rhs }
fun signedSub(lhs: i8, rhs: i8) i8 { lhs - rhs }
fun unsignedSub(lhs: u8, rhs: u8) u8 { lhs - rhs }
fun signedMul(lhs: i8, rhs: i8) i8 { lhs * rhs }
fun unsignedMul(lhs: u8, rhs: u8) u8 { lhs * rhs }
fun signedNeg(value: i8) i8 { -value }

fun compoundAdd(lhs: u8, rhs: u8) u8 {
    let mut value = lhs;
    value += rhs;
    value
}

fun main() i32 {
    signedAdd(1i8, 2i8) as i32
        + unsignedAdd(1u8, 2u8) as i32
        + signedSub(3i8, 1i8) as i32
        + unsignedSub(3u8, 1u8) as i32
        + signedMul(2i8, 3i8) as i32
        + unsignedMul(2u8, 3u8) as i32
        + signedNeg(1i8) as i32
        + compoundAdd(1u8, 2u8) as i32
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = output
        .modules
        .iter()
        .map(|module| module.ir.as_str())
        .collect::<String>();
    for intrinsic in [
        "llvm.sadd.with.overflow.i8",
        "llvm.ssub.with.overflow.i8",
        "llvm.smul.with.overflow.i8",
        "llvm.umul.with.overflow.i8",
    ] {
        assert!(ir.contains(intrinsic), "missing {intrinsic}:\n{ir}");
    }
    // Unsigned addition and subtraction check by comparing their operands,
    // which LLVM can prove from dominating conditions, and compute a result
    // flagged not to wrap; an overflow intrinsic would keep checks that
    // cannot fail.
    for intrinsic in ["llvm.uadd.with.overflow.i8", "llvm.usub.with.overflow.i8"] {
        assert!(!ir.contains(intrinsic), "unexpected {intrinsic}:\n{ir}");
    }
    for form in ["icmp ult i8", "sub nuw i8", "icmp ugt i8", "add nuw i8"] {
        assert!(ir.contains(form), "missing `{form}`:\n{ir}");
    }
    assert!(
        ir.contains("arith.trap") && ir.contains("call void @llvm.trap()"),
        "expected checked arithmetic trap blocks:\n{ir}"
    );
    assert!(
        !ir.contains("sub i8 0"),
        "integer negation must use checked subtraction:\n{ir}"
    );
}

// LLVM may lower any memory operation to `memcpy`, `memmove`, or `memset`, so
// every native program carries one compiler-builtins object that defines them;
// other builtins join that object only when reachable IR needs them.
#[test]
fn emits_one_compiler_builtins_object_per_native_program() {
    let root = temp_dir("emits_one_compiler_builtins_object_per_native_program");
    let plain = root.join("plain.nia");
    std::fs::write(
        &plain,
        r#"
fun main() i32 {
    40 + 2
}
"#,
    )
    .expect("write plain source");

    let codegen = codegen_program(plain.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_native_objects(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let names = output
        .link_inputs
        .as_slice()
        .iter()
        .map(|input| input.object.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names.len(),
        2,
        "one program object and the builtins object; empty declaration-only modules emit nothing: {names:?}"
    );
    assert!(names.contains(&"nia.compiler_builtins"), "{names:?}");

    let wide = root.join("wide.nia");
    std::fs::write(
        &wide,
        r#"
fun divrem(value: u128, by: u128) u128 {
    (value / by) + (value % by)
}
"#,
    )
    .expect("write wide source");

    let codegen = codegen_program(wide.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_native_objects(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert_eq!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .filter(|input| input.object.name == "nia.compiler_builtins")
            .count(),
        1,
        "u128 division should request exactly one compiler builtins object"
    );
    assert!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .any(|input| input.object.name == "nia.compiler_builtins"),
        "expected compiler builtins object in {:?}",
        output
            .link_inputs
            .as_slice()
            .iter()
            .map(|input| &input.object.name)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .find(|input| input.object.name == "nia.compiler_builtins")
            .map(|input| input.object.unit),
        Some(CodegenUnitId::CompilerBuiltins)
    );
}

// A support routine's name is the platform's, not the compiler's: Nia code
// may define one, and its definition takes precedence over the program's
// support routine at link time, as a C library's would.
#[test]
fn nia_definitions_of_support_routine_names_are_ordinary_definitions() {
    let root = temp_dir("nia_definitions_of_support_routine_names_are_ordinary_definitions");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun __udivti3(lhs: u128, rhs: u128) u128 {
    _ = rhs;
    lhs
}
extern fun memcpy(dest: &mut u8, source: &u8, len: usize) &mut u8 {
    _ = source;
    _ = len;
    dest
}
extern static mut __umodti3: u128;

fun divrem(value: u128, by: u128) u128 {
    (value / by) + (value % by)
}

fun main() i32 { 0 }
"#,
    )
    .expect("write source defining support routine names");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_native_objects(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .any(|input| input.object.unit == CodegenUnitId::CompilerBuiltins),
        "the program still has its support routines"
    );
}

// A definition of a support routine's name replaces Nia's routine for the
// calls generated code makes, so it must have the routine's signature on the
// target; one that does not is rejected where it is defined.
#[test]
fn support_routine_definitions_must_have_the_routine_signature() {
    let root = temp_dir("support_routine_definitions_must_have_the_routine_signature");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun memcpy(dest: &mut u8, source: &u8, len: u32) &mut u8 {
    _ = source;
    _ = len;
    dest
}

fun main() i32 { 0 }
"#,
    )
    .expect("write source defining memcpy with a narrow length");
    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_native_objects(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(
        output.diagnostics.iter().any(|diagnostic| {
            diagnostic.category() == nia_diagnostic::DiagnosticCategory::User
                && diagnostic.summary
                    == "definition of support routine `memcpy` has the wrong signature"
                && diagnostic
                    .notes
                    .iter()
                    .any(|note| note.contains("`ptr (ptr, ptr, i64)`"))
        }),
        "{:?}",
        output.diagnostics
    );
}

// A data support symbol, such as MSVC's `_fltused`, is defined by an
// `extern static` of the type generated code expects; a static cannot define
// a routine, nor a function a data symbol.
#[test]
fn support_symbol_definitions_must_match_their_kind_and_type() {
    let root = temp_dir("support_symbol_definitions_must_match_their_kind_and_type");
    let main = root.join("main.nia");
    let windows = LlvmCodegenOptions {
        target: nia_target::TargetConfig::parse("x86_64-pc-windows-msvc")
            .expect("maintained target"),
        ..LlvmCodegenOptions::default()
    };
    for (source, expected) in [
        ("extern static _fltused: i32 = 1;", None),
        (
            "extern static _fltused: u8 = 1;",
            Some("definition of support symbol `_fltused` has the wrong type"),
        ),
        (
            "extern fun _fltused() {}",
            Some("support symbol `_fltused` is data on this target"),
        ),
        (
            "extern static memcpy: usize = 0;",
            Some("support routine `memcpy` is a function on this target"),
        ),
    ] {
        std::fs::write(&main, format!("{source}\n\nfun main() i32 {{ 0 }}\n"))
            .expect("write source defining a support symbol");
        let codegen = codegen_program_for_target(
            main.to_string_lossy().into_owned(),
            "x86_64-pc-windows-msvc",
        );
        assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
        let output =
            emit_llvm_ir_with_options(&codegen.backend_lowering, &codegen.type_store, windows);
        match expected {
            None => assert!(
                output.diagnostics.is_empty(),
                "{source}: {:?}",
                output.diagnostics
            ),
            Some(expected) => assert!(
                output.diagnostics.iter().any(|diagnostic| {
                    diagnostic.category() == nia_diagnostic::DiagnosticCategory::User
                        && diagnostic.summary == expected
                }),
                "{source}: {:?}",
                output.diagnostics
            ),
        }
    }
}

#[test]
fn emits_compiler_builtins_for_wide_float_casts() {
    let root = temp_dir("emits_compiler_builtins_for_wide_float_casts");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun from32(value: f32) u128 {
    value as u128
}

fun from64(value: f64) u128 {
    value as u128
}

fun signedFrom32(value: f32) i128 {
    value as i128
}

fun signedFrom64(value: f64) i128 {
    value as i128
}

fun to32(value: u128) f32 {
    value as f32
}

fun to64(value: u128) f64 {
    value as f64
}

fun signedTo32(value: i128) f32 {
    value as f32
}

fun signedTo64(value: i128) f64 {
    value as f64
}
"#,
    )
    .expect("write float-to-u128 source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_native_objects(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert_eq!(
        output
            .link_inputs
            .as_slice()
            .iter()
            .filter(|input| input.object.unit == CodegenUnitId::CompilerBuiltins)
            .count(),
        1,
        "signed and unsigned f32/f64 casts must share one compiler-builtins object"
    );

    let thin = emit_thin_lto_modules(
        &codegen.backend_lowering,
        &codegen.type_store,
        LlvmCodegenOptions::default(),
    );
    assert!(thin.diagnostics.is_empty(), "{:?}", thin.diagnostics);
    // The support object is native code beside the LTO modules, not one of them.
    assert!(
        thin.modules
            .iter()
            .all(|module| module.key != CodegenUnitKey::CompilerBuiltins)
    );
    assert!(thin.support_object.is_some());
    let thin_objects = crate::emit_thin_lto_objects(
        thin,
        LlvmCodegenOptions::default(),
        crate::ThinLtoCodegenConfig {
            parallelism: 2,
            preserved_symbols: &[],
            backend_cache_directory: None,
        },
    );
    assert!(
        thin_objects.diagnostics.is_empty(),
        "{:?}",
        thin_objects.diagnostics
    );
    assert!(
        thin_objects
            .link_inputs
            .as_slice()
            .iter()
            .any(|input| input.key == CodegenUnitKey::CompilerBuiltins)
    );
}

#[test]
fn emits_unaligned_vector_load_builtin() {
    let root = temp_dir("emits_unaligned_vector_load_builtin");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun load(ptr: &u8) u8x8 {
    std::builtin::loadUnaligned[u8x8](ptr)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);

    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    assert!(
        ir.contains("load <8 x i8>, ptr %") && ir.contains("align 1"),
        "expected explicit align-1 vector load:\n{ir}"
    );
}

// A program exports exactly its `extern` symbols: canonical Nia symbols bind
// within the linked image, so linking Nia objects into another language's
// program adds only the names the source declared `extern`.
#[test]
fn only_extern_symbols_keep_default_visibility() {
    let root = temp_dir("only_extern_symbols_keep_default_visibility");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
extern fun puts(s: &u8) i32;
static hello: [u8; 6] = b"hello\0";
static mut calls: i32 = 0;

pub extern fun add(a: i32, b: i32) i32 {
    calls += 1;
    helper(a) + b
}

fun helper(value: i32) i32 {
    _ = puts(&hello[0]);
    value
}

fun main() i32 { add(1, 2) }
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;

    assert!(ir.contains("define i32 @add("), "{ir}");
    assert!(ir.contains("declare i32 @puts("), "{ir}");
    for line in ir.lines().filter(|line| {
        (line.starts_with("define ") || line.starts_with("declare ") || line.starts_with('@'))
            && line.contains("@_N")
    }) {
        let symbol = line
            .split_whitespace()
            .find(|word| word.starts_with("@_N"))
            .expect("canonical symbol");
        let hidden = if line.starts_with('@') {
            line.contains(" hidden ")
        } else {
            line.split(symbol)
                .next()
                .is_some_and(|prefix| prefix.contains(" hidden "))
        };
        assert!(hidden, "canonical symbol is not hidden: {line}");
    }
}

#[test]
fn inline_never_functions_are_noinline_for_llvm() {
    let root = temp_dir("inline_never_functions_are_noinline_for_llvm");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
@[inlineNever]
fun kept(value: i32) i32 {
    value + 1
}

fun free(value: i32) i32 {
    value + 2
}

fun main() i32 {
    kept(1) + free(2)
}
"#,
    )
    .expect("write test source");

    let codegen = codegen_program(main.to_string_lossy().into_owned());
    assert!(codegen.diagnostics.is_empty(), "{:?}", codegen.diagnostics);
    let output = emit_llvm_ir(&codegen.backend_lowering, &codegen.type_store);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let ir = &output.modules[0].ir;
    let definition = |name: &str| {
        let symbol = mangled_symbol(ir, '@', name);
        ir.lines()
            .find(|line| line.starts_with("define") && line.contains(&format!("{symbol}(")))
            .unwrap_or_else(|| panic!("missing {name}:\n{ir}"))
            .to_owned()
    };
    let attributes = |line: &str| {
        let group = line
            .rsplit_once('#')
            .map(|(_, group)| group.trim_end_matches(" {").to_owned());
        group.and_then(|group| {
            ir.lines()
                .find(|candidate| candidate.starts_with(&format!("attributes #{group} ")))
                .map(str::to_owned)
        })
    };
    let kept = definition("kept");
    assert!(
        attributes(&kept).is_some_and(|group| group.contains("noinline")),
        "{kept}\n{ir}"
    );
    let free = definition("free");
    assert!(
        !attributes(&free).is_some_and(|group| group.contains("noinline")),
        "{free}\n{ir}"
    );
}
