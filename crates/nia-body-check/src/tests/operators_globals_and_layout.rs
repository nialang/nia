// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

fn integer_literal_tys(expr: &nia_body_ir::TypedExpr, out: &mut Vec<nia_ids::InternedTyId>) {
    match &expr.kind {
        nia_body_ir::TypedExprKind::Integer(_) => out.push(expr.ty),
        nia_body_ir::TypedExprKind::Call { args, .. } => {
            for arg in args {
                integer_literal_tys(arg, out);
            }
        }
        nia_body_ir::TypedExprKind::Cast { expr, .. }
        | nia_body_ir::TypedExprKind::Unary { expr, .. } => integer_literal_tys(expr, out),
        _ => {}
    }
}

fn main_tail_integer_literal_tys(checked: &BodyCheck) -> Vec<nia_ids::InternedTyId> {
    let body = checked
        .ir
        .function_bodies
        .values()
        .next()
        .expect("main body");
    let mut out = Vec::new();
    integer_literal_tys(body.tail.as_deref().expect("main tail"), &mut out);
    out
}

#[test]
fn checks_unary_operator_builtin_traits() {
    let checked = pipeline(
        r#"
fun main(flag: bool, bits: u32, x: i32) bool {
    let mut neg = -x;
    let mut flipped = ~bits;
    let mut logical = not flag;
    neg < 0 and flipped != bits and logical
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn lowers_const_value_binary_operator_suffix_literal_types() {
    let checked = pipeline(
        r#"
const group_width: usize = 8usize;

fun main() usize {
    group_width - 1usize
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let usize_ty = checked
        .type_store
        .append_for_module(checked.module_id)
        .intern(nia_ty::TyKind::Primitive(nia_ty::PrimitiveTy::Usize))
        .expect("intern usize type");
    assert_eq!(main_tail_integer_literal_tys(&checked), vec![usize_ty]);
}

#[test]
fn lowers_negative_suffix_literal_cast_source_type() {
    let checked = pipeline(
        r#"
fun main() usize {
    (-1isize) as usize
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let isize_ty = checked
        .type_store
        .append_for_module(checked.module_id)
        .intern(nia_ty::TyKind::Primitive(nia_ty::PrimitiveTy::Isize))
        .expect("intern isize type");
    assert_eq!(main_tail_integer_literal_tys(&checked), vec![isize_ty]);
}

#[test]
fn infers_unsuffixed_left_literal_from_binary_peer() {
    let checked = pipeline(
        r#"
fun divide(size: usize) usize {
    64 / size
}

fun compare(size: usize) bool {
    1 < size
}

fun equal(size: usize) bool {
    1 == size
}

fun divideFloat(value: f32) f32 {
    1.0 / value
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn does_not_infer_numeric_literal_from_non_numeric_binary_peer() {
    let checked = pipeline(
        r#"
fun main(flag: bool) bool {
    1 == flag
}
"#,
    );
    assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
    assert!(
        checked.diagnostics[0]
            .summary
            .contains("trait bound not satisfied: i32: Eq[bool]"),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics[0]
            .notes
            .iter()
            .any(|note| { note.contains("visible implementation") && note.contains("Eq[bool]") })
    );
    assert!(
        checked.diagnostics[0]
            .help
            .iter()
            .any(|help| help.contains("provide an implementation")
                || help.contains("matching implementation"))
    );
}

#[test]
fn explicit_left_numeric_suffix_is_not_overridden_by_binary_peer() {
    let checked = pipeline(
        r#"
fun main(size: usize) u32 {
    64u32 / size
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: u32: Div[usize]")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_vector_operator_builtin_traits() {
    let checked = pipeline(
        r#"
fun add(lhs: u8x16, rhs: u8x16) u8x16 {
    lhs + rhs
}

fun bitwise(lhs: boolx16, rhs: boolx16) boolx16 {
    lhs & rhs
}

fun compare(lhs: f32x4, rhs: f32x4) boolx4 {
    lhs < rhs
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_boolean_vector_arithmetic() {
    let checked = pipeline(
        r#"
fun add(lhs: boolx16, rhs: boolx16) boolx16 {
    lhs + rhs
}

fun negate(value: boolx16) boolx16 {
    -value
}
"#,
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: boolx16: Add[boolx16]")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: boolx16: Neg")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_vector_shift_operand_shapes() {
    let checked = pipeline(
        r#"
fun valid(lhs: u8x16, rhs: u8x16) u8x16 { lhs << rhs }
fun scalarCount(lhs: u8x16, rhs: u8) u8x16 { lhs << rhs }
fun wrongLanes(lhs: u8x16, rhs: u8x8) u8x16 { lhs >> rhs }
fun boolLanes(lhs: boolx16, rhs: boolx16) boolx16 { lhs << rhs }
"#,
    );

    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("trait bound not satisfied"))
            .count(),
        3,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn rejects_unary_operators_without_builtin_trait_impls() {
    let checked = pipeline(
        r#"
fun main(flag: bool, x: i32) bool {
    let mut bad_bits = ~flag;
    let mut bad_not = not x;
    bad_bits or bad_not
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: bool: BitNot")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: i32: Not")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_compound_assignment_operator_trait_and_output() {
    let checked = pipeline(
        r#"
fun invalidOperand() usize {
    let mut value = true;
    value += false;
    0
}

fun update[T](value: T, rhs: T) T
where T: Add[T, Output = T] {
    let mut result = value;
    result += rhs;
    result
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("bool: Add[bool]")),
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| !diagnostic.summary.contains("bool: Add[bool]"))
            .count(),
        0,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn char_supports_builtin_equality_and_ordering() {
    let checked = pipeline(
        r#"
fun main(a: char, b: char, n: u32) bool {
    let mut eq = a == b;
    let mut ne = a != b;
    let mut lt = a < b;
    let mut le = a <= b;
    let mut gt = a > b;
    let mut ge = a >= b;
    let mut bad = a == n;
    eq or ne or lt or le or gt or ge or bad
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("char: Eq[u32]")),
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("char: Eq[char]")
                || diagnostic.summary.contains("char: Ord[char]"))
            .count(),
        0,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn generic_layout_builtins_require_sized_bound() {
    let checked = pipeline(
        r#"
fun bytes[T]() usize
where T: Sized {
    std::builtin::size[T]() + std::builtin::align[T]()
}

fun main() usize {
    bytes[i32]()
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let rejected = pipeline(
        r#"
fun bytes[T]() usize {
    std::builtin::size[T]()
}

fun main() usize {
    bytes[i32]()
}
"#,
    );
    assert!(
        rejected
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("requires T: Sized")),
        "{:?}",
        rejected.diagnostics
    );
}

#[test]
fn checks_open_enum_integer_casts_and_match_exhaustiveness() {
    let checked = pipeline(
        r#"
enum Flag: u8 {
    A,
    B,
    _,
}

enum Closed {
    A,
    B,
}

fun open_cast() Flag {
    3 as Flag
}

fun bad_open_cast() Flag {
    256 as Flag
}

fun closed_cast() Closed {
    3 as Closed
}

fun missing_open_default(flag: Flag) i32 {
    match flag {
        Flag::A => return 1,
        Flag::B => return 2,
    }
    0
}

fun with_open_default(flag: Flag) i32 {
    match flag {
        Flag::A => return 1,
        Flag::B => return 2,
        3 => return 3,
        256 => return 4,
        _ => return 0,
    }
    0
}

fun closed_integer_pattern(closed: Closed) i32 {
    match closed {
        0 => return 0,
        _ => return 1,
    }
    0
}
"#,
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("invalid cast"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("non-exhaustive match"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("i32 to Flag")),
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("out of range for Flag backing type"))
            .count(),
        2,
        "{:?}",
        checked.diagnostics
    );
    let backing_diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("out of range for Flag backing type")
        })
        .expect("enum backing range diagnostic");
    assert!(
        backing_diagnostic
            .notes
            .iter()
            .any(|note| note.contains("uses `u8` as its backing type"))
    );
    assert!(
        backing_diagnostic
            .help
            .iter()
            .any(|help| help.contains("widen the enum backing type to `u16`"))
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("type mismatch in match pattern")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_shift_operators() {
    let checked = pipeline(
        r#"
fun main(flag: bool, wide: u128, count: u32) i32 {
    let mut x = 1 << 3;
    let mut y = x >> 1;
    let mut high = wide >> count;
    let mut z = x << flag;
    let mut bad = flag << 1;
    _ = high;
    y + z + bad
}

"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("shift count must be an integer type, got bool")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("trait bound not satisfied: bool: Shl[i32]")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn suppresses_shift_count_shape_for_error_recovery() {
    let checked = pipeline(
        r#"
fun main() () {
    _ = 1 << missing;
}
"#,
    );
    let summaries = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        summaries
            .iter()
            .filter(|summary| summary.starts_with("unknown value `missing`"))
            .count(),
        1,
        "{summaries:?}"
    );
    assert!(
        summaries
            .iter()
            .all(|summary| !summary.contains("shift count must be an integer")),
        "{summaries:?}"
    );
}

#[test]
fn checks_global_initializers_and_inferred_global_types() {
    let checked = pipeline(
        r#"
static mut counter = 1;
static mut flag = true;
static limit = 10;
static mut bad: bool = 1;

fun main() i32 {
    counter = counter + 1;
    limit = 11;
    if flag { counter } else { limit }
}

"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("global initializer"))
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("static is immutable"))
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("global type is not available"))
    );
}

#[test]
fn tuple_const_static_initializers_publish_typed_data() {
    let checked = pipeline(
        r#"
const pair: (i32, i32) = (1, 2);
static copy: (i32, i32) = pair;
static copies: [(i32, i32); 1] = [pair];
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert_eq!(checked.ir.global_inits.len(), 2);
    assert!(checked.ir.global_inits.values().any(
        |init| matches!(init.as_ref(), nia_static_ir::StaticInit::Tuple(values) if values.len() == 2)
    ));
    assert!(checked.ir.global_inits.values().any(|init| {
        matches!(init.as_ref(), nia_static_ir::StaticInit::Array(values)
            if matches!(values.as_slice(), [nia_static_ir::StaticInit::Tuple(tuple)] if tuple.len() == 2))
    }));
}

/// Each refused const value kind must report, not just decline.
///
/// Optional and enum were each confirmed to reach a linked executable as
/// zeroed storage: the present optional read as `null`, and the enum held a
/// value outside its declared variant set.
#[test]
fn each_unrepresentable_const_static_kind_reports_its_kind() {
    for (kind, source) in [
        (
            "optional",
            r#"
const value: ?i32 = ?5i32;
static copy: ?i32 = value;
"#,
        ),
        (
            "enum",
            r#"
enum Code: i32 { A = 7, B = 9 }
const value: Code = Code::A;
static copy: Code = value;
"#,
        ),
    ] {
        let checked = pipeline(source);
        assert!(
            checked.ir.global_inits.is_empty(),
            "{kind}: {:?}",
            checked.ir.global_inits
        );
        assert!(
            checked.diagnostics.iter().any(|diagnostic| {
                let message = &diagnostic.summary;
                message.contains("not representable as static data") && message.contains(kind)
            }),
            "{kind}: {:?}",
            checked.diagnostics
        );
    }
}

#[test]
fn named_aggregate_const_static_initializers_publish_typed_data() {
    let checked = pipeline(
        r#"
struct Config { values: [i32; 2], enabled: bool }
const values: [i32; 2] = [1, 2];
const config: Config = Config { values: values, enabled: true };
static valuesCopy: [i32; 2] = values;
static configCopy: Config = config;
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert_eq!(checked.ir.global_inits.len(), 2);
    assert!(checked
        .ir
        .global_inits
        .values()
        .any(|init| matches!(init.as_ref(), nia_static_ir::StaticInit::Array(values) if values.len() == 2)));
    assert!(checked
        .ir
        .global_inits
        .values()
        .any(|init| matches!(init.as_ref(), nia_static_ir::StaticInit::Struct(fields) if fields.len() == 2)));
}

#[test]
fn checks_mutable_references_to_static_storage() {
    let checked = pipeline(
        r#"
static immutable: i32 = 1;
static mut mutable: i32 = 2;

fun main() i32 {
    let read_only: &i32 = &immutable;
    let writable: &mut i32 = &mut mutable;
    let bad: &mut i32 = &mut immutable;
    read_only.* + writable.* + bad.*
}
"#,
    );

    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("static is immutable")),
        "{:?}",
        checked.diagnostics
    );
}

/// Implicit addresses apply to every element, not only the whole initializer.
///
/// A function item or static named inside an aggregate was lowered as a
/// plain name and silently published nothing, so a linked executable held a
/// null function pointer and crashed when calling through it.
#[test]
fn nested_function_and_static_addresses_publish_addresses() {
    let checked = pipeline(
        r#"
fun next(value: i32) i32 { value + 1 }
static target: i32 = 5;
static table: [&fun(i32) i32; 2] = [next, next];
static repeated: [&fun(i32) i32; 3] = [next; 3];
static pair: (i32, &fun(i32) i32) = (1, next);
static pointers: [&i32; 1] = [target];
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert_eq!(checked.ir.global_inits.len(), 5);
    fn has_address(init: &nia_static_ir::StaticInit) -> bool {
        match init {
            nia_static_ir::StaticInit::AddrOfFunction { .. }
            | nia_static_ir::StaticInit::AddrOfData(_)
            | nia_static_ir::StaticInit::Slice { .. } => true,
            nia_static_ir::StaticInit::Array(values) | nia_static_ir::StaticInit::Tuple(values) => {
                !values.is_empty()
                    && values.iter().all(|value| {
                        has_address(value) || matches!(value, nia_static_ir::StaticInit::Int(_))
                    })
            }
            nia_static_ir::StaticInit::Repeat { value, .. } => has_address(value),
            _ => false,
        }
    }
    for init in checked.ir.global_inits.values() {
        if !matches!(init.as_ref(), nia_static_ir::StaticInit::Int(_)) {
            assert!(has_address(init), "{init:?}");
        }
    }
}

/// A temporary whose address a static initializer takes is static data of its
/// own: a string literal where a slice is expected, an explicit `&` or
/// `&mut` of a value, or a `const`, which has no storage. A static named where
/// a slice is expected is sliced in place.
#[test]
fn static_temporaries_and_slices_publish_data_addresses() {
    use nia_static_ir::{StaticDataAddress, StaticInit};

    let checked = pipeline(
        r#"
const limit: i32 = 7;
static backing: [u8; 3] = [9, 8, 7];
static names: [&[char]; 2] = ["ab", "c"];
static whole: &[u8] = backing;
static count: &i32 = &limit;
static scratch: &mut [i32] = &mut [1, 2];
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let inits = checked
        .ir
        .global_inits
        .values()
        .map(|init| init.as_ref().clone())
        .collect::<Vec<_>>();
    let temporary_slice = |init: &StaticInit, expected: &[u32], mutable_expected: bool| {
        matches!(
            init,
            StaticInit::Slice {
                data: StaticDataAddress::Temporary { value, mutable, .. },
                len,
            } if *mutable == mutable_expected
                && *len == expected.len() as u64
                && matches!(value.as_ref(), StaticInit::Chars(chars) if chars == expected)
        )
    };
    assert!(
        inits.iter().any(|init| matches!(
            init,
            StaticInit::Array(elems)
                if elems.len() == 2
                    && temporary_slice(&elems[0], &['a' as u32, 'b' as u32], false)
                    && temporary_slice(&elems[1], &['c' as u32], false)
        )),
        "{inits:?}"
    );
    assert!(
        inits.iter().any(|init| matches!(
            init,
            StaticInit::Slice { data: StaticDataAddress::Global { path, .. }, len: 3 }
                if path.is_empty()
        )),
        "{inits:?}"
    );
    assert!(
        inits.iter().any(|init| matches!(
            init,
            StaticInit::AddrOfData(StaticDataAddress::Temporary { value, mutable: false, .. })
                if matches!(value.as_ref(), StaticInit::Int(value) if value.bits() == 7)
        )),
        "{inits:?}"
    );
    assert!(
        inits.iter().any(|init| matches!(
            init,
            StaticInit::Slice {
                data: StaticDataAddress::Temporary { mutable: true, .. },
                len: 2,
            }
        )),
        "{inits:?}"
    );
}

/// Static data cannot run code or read run-time pointers, whether or not its
/// address is taken; each refusal is reported once.
#[test]
fn static_addresses_of_code_or_pointer_reads_are_reported() {
    let checked = pipeline(
        r#"
static target: u8 = 1;
static pointer: &u8 = &target;
static read: &u8 = &pointer.*;
static block: &i32 = &{ 1 + 2 };
"#,
    );
    let summaries = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        summaries,
        [
            "global address initializer cannot dereference runtime pointers",
            "global initializer is not representable as static data yet",
        ],
        "{:?}",
        checked.diagnostics
    );
}

/// A static's value is run-time storage, which static data cannot copy. It
/// was refused without a report and the static silently held zero.
#[test]
fn reading_another_static_value_is_reported() {
    let checked = pipeline(
        r#"
static source: i32 = 5;
static copy: i32 = source;
static copies: [i32; 1] = [source];
"#,
    );
    assert_eq!(
        checked.ir.global_inits.len(),
        1,
        "{:?}",
        checked.ir.global_inits
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary
                == "a static initializer cannot read the value of another static")
            .count(),
        2,
        "{:?}",
        checked.diagnostics
    );
}
