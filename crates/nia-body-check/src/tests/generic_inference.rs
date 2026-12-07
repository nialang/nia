// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn explicit_const_arguments_use_semantic_values_and_types() {
    for source in [
        "const W: usize = 4; fun f[N: usize]() usize { N } fun main() usize { f[W]() }",
        "fun f[N: usize]() usize { N } fun main() usize { const W: usize = 4; f[W]() }",
        "fun f[N: usize]() usize { N } fun g[N: usize]() usize { const W = N; f[W]() } fun main() usize { g[3]() }",
    ] {
        let checked = pipeline(source);
        assert!(
            checked.diagnostics.is_empty(),
            "{source}\n{:?}",
            checked.diagnostics
        );
    }
    let checked = pipeline("fun f[N: usize]() usize { N } fun g[B: bool]() usize { f[B]() }");
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|d| d.summary.contains("const generic argument")),
        "{:?}",
        checked.diagnostics
    );
    let checked = pipeline("fun f[B: bool]() usize { let a = [0u8; B]; 0 }");
    assert!(
        checked.diagnostics.iter().any(|d| d
            .summary
            .contains("array repeat count must have type `usize`")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn recursive_associated_projection_normalization_terminates() {
    let checked = pipeline(
        r#"
trait Source[N: usize] {
    type Item;
}

struct Box[N: usize] {}

extend[N: usize] Box[N] : Source[N] {
    type Item = [Self as Source[N]]::Item;
}

fun main() i32 {
    let value: [Box[3] as Source[3]]::Item = 0;
    value
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.summary.contains("stack overflow")),
        "recursive projections must terminate without overflowing: {:?}",
        checked.diagnostics
    );
}

#[test]
fn infers_generic_function_type_arguments_from_call_arguments() {
    let checked = pipeline(
        r#"
struct Box[T] {
    value: T,
}

fun id[T](value: T) T { value }
fun unbox[T](box: Box[T]) T { box.value }
fun deref_id[T](value: &T) T { value.* }
fun choose[T](left: T, right: T) T { left }

fun main(box: Box[i32], ptr: & i32, flag: bool) i32 {
    let mut a: i32 = id(1);
    let mut b: i32 = unbox(box);
    let mut c: i32 = deref_id(ptr);
    _ = choose(1, flag);
    a + b + c
}
"#,
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer"))
    );
    assert!(checked.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .summary
            .contains("conflicting inferred type for generic parameter `T`")
    }));
}

#[test]
fn infers_generic_types_through_implicit_pointer_and_slice_adjustments() {
    let checked = pipeline(
        r#"
fun read[T](value: &T) T where T: Sized { value.* }
fun write[T](value: &mut T) T where T: Sized { value.* }
fun first[T](values: &[T]) T { values[0] }

fun main() i32 {
    let mut value = 7;
    read(value) + write(value) + first([5, 6])
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_generic_types_through_adjustments_inside_tuple_and_array_literals() {
    let checked = pipeline(
        r#"
fun tuple[T](value: (&T,)) T where T: Sized { value.0.* }
fun array[T](values: [&T; 2]) T where T: Sized { values[0].* }
fun optional[T](value: ?&T) () where T: Sized { _ = value; () }

fun main() i32 {
    let left = 3;
    let right = 4;
    optional(?left);
    tuple((left,)) + array([left, right])
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn invalid_mutable_address_keeps_inference_and_reports_the_adjustment_error() {
    let checked = pipeline(
        r#"
fun write[T](value: &mut T) () where T: Sized { () }

fun main() () {
    let value = 1;
    write(value);
}
"#,
    );

    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.summary.contains("expected &mut i32, got i32") }),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().all(|diagnostic| {
            !diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn invalid_mutable_slice_keeps_element_inference_and_reports_mutability() {
    let checked = pipeline(
        r#"
fun write[T](values: &mut [T]) () where T: Sized { () }

fun main() () {
    let values = [1, 2];
    write(values);
}
"#,
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .summary
                .contains("expected &mut [i32], got [i32; 2]")
        }),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().all(|diagnostic| {
            !diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn generic_inference_uses_result_context_before_implicit_address_adjustment() {
    let checked = pipeline(
        r#"
fun read[T](value: &T) T where T: Sized { value.* }

fun main() i32 {
    let mut value = 7;
    let result: i32 = read(value);
    result
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn inferred_generic_pointer_arguments_report_conflicting_value_types() {
    let checked = pipeline(
        r#"
fun same[T](left: &T, right: &T) () where T: Sized { () }

fun main() () {
    let left = 1i32;
    let right = true;
    same(left, right);
}
"#,
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .summary
                .contains("conflicting inferred type for generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn infers_generic_function_type_arguments_from_expected_return_type() {
    let checked = pipeline(
        r#"
fun id[T](value: T) T { value }
fun choose[T](left: T, right: T) T { left }

fun from_return() i32 {
    id(1)
}

fun main() i32 {
    let mut a: i32 = id(1);
    let mut b: usize = id(1);
    let mut c: i32 = choose(id(1), 2);
    _ = id(1);
    a + b as i32 + c + from_return()
}
"#,
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("function body")),
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("cannot infer generic parameter `T`"))
            .count(),
        0,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn infers_generic_from_array_layout_builtin_and_marker() {
    let checked = pipeline(
        r#"
fun inspect[T](value: [u8; std::builtin::size[T]()], marker: T) T {
    _ = value;
    marker
}

fun main() i32 {
    inspect([1u8, 2u8, 3u8, 4u8], 1i32)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_generic_type_from_array_layout_builtin_operand() {
    let checked = pipeline(
        r#"
fun inspect[T](value: [u8; std::builtin::size[T]()]) usize {
    _ = value;
    0usize
}

fun caller(value: [u8; std::builtin::size[i32]()]) usize {
    inspect(value)
}

fun main(value: [u8; std::builtin::size[i32]()]) usize {
    caller(value)
}
"#,
    );
    assert!(
        checked.diagnostics.iter().all(|diagnostic| {
            !diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn rejects_array_layout_builtin_length_mismatch_after_type_inference() {
    let checked = pipeline(
        r#"
fun inspect[T](value: [u8; std::builtin::size[T]()], marker: T) T {
    _ = value;
    marker
}

fun main() i32 {
    inspect([1u8, 2u8, 3u8], 1i32)
}
"#,
    );
    assert!(!checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn reports_missing_generic_type_hidden_in_array_layout_builtin() {
    let checked = pipeline(
        r#"
fun inspect[T](value: [u8; std::builtin::size[T]()]) usize {
    _ = value;
    0usize
}

fun main() usize {
    inspect([1u8, 2u8, 3u8, 4u8])
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().all(|diagnostic| {
            !diagnostic
                .summary
                .contains("array length is not a valid constant")
        }),
        "{:?}",
        checked.diagnostics
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        })
        .expect("missing generic diagnostic");
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| { note.contains("not determined by the call arguments") })
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| { help.contains("provide an explicit type argument for `T`") })
    );
}

#[test]
fn explains_conflicting_generic_inference_with_actionable_help() {
    let checked = pipeline(
        r#"
fun choose[T](left: T, right: T) T { left }

fun main() i32 {
    choose(1, true)
}
"#,
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("conflicting inferred type for generic parameter `T`")
        })
        .expect("conflicting generic diagnostic");
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| { note.contains("already inferred as") && note.contains("requires") })
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| { help.contains("make the arguments agree") })
    );
}

#[test]
fn explains_conflicting_const_generic_inference_with_values_and_help() {
    let checked = pipeline(
        r#"
fun same[N: usize](left: [i32; N], right: [i32; N]) () {
    _ = left;
    _ = right;
}

fun main(left: [i32; 2], right: [i32; 3]) () {
    same(left, right)
}
"#,
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("conflicting inferred value for const generic parameter `N`")
        })
        .expect("conflicting const generic diagnostic");
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| { note.contains("inferred as `2`") && note.contains("requires `3`") })
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| { help.contains("provide an explicit const argument for `N`") })
    );
}

#[test]
fn conflicting_symbolic_const_arguments_name_their_source_expressions() {
    let checked = pipeline(
        r#"
struct Buffer[N: usize] {
    bytes: [u8; N],
}

fun same[N: usize](left: Buffer[N], right: Buffer[N]) () {
    _ = left;
    _ = right;
}

fun caller[M: usize](left: Buffer[M + 1], right: Buffer[M + 2]) () {
    same(left, right)
}
"#,
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("conflicting inferred value for const generic parameter `N`")
        })
        .expect("conflicting symbolic const generic diagnostic");
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| note.contains("`M + 1`") && note.contains("`M + 2`")),
        "the note should identify both source expressions: {:?}",
        diagnostic.notes
    );
}

#[test]
fn rejects_implicit_trailing_generic_argument_inference() {
    let checked = pipeline(
        r#"
fun keep_first[T, U](left: T, right: U) T {
    _ = right;
    left
}

fun main() i32 {
    keep_first[i32](7, true)
}
"#,
    );
    assert!(checked.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .summary
            .contains("generic argument count mismatch: expected 2, got 1")
    }));
    assert!(checked.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .summary
            .contains("use `_` for arguments that should be inferred")
    }));
}

#[test]
fn explicit_generic_inference_placeholders_cover_type_and_const_parameters() {
    let checked = pipeline(
        r#"
fun keep_first[T, U](left: T, right: U) T {
    _ = right;
    left
}

fun take_array[T, N: usize](xs: [T; N]) usize {
    _ = xs;
    N
}

fun main(xs: [u8; 4]) i32 {
    keep_first[i32, _](7, true) + take_array[_, _](xs) as i32
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_const_generic_array_lengths_from_call_arguments() {
    let checked = pipeline(
        r#"
fun take_array[T, N: usize](xs: [T; N]) usize {
    _ = xs;
    0usize
}

fun main(xs: [u8; 4]) usize {
    take_array(xs) + take_array[u8, 4](xs) + take_array[u8, _](xs)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instance_count = checked
        .facts
        .iter_generic_instantiations()
        .filter(|inst| !inst.const_args.is_empty())
        .count();
    assert_eq!(
        const_instance_count,
        3,
        "{:?}",
        checked
            .facts
            .iter_generic_instantiations()
            .collect::<Vec<_>>()
    );
}

#[test]
fn trait_object_vtable_instantiations_retain_const_arguments() {
    let checked = pipeline(
        r#"
trait Scaled[N: usize] {
    fun value(& self) usize { 8usize }
}

struct Meter {}

extend[N: usize] Meter : Scaled[N] {}

fun read(value: & Scaled[8]) usize {
    value.value()
}

fun main() usize {
    let meter = Meter {};
    read(& meter)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instances = checked
        .facts
        .iter_generic_instantiations()
        .filter(|instantiation| !instantiation.const_args.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(const_instances.len(), 1, "{const_instances:?}");
    assert!(const_instances.iter().all(|instantiation| matches!(
        instantiation.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 8
    )));
}

#[test]
fn trait_object_vtable_instantiations_include_inherited_default_methods() {
    let checked = pipeline(
        r#"
trait Base[N: usize] {
    fun value(& self) usize { N }
}

trait Child[N: usize] : Base[N] {
    fun child(& self) usize { 1usize }
}

struct Meter {}

extend[N: usize] Meter : Base[N] {}
extend[N: usize] Meter : Child[N] {}

fun read(value: & Child[8]) usize {
    value.value() + value.child()
}

fun main() usize {
    let meter = Meter {};
    read(& meter)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instances = checked
        .facts
        .iter_generic_instantiations()
        .filter(|instantiation| !instantiation.const_args.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(const_instances.len(), 2, "{const_instances:?}");
    assert!(const_instances.iter().all(|instantiation| matches!(
        instantiation.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 8
    )));
}

#[test]
fn trait_object_vtable_instantiations_deduplicate_diamond_supertraits() {
    let checked = pipeline(
        r#"
trait Base[N: usize] {
    fun base(& self) usize { N }
}

type BaseAlias[N: usize] = Base[N];

trait Left[N: usize] : BaseAlias[N] {
    fun left(& self) usize { 1usize }
}

trait Right[N: usize] : Base[N] {
    fun right(& self) usize { 2usize }
}

trait Root[N: usize] : Left[N] + Right[N] {
    fun top(& self) usize { 3usize }
}

struct Meter {}

extend[N: usize] Meter : Base[N] {}
extend[N: usize] Meter : Left[N] {}
extend[N: usize] Meter : Right[N] {}
extend[N: usize] Meter : Root[N] {}

fun read(value: & Root[8]) usize {
    value.left() + value.right() + value.top()
}

fun main() usize {
    let meter = Meter {};
    read(& meter)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instances = checked
        .facts
        .iter_generic_instantiations()
        .filter(|instantiation| !instantiation.const_args.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(const_instances.len(), 4, "{const_instances:?}");
    assert!(const_instances.iter().all(|instantiation| matches!(
        instantiation.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 8
    )));
}

#[test]
fn trait_object_vtable_guards_compare_const_values_semantically() {
    let checked = pipeline(
        r#"
trait Base[N: usize] {
    fun base(& self) usize { N }
}

type BaseAlias[N: usize] = Base[N];

trait Left[N: usize] : Base[N] {
    fun left(& self) usize { 1usize }
}

trait Right[N: usize] : BaseAlias[3usize] {
    fun right(& self) usize { 2usize }
}

trait Root[N: usize] : Left[N] + Right[N] {
    fun top(& self) usize { 3usize }
}

struct Meter {}

extend[N: usize] Meter : Base[N] {}
extend[N: usize] Meter : Left[N] {}
extend[N: usize] Meter : Right[N] {}
extend[N: usize] Meter : Root[N] {}

fun read(value: & Root[3]) usize {
    value.base() + value.left() + value.right() + value.top()
}

fun main() usize {
    let meter = Meter {};
    read(& meter)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instances = checked
        .facts
        .iter_generic_instantiations()
        .filter(|instantiation| !instantiation.const_args.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(const_instances.len(), 4, "{const_instances:?}");
    assert!(const_instances.iter().all(|instantiation| matches!(
        instantiation.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 3
    )));
}

#[test]
fn infers_const_generic_array_lengths_from_array_literal_arguments() {
    let checked = pipeline(
        r#"
fun take_array[T, N: usize](xs: [T; N]) usize {
    _ = xs;
    0usize
}

fun main() usize {
    take_array([1u8, 2u8, 3u8, 4u8])
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let const_instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|inst| !inst.const_args.is_empty())
        .expect("const generic instantiation");
    assert_eq!(const_instance.const_args.len(), 1);
    assert!(matches!(
        const_instance.const_args[0].value,
        nia_ty::ConstGenericValue::Int(value) if value.bits() == 4
    ));
}

#[test]
fn infers_const_generic_length_of_untyped_literal_for_known_element_type() {
    // The parameter fixes the element type, so the untyped literal takes it
    // instead of defaulting to `i32`, and its length gives `N`.
    let checked = pipeline(
        r#"
const fun count[N: usize](values: [usize; N]) usize {
    N
}

const AT_COMPILE_TIME: usize = count([4, 5, 6]);

fun main() usize {
    count([4, 5, 6]) + count([0; 2]) + AT_COMPILE_TIME
}

fun takes_bytes[N: usize](bytes: [u8; N]) () {
    _ = bytes;
}

fun out_of_range() () {
    takes_bytes([1, 300])
}
"#,
    );
    let summaries = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    assert!(summaries[0].contains("300"), "{summaries:?}");
    let lengths = checked
        .facts
        .iter_generic_instantiations()
        .filter_map(|inst| match inst.const_args.as_slice() {
            [arg] => match arg.value {
                nia_ty::ConstGenericValue::Int(value) => Some(value.bits()),
                _ => None,
            },
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert!(lengths.contains(&3) && lengths.contains(&2), "{lengths:?}");
}

#[test]
fn infers_type_and_const_generics_through_nominal_arguments() {
    let checked = pipeline(
        r#"
struct Buffer[T, N: usize] {
    value: T,
    items: [T; N],
}

fun inspect[T, N: usize](value: Buffer[T, N]) () {
    _ = value;
}

fun main(value: Buffer[i32, 4]) () {
    inspect(value)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|instance| !instance.const_args.is_empty())
        .expect("mixed type/const generic instantiation");
    assert_eq!(
        checked.type_store.get(instance.args[0]),
        Some(&nia_ty::TyKind::Primitive(nia_ty::PrimitiveTy::I32))
    );
    assert!(matches!(
        instance.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 4
    ));
}

#[test]
fn infers_type_generics_from_trait_object_associated_binding_keys() {
    let checked = pipeline(
        r#"
trait Parent[T] {
    type Item;
}

trait Child : Parent[i32] {}

fun inspect[T](value: &Child[[Self as Parent[T]]::Item = T]) () {
    _ = value;
}

fun main(value: &Child[[Self as Parent[i32]]::Item = i32]) () {
    inspect(value)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|instance| !instance.args.is_empty())
        .expect("associated-binding-key generic instantiation");
    assert_eq!(
        checked.type_store.get(instance.args[0]),
        Some(&nia_ty::TyKind::Primitive(nia_ty::PrimitiveTy::I32))
    );
}

#[test]
fn associated_binding_inference_skips_value_mismatch_candidates() {
    let checked = pipeline(
        r#"
trait Parent[T] {
    type Item;
}

trait Child : Parent[i32] + Parent[bool] + Parent[usize] {}

fun inspect[T, U](expected: U, value: &Child[
    [Self as Parent[T]]::Item = U,
    [Self as Parent[i32]]::Item = bool,
    [Self as Parent[usize]]::Item = bool,
]) () {
    _ = (expected, value);
}

fun main(value: &Child[
    [Self as Parent[i32]]::Item = bool,
    [Self as Parent[bool]]::Item = i32,
    [Self as Parent[usize]]::Item = bool,
]) () {
    inspect(0i32, value)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|instance| !instance.args.is_empty())
        .expect("associated-binding value candidate instantiation");
    assert_eq!(
        checked.type_store.get(instance.args[0]),
        Some(&nia_ty::TyKind::Primitive(nia_ty::PrimitiveTy::Bool))
    );
}

#[test]
fn associated_binding_inference_does_not_reuse_candidates() {
    let checked = pipeline(
        r#"
trait Slot[T] {
    type Item;
}

trait Both : Slot[i32] + Slot[bool] {}

struct Store {}

extend Store : Slot[i32] {
    type Item = bool;
}

extend Store : Slot[bool] {
    type Item = bool;
}

extend Store : Both {}

fun inspect[T](value: &Both[
    [Self as Slot[T]]::Item = bool,
    [Self as Slot[i32]]::Item = bool,
]) usize {
    _ = value;
    7
}

fun main() usize {
    let store = Store {};
    let value: &Both[
        [Self as Slot[i32]]::Item = bool,
        [Self as Slot[bool]]::Item = bool,
    ] = &store;
    inspect(value)
}
"#,
    );
    assert!(
        checked.diagnostics.is_empty(),
        "inference must backtrack to a distinct associated binding candidate: {:?}",
        checked.diagnostics
    );
}

#[test]
fn infers_const_generic_lengths_through_tuple_arguments() {
    let checked = pipeline(
        r#"
fun tupleLen[N: usize](value: ([i32; N], bool)) usize {
    _ = value;
    N
}

fun main(values: [i32; 3]) usize {
    tupleLen((values, true))
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|instance| !instance.const_args.is_empty())
        .expect("const generic tuple instantiation");
    assert!(matches!(
        instance.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 3
    ));
}

#[test]
fn infers_const_generic_lengths_through_callable_arguments() {
    let checked = pipeline(
        r#"
fun callableLen[N: usize](callback: &Fun([i32; N]) i32) usize {
    _ = callback;
    N
}

fun main(callback: &Fun([i32; 4]) i32) usize {
    callableLen(callback)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let instance = checked
        .facts
        .iter_generic_instantiations()
        .find(|instance| !instance.const_args.is_empty())
        .expect("const generic callable instantiation");
    assert!(matches!(
        instance.const_args.as_slice(),
        [nia_ty::ConstGenericArg {
            value: nia_ty::ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 4
    ));
}

#[test]
fn reconstructed_trait_object_types_match_structurally() {
    let checked = pipeline(
        r#"
trait Consumer[T] {
    fun consume(&self, value: T) T;
}

fun identity[T](value: &Consumer[T]) &Consumer[T] {
    value
}

fun main(value: &Consumer[i32]) &Consumer[i32] {
    identity(value)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn incompatible_pointer_does_not_seed_const_generic_length() {
    let checked = pipeline(
        r#"
fun selectLen[N: usize](first: &mut [i32; N], second: [i32; N]) usize {
    _ = first;
    _ = second;
    N
}

fun main(readonly: &[i32; 2], values: [i32; 3]) usize {
    selectLen(readonly, values)
}
"#,
    );

    assert!(!checked.diagnostics.is_empty());
    assert!(
        checked.diagnostics.iter().all(|diagnostic| !diagnostic
            .summary
            .contains("conflicting inferred value for const generic parameter")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn incompatible_late_tuple_field_does_not_seed_const_generic_length() {
    let checked = pipeline(
        r#"
fun tupleLen[N: usize](value: ([i32; N], &mut i32)) usize {
    _ = value;
    N
}

fun main(values: [i32; 2], readonly: &i32) usize {
    tupleLen((values, readonly))
}
"#,
    );

    assert!(!checked.diagnostics.is_empty());
    assert!(
        checked
            .facts
            .iter_generic_instantiations()
            .all(|instance| instance.const_args.is_empty()),
        "an incompatible tuple must not create a const-generic instance"
    );
}

#[test]
fn infers_range_bound_literals_from_peer_bound_type() {
    let checked = pipeline(
        r#"
fun take_range[T](bounds: T..T) T {
    bounds.end()
}

fun main(count: usize) usize {
    let mut from_suffix = take_range(0..4usize);
    let mut from_variable = take_range(0..count);
    from_suffix + from_variable
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_generic_function_input_from_where_predicate_impl_candidates() {
    let checked = pipeline_with_len_provider(
        r#"
trait DecodeFrom[Input] {
    fun decode(input: Input) Self;
}

struct Wrapped {}

struct Bytes {
    data: [u8; 3],
}

fun decode[T, Input](input: Input) T
where T: DecodeFrom[Input]
{
    [T]::decode(input)
}

extend i32 : DecodeFrom[&[char]] {
    fun decode(input: &[char]) i32 {
        input.len() as i32
    }
}

extend i32 : DecodeFrom[&[u8]] {
    fun decode(input: &[u8]) i32 {
        input.len() as i32
    }
}

extend i32 : DecodeFrom[Wrapped] {
    fun decode(input: Wrapped) i32 {
        _ = input;
        0
    }
}

fun main() i32 {
    let bytes: [u8; 3] = [1, 2, 3];
    let wrapped = Bytes { data: bytes };
    decode[i32, _](&"abc") + decode[i32, _](&bytes) + decode[i32, _](&wrapped.data)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_call_when_where_bound_associated_type_binding_mismatches() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Good {}
struct Bad {}

extend Good : Source {
    type Item = i32;
}

extend Bad : Source {
    type Item = bool;
}

fun require[T](value: T) ()
where T: Source[Item = i32]
{
    _ = value;
}

fun main(good: Good, bad: Bad) () {
    require(good);
    require(bad);
}
"#,
    );

    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("associated type binding not satisfied"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert!(checked.diagnostics.iter().any(|diagnostic| {
        diagnostic.summary.contains("Item") && diagnostic.summary.contains("expected i32, got bool")
    }));
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("Source::Item expected i32, got bool")
        })
        .expect("associated type mismatch diagnostic");
    assert!(diagnostic.notes.iter().any(|note| {
        note.contains("resolves `Source::Item` as `bool`") && note.contains("requires `i32`")
    }));
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| { help.contains("change the associated type definition") })
    );
}

#[test]
fn rejects_nominal_type_when_where_bound_associated_type_binding_mismatches() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Good {}
struct Bad {}

extend Good : Source {
    type Item = i32;
}

extend Bad : Source {
    type Item = bool;
}

struct Holder[T]
where T: Source[Item = i32]
{
    value: T,
}

fun accept(value: Holder[Good]) () {
    _ = value;
}

fun reject(value: Holder[Bad]) () {
    _ = value;
}
"#,
    );

    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains(
                "associated type binding not satisfied: Source::Item expected i32, got bool"
            ))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert!(checked.diagnostics.iter().all(|diagnostic| {
        !diagnostic
            .summary
            .contains("trait bound not satisfied: Good: Source")
    }));
}

#[test]
fn malformed_trait_impl_type_arity_cannot_infer_where_candidate() {
    let checked = pipeline_with_program_trait_impls(
        r#"
trait Marker {}

extend i32 : Marker {}

fun make[T]() i32
where T: Marker
{
    0
}

fun main() i32 {
    make[_]()
}
"#,
        |trait_impls| {
            let impl_signature = trait_impls
                .iter_mut()
                .next()
                .expect("Marker implementation");
            impl_signature.trait_args.push(impl_signature.target_ty);
        },
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .summary
                .contains("cannot infer generic parameter `T`")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn infers_generic_from_where_bound_associated_type_binding() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Box[T] {
    value: T,
}

extend[T] Box[T] : Source {
    type Item = T;
}

fun infer_item[S, Item](source: S) i32
where S: Source[Item = Item]
{
    _ = source;
    0
}

fun main(source: Box[i32]) i32 {
    infer_item[_, _](source)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn accepts_where_bound_associated_tuple_type() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Pair {}

extend Pair : Source {
    type Item = (i32, bool);
}

fun require[T](value: T) ()
where T: Source[Item = (i32, bool)]
{
    _ = value;
}

fun main(pair: Pair) () {
    require(pair);
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn accepts_where_bound_associated_tuple_with_semantic_const_types() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Box[N: usize] {}
struct Pair {}

extend Pair : Source {
    type Item = (Box[3], bool);
}

fun require[T](value: T) ()
where T: Source[Item = (Box[3usize], bool)]
{
    _ = value;
}

fun main(pair: Pair) () {
    require(pair);
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn associated_type_binding_candidate_does_not_leak_partial_inference() {
    let checked = pipeline(
        r#"
trait Source {
    type Item;
}

struct Box[T] {
    value: T,
}

extend[T] Box[T] : Source {
    type Item = T;
}

fun reject_pair[S, Item](source: S) i32
where S: Source[Item = (Item, Item)]
{
    _ = source;
    0
}

fun main(pair: Box[(i32, bool)]) i32 {
    reject_pair[_, _](pair)
}
"#,
    );

    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("cannot infer generic parameter `Item`"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn supertrait_associated_binding_is_available_in_default_method() {
    let checked = pipeline(
        r#"
trait Parent {
    type Item;
}

trait Child : Parent[Item = i32] {
    fun value(&self) i32 {
        let item: [Self as Parent]::Item = 7;
        item
    }
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn resolves_receiver_parse_facade_through_result_protocol() {
    let checked = pipeline_with_len_provider(
        r#"
trait From[Input] {
    fun from(input: Input) i32!Self;
}

extend[Unit] [Unit]
where Unit: Sized
{
    fun parse[T](&self) i32!T
    where T: From[&[Unit]]
    {
        [T]::from(self)
    }
}

extend i32 : From[&[char]] {
    fun from(input: &[char]) i32!i32 {
        if input.len() == 0 {
            1!
        } else {
            !(input.len() as i32)
        }
    }
}

fun main() i32 {
    match (&"nia").parse[i32]() {
        !value => value,
        _ => 0,
    }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn checks_fixed_prefix_of_variadic_extern_calls() {
    let checked = pipeline(
        r#"
extern fun printf(fmt: &u8, ...);

fun main(flag: bool) i32 {
    _ = printf(flag, 1);
    let mut s = b"hello\0";
    printf(&s[0], s);
    let mut sp = &s;
    printf(&s[0], sp.*);
    0
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("call argument"))
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.summary.contains("variadic argument")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.summary.contains("argument count mismatch"))
    );
}

#[test]
fn infers_generic_element_from_string_slice_pointer_coercion() {
    let checked = pipeline(
        r#"
fun first[T](value: &[T]) T {
    value[0]
}

fun main() char {
    first(&"nia")
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_generic_element_from_byte_string_slice_pointer_coercion() {
    let checked = pipeline(
        r#"
fun first[T](value: &[T]) T {
    value[0]
}

fun main() u8 {
    first(&b"nia")
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn infers_generic_element_from_mutable_array_slice_pointer() {
    let checked = pipeline(
        r#"
fun first[T](value: &mut [T]) T {
    value[0]
}

fun main(values: [i32; 2]) i32 {
    first(&mut values)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_readonly_array_pointer_for_mutable_slice_parameter() {
    let checked = pipeline(
        r#"
fun first[T](value: &mut [T]) T {
    value[0]
}

fun main(values: [i32; 2]) i32 {
    first(&values)
}
"#,
    );
    assert!(!checked.diagnostics.is_empty());
}

#[test]
fn structural_recovery_does_not_publish_generic_shape_cascade() {
    let checked = pipeline(
        r#"
fun choose[T](left: T, right: T) T { left }

fun main() () {
    _ = choose((missing, 1i32), (true, false));
}
"#,
    );
    let summaries = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        summaries
            .iter()
            .any(|summary| summary.contains("unknown value `missing`")),
        "{summaries:?}"
    );
    assert!(
        summaries.iter().all(|summary| {
            !summary.contains("conflicting inferred type")
                && !summary.contains("type mismatch in tuple element")
        }),
        "{summaries:?}"
    );
}

// An extension method whose `extend` block has a parameter the receiver does
// not determine, as `Target` in std's `mapError`: the closure argument's body
// determines it.
const MAP_ERROR: &str = r#"
enum Failure {
    A,
}

struct Code(u8)

struct Named {
    code: u8,
}

static fallback: Named = Named { code: 9 };
static table: [Named; 2] = [Named { code: 1 }, Named { code: 2 }];

extend[Value, Source, Target] Source!Value {
    fun mapErr(self, mapper: &Fun(Source) Target) Target!Value {
        match self {
            !value => !value,
            error! => mapper(error)!,
        }
    }
}

fun failing() Failure!i32 {
    Failure::A!
}

fun same[T](value: T) T {
    value
}

fun pick[T]() T {
    pick[T]()
}
"#;

#[test]
fn infers_extension_block_generics_from_closure_bodies() {
    for body in [
        r"fun f() Code!i32 { let v = failing().mapErr(\e -> Code(1)).?; !v }",
        r"fun f() Code!i32 { let v = failing().mapErr(\e: Failure -> Code(1)).?; !v }",
        r"fun f() Named!i32 { let v = failing().mapErr(\e -> fallback).?; !v }",
        r"fun f() Named!i32 { let v = failing().mapErr(\e -> table[0]).?; !v }",
        r"fun f() Code!i32 { let v = failing().mapErr(\_ -> Code(2)).?; !v }",
        r"fun f() Code!i32 { let v = failing().mapErr(\e -> same(Code(4))).?; !v }",
        r"fun f() i32 { match failing().mapErr(\e: Failure -> Code(3)) { !v => v, _! => 0 } }",
    ] {
        let source = format!("{MAP_ERROR}{body}");
        let checked = pipeline(&source);
        assert!(
            checked.diagnostics.is_empty(),
            "{body}\n{:?}",
            checked.diagnostics
        );
    }
}

/// A closure body whose own type cannot be inferred reports that, and
/// nothing about the `extend` block parameter it would have determined.
#[test]
fn reports_uninferable_closure_bodies_without_leaking_block_generics() {
    let source = format!(
        "{MAP_ERROR}{}",
        r"fun f() Code!i32 { let v = failing().mapErr(\e -> pick()).?; !v }"
    );
    let checked = pipeline(&source);
    let summaries: Vec<_> = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect();
    assert_eq!(
        summaries,
        ["cannot infer generic parameter `T`"],
        "{summaries:?}"
    );
}

#[test]
fn reports_extension_block_generics_nothing_determines() {
    let checked = pipeline(
        r#"
struct Holder[T] {
    value: T,
}

extend[T, U] Holder[T] {
    fun make(self) ?U {
        null
    }
}

fun f() i32 {
    let h: Holder[i32] = .{ value: 1 };
    let made = h.make();
    0
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary == "cannot infer generic parameter `U`"),
        "{:?}",
        checked.diagnostics
    );
}

/// An `extend` block parameter that only a where predicate determines is
/// inferred from it before the call requires every parameter.
#[test]
fn infers_extension_block_generics_from_where_predicates() {
    let checked = pipeline(
        r#"
trait Convert[Target] {
    fun convert(self) Target;
}

struct Source {
    value: i32,
}

struct Target {
    value: i32,
}

extend Source : Convert[Target] {
    fun convert(self) Target {
        Target { value: self.value }
    }
}

extend[T, S, To] S!T
where S: Convert[To]
{
    fun castError(self) To!T {
        match self {
            !ok => !ok,
            error! => error.convert()!,
        }
    }
}

fun main() i32 {
    let value: Source!i32 = Source { value: 1 }!;
    match value.castError() {
        !ok => ok,
        error! => error.value,
    }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

const ITEM_SOURCE: &str = r#"
trait Source {
    type Item;
    fun take(&mut self) ?[Self as Source]::Item;
}

struct Numbers {
    value: i32,
}

extend Numbers : Source {
    type Item = i32;

    fun take(&mut self) ?i32 {
        ?self.value
    }
}
"#;

#[test]
fn closure_parameter_is_inferred_through_a_callee_projection() {
    let checked = pipeline(&format!(
        r#"{ITEM_SOURCE}
fun applyFirst[S, F, R](source: S, mapper: F) ?R
where S: Source, F: Fun([S as Source]::Item) R
{{
    let mut source = source;
    if source.take() is ?item {{ ?mapper(item) }} else {{ null }}
}}

extend[S] S
where S: Source
{{
    fun mapFirst[F, R](self, mapper: F) ?R
    where F: Fun([S as Source]::Item) R
    {{
        applyFirst(self, mapper)
    }}
}}

fun main() i64 {{
    let free = applyFirst(Numbers {{ value: 1 }}, \item -> item as i64);
    let method = Numbers {{ value: 2 }}.mapFirst(\item -> item as i64);
    match (free, method) {{
        (?a, ?b) => a + b,
        _ => 0,
    }}
}}
"#
    ));
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn extension_where_clause_on_a_projection_is_checked_on_the_resolved_type() {
    let source = |item_bound: &str| {
        format!(
            r#"{ITEM_SOURCE}
trait Marker {{}}

extend {item_bound} : Marker {{}}

extend[S] S
where S: Source, [S as Source]::Item: Marker
{{
    fun marked(self) bool {{
        true
    }}
}}

fun main() bool {{
    Numbers {{ value: 1 }}.marked()
}}
"#
        )
    };
    let checked = pipeline(&source("i32"));
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let checked = pipeline(&source("bool"));
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("method `marked` is not available for `Numbers`")
            && diagnostic
                .primary_message()
                .is_some_and(|message| message.contains("requires `i32: Marker`"))),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn callable_argument_keeps_a_projection_on_the_body_parameter_rigid() {
    let checked = pipeline(
        r#"
trait Reader {
    type Error;

    fun read(&mut self) [Self as Reader]::Error!usize;
}

enum ReadFailure[E] {
    Read(E),
    Empty,
}

extend[Value, Source, Target] Source!Value {
    fun mapError(self, mapper: &Fun(Source) Target) Target!Value {
        match self {
            !value => !value,
            error! => mapper(error)!,
        }
    }
}

fun readOnce[R](reader: &mut R) ReadFailure[[R as Reader]::Error]!usize
where R: Reader
{
    let count = reader.read().mapError(.Read).?;
    !count
}

fun main() i32 { 0 }
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn closure_parameter_is_inferred_from_a_slice_reference_argument() {
    let checked = pipeline(
        r#"
fun apply[T, F, R](value: T, f: F) R
where F: Fun(T) R
{
    f(value)
}

fun main() i32 {
    let values = [3, 1, 4];
    apply(&values[..], \items -> items[0])
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn present_optional_literal_takes_its_type_from_the_other_branch() {
    let checked = pipeline(
        r#"
fun pick(choose: bool, other: ?u8) ?u8 {
    let picked = if choose { ?1 } else { other };
    picked
}

fun main() i32 {
    if pick(true, null) is ?value { value as i32 } else { 0 }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn tuple_and_array_literals_take_their_type_from_the_other_branch() {
    // `std` gives tuples and arrays `Eq`; this pipeline has no `std`, so the
    // operator case is covered by the CLI tests.
    let checked = pipeline(
        r#"
fun pick(choose: bool, pair: (u8, bool), bytes: [u16; 2]) u16 {
    let chosen = if choose { (1, false) } else { pair };
    let row = match choose {
        true => bytes,
        false => [3, 60000 + 4],
    };
    let nested = if choose { [(1, 2)] } else { [(pair.0, 9u8)] };
    (chosen.0 + nested[0].1) as u16 + row[1]
}

fun main() i32 {
    pick(true, (1, true), [3, 4]) as i32
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn literal_elements_that_need_context_keep_needing_it() {
    // A tuple of `null` has no default to fall back on, so with no typed
    // operand it remains an error instead of guessing.
    let checked = pipeline(
        r#"
fun main() i32 {
    if (null, 1) == (null, 2) { 0 } else { 1 }
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("`null` requires an expected optional type")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn null_branch_takes_its_type_from_a_later_literal_branch() {
    let checked = pipeline(
        r#"
fun first(choose: bool) ?i32 {
    let value = if choose { null } else { ?1 };
    value
}

fun second(choose: bool) ?i32 {
    let value = match choose {
        true => ?1,
        false => null,
    };
    value
}

fun main() i32 {
    if first(true) is ?value { value } else { 0 }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn where_predicate_bounds_infer_together() {
    // Every bound of a predicate holds, so `Marker`, which says nothing about
    // `T`, does not make `Source[Item = T]`'s answer ambiguous.
    let checked = pipeline(
        r#"
trait Source {
    type Item;
    fun take(&mut self) ?[Self as Source]::Item;
}

trait Marker {}

struct Numbers { value: i32 }

extend Numbers : Source {
    type Item = i32;
    fun take(&mut self) ?i32 { ?self.value }
}

extend Numbers : Marker {}

fun first[S, T](source: S) ?T
where S: Source[Item = T] + Marker
{
    let mut source = source;
    source.take()
}

fun main() i32 {
    if first(Numbers { value: 1 }) is ?value { value } else { 0 }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn method_call_with_explicit_type_arguments_gives_its_result_to_later_calls() {
    // `read[i32]` names the method's type argument, which a type and an
    // expression can both spell. The call's result type must still reach
    // `mapError`, so that `.Inner` finds its enum.
    let checked = pipeline(
        r#"
enum Fault {
    Bad,
}

enum Outer {
    Inner(Fault),
}

struct Reader {}

extend Reader {
    fun read[T](self, value: T) Fault!T {
        !value
    }
}

extend[Value, Source, Target] Source!Value {
    fun mapError(self, mapper: &Fun(Source) Target) Target!Value {
        match self {
            !value => !value,
            error! => mapper(error)!,
        }
    }
}

fun run(reader: Reader) Outer!i32 {
    let value = reader.read[i32](1).mapError(.Inner).?;
    !value
}

fun main() i32 {
    if run(Reader {}) is !value { value } else { 0 }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}
