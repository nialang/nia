// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn const_declaration_filter_checks_only_const_roots_without_bodies() {
    let checked = pipeline_const_declarations(
        r#"
fun invalidRuntimeCallee() usize {
    false
}

fun invalidOrdinary() usize {
    false
}

const fun invalidConst() usize {
    false
}

const fun callsRuntime() usize {
    invalidRuntimeCallee()
}
"#,
    );

    assert_eq!(checked.checked_functions.len(), 2);
    assert!(checked.ir.function_bodies.is_empty());
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("type mismatch in function body"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("const expression can only call `const fun`"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_omitted_associated_call_from_expected_result_type() {
    let checked = pipeline(
        r#"
struct Point {
    x: i32,
    y: i32,
}

extend Point {
    fun init() Point { Point { x: 1, y: 2 } }
}

fun make() Point {
    let point: Point = .init();
    point
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn const_declaration_filter_accepts_slice_pointer_methods() {
    let checked = pipeline_const_declarations(
        r#"
const fun pointer(values: [usize; 2]) usize {
    let mut slice = &values[..];
    let ptr = slice.ptr();
    0
}

"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn const_declaration_filter_auto_addresses_string_and_byte_literals() {
    let checked = pipeline(
        r#"
const text: &[char] = "nia";
const bytes: &[u8] = b"nia";
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        checked.facts.iter_node_expr_adjustments().any(|(_, plan)| {
            plan.steps
                .iter()
                .any(|step| matches!(step, nia_sema_ir::ExprAdjustment::AddressOf(_)))
        }),
        "{:?}",
        checked
            .facts
            .iter_node_expr_adjustments()
            .collect::<Vec<_>>()
    );
}

#[test]
fn const_declaration_filter_rejects_runtime_only_iteration_witnesses() {
    let checked = pipeline_const_declarations(
        r#"
struct Counter {
    current: usize,
    end: usize,
}

extend Counter : Iterator {
    type Item = usize;

    fun next(&mut self) ?usize {
        null
    }
}

const fun total(iter: Counter) usize {
    let mut result: usize = 0;
    for value in iter {
        result += value;
    }
    result
}

const fun first(iter: Counter) usize {
    let mut values = iter;
    match values.next() {
        ?value => value,
        null => 0,
    }
}
"#,
    );

    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains(
                "`Iterator::next` trait witness used by const for-in must be declared `const fun`"
            )),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("const expression can only call `const fun`")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn const_declaration_filter_accepts_scalar_union_value_operations() {
    let checked = pipeline_const_declarations(
        r#"
union Bits {
    integer: usize,
    flag: bool,
}

const fun inspect() usize {
    let bits = Bits { integer: 1 };
    bits.integer
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn const_declaration_filter_accepts_scalar_array_and_struct_union_fields() {
    let checked = pipeline_const_declarations(
        r#"
struct Header {
    marker: u8,
    value: u16,
}

union Payload {
    bytes: [u8; 2],
    integer: u16,
    header: Header,
    nested: Nested,
}

union Nested {
    bytes: [u8; 2],
    integer: u16,
}

const fun inspect() u16 {
    let payload = Payload { integer: 1 };
    payload.integer
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn const_declaration_filter_accepts_nested_pointer_fields_with_relocations() {
    let checked = pipeline_const_declarations(
        r#"
struct Header {
    value: &u16,
}

union Payload {
    header: Header,
    integer: u16,
}

const fun inspect() u16 {
    let payload = Payload { integer: 1 };
    payload.integer
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn const_declaration_filter_rejects_function_pointer_values_and_calls() {
    let checked = pipeline_const_declarations(
        r#"
const fun increment(value: usize) usize {
    value + 1
}

const fun storesFunctionPointer() usize {
    let callback = & increment;
    1
}

const fun callsFunctionPointer() usize {
    let callback = & increment;
    callback(1)
}

const fun callsPointerParameter(callback: &fun(usize) usize) usize {
    callback(1)
}

enum ConstructorEvent {
    Data(usize),
}

const fun storesEnumConstructor() usize {
    let callback: &fun(usize) ConstructorEvent = &ConstructorEvent::Data;
    1
}
"#,
    );

    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .summary
                .contains("callable values are not available during const evaluation"))
            .count(),
        4,
        "{:?}",
        checked.diagnostics
    );
    assert_eq!(checked.diagnostics.len(), 4, "{:?}", checked.diagnostics);
}

#[test]
fn const_callable_values_share_one_capability_boundary() {
    let cases = [
        "let callback = increment;",
        "let callback = &increment;",
        "let callback: &fun(usize) usize = increment;",
        "let callback: &Fun(usize) usize = increment;",
        "let callback: &Fun(usize) usize = &increment;",
        "let callback = Point::get;",
        "let callback = &Point::get;",
        "let callback: &fun(&Point) usize = Point::get;",
        "let callback: &Fun(&Point) usize = Point::get;",
        r"let callback = \value: usize -> value + 1;",
        r"let callback: &fun(usize) usize = \value -> value + 1;",
        r"let callback: &fun(usize) usize = &\value -> value + 1;",
        r"let callback: &Fun(usize) usize = \value -> value + 1;",
        r"let callback: &Fun(usize) usize = &\value -> value + 1;",
        r"let base = 1usize; let callback = \[base] value: usize -> base + value;",
        r"let base = 1usize; let callback: &Fun(usize) usize = \[base] value -> base + value;",
        r"let base = 1usize; let callback: &Fun(usize) usize = &\[base] value -> base + value;",
        "let callback: &fun(usize) Event = Event::Data;",
        "let callback: &fun(usize) Event = &Event::Data;",
        "let callback: &Fun(usize) Event = Event::Data;",
        "let callback: &fun(usize) Event = .Data;",
        "let callback: &fun(usize) Event = &.Data;",
        "let callback: &Fun(usize) Event = .Data;",
        "let callbacks: (&fun(usize) usize, bool) = (increment, true);",
        "let callbacks: [&fun(usize) usize; 1] = [increment];",
        "let callback = Holder { callback: increment };",
        "if false { let callback: &Fun(usize) usize = increment; }",
        "_ = consume(increment);",
        r"_ = consume(\value -> value + 1);",
    ];
    for case in cases {
        let source = format!(
            r#"
fun increment(value: usize) usize {{ value + 1 }}
struct Point {{ value: usize }}
extend Point {{ fun get(& self) usize {{ self.value }} }}
enum Event {{ Empty, Data(usize) }}
struct Holder {{ callback: &fun(usize) usize }}
const fun consume(callback: &Fun(usize) usize) usize {{ 0 }}
const fun inspect() usize {{ {case} 0 }}
"#
        );
        // The same spelling must remain an ordinary well-typed runtime value.
        let runtime = pipeline(&source.replace("const fun", "fun"));
        assert!(
            runtime.diagnostics.is_empty(),
            "{case}: {:#?}",
            runtime.diagnostics
        );
        let checked = pipeline_const_declarations(&source);
        assert_eq!(
            checked.diagnostics.len(),
            1,
            "{case}: {:#?}",
            checked.diagnostics
        );
        assert_eq!(
            checked.diagnostics[0].summary,
            nia_sema::ConstValueRestriction::Callable.message(),
            "{case}: {:#?}",
            checked.diagnostics
        );
    }
}

#[test]
fn const_callable_parameter_reads_use_the_value_boundary() {
    for ty in ["&fun(usize) usize", "&Fun(usize) usize"] {
        for usage in ["let copy = callback;", "callback(1);"] {
            let source = format!("const fun inspect(callback: {ty}) usize {{ {usage} 0 }}");
            let checked = pipeline_const_declarations(&source);
            assert_eq!(
                checked.diagnostics.len(),
                1,
                "{source}: {:#?}",
                checked.diagnostics
            );
            assert_eq!(
                checked.diagnostics[0].summary,
                nia_sema::ConstValueRestriction::Callable.message()
            );
        }
    }
}

#[test]
fn const_declaration_filter_rejects_bare_callable_values() {
    let checked = pipeline_const_declarations(
        r#"
fun increment(value: usize) usize {
    value + 1
}

struct Point {
    value: usize,
}

extend Point {
    fun get(& self) usize {
        self.value
    }
}

const fun storesBareFunction() usize {
    let callback = increment;
    1
}

const fun storesBareMethod() usize {
    let callback = Point::get;
    1
}

"#,
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("callable values are not available during const evaluation")),
        "{:#?}",
        checked.diagnostics
    );
}

#[test]
fn checks_return_tail_and_local_binding_types() {
    let checked = pipeline(
        r#"
fun add(a: i32, b: i32) i32 {
    let mut sum: i32 = a + b;
    sum
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn checks_union_literals_and_field_access() {
    let checked = pipeline(
        r#"
union Bits[T] {
    i: i64,
    value: T,
}

fun main() i32 {
    let mut bits = Bits[i32] { value: 10 };
    bits.value
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let bad_empty = pipeline(
        r#"
union Bits {
    i: i32,
}

fun main() i32 {
    let mut bits = Bits {};
    0
}
"#,
    );
    assert!(
        bad_empty
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("exactly one field")),
        "{:?}",
        bad_empty.diagnostics
    );

    let bad_multi = pipeline(
        r#"
union Bits {
    i: i32,
    f: f32,
}

fun main() i32 {
    let mut bits = Bits { i: 1, f: 2.0 };
    0
}
"#,
    );
    assert!(
        bad_multi
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("exactly one field")),
        "{:?}",
        bad_multi.diagnostics
    );
}

#[test]
fn checks_unit_values_empty_structs_and_opaque_pointers() {
    let checked = pipeline(
        r#"
struct Empty {}

fun take_opaque(p: &opaque) {}
fun take_read_opaque(p: &opaque) {}

fun main() {
    let mut unit: () = ();
    let mut empty = Empty {};
    let mut value: i32 = 1;
    take_opaque(&value as &opaque);
    take_read_opaque(&value as &opaque);
    unit
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let bad_implicit = pipeline(
        r#"
fun main() {
    let mut value: i32 = 1;
    let mut ptr: &opaque = &value;
}
"#,
    );
    assert!(
        bad_implicit
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer")),
        "{:?}",
        bad_implicit.diagnostics
    );

    let bad_deref = pipeline(
        r#"
fun main() i32 {
    let mut value: i32 = 1;
    let mut ptr: &opaque = &value as &opaque;
    ptr.*
}
"#,
    );
    assert!(
        bad_deref
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("cannot dereference `&opaque`")),
        "{:?}",
        bad_deref.diagnostics
    );
}

#[test]
fn checks_volatile_pointer_deref_and_readonly_writes() {
    let checked = pipeline(
        r#"
fun read_reg(reg: ^u32) u32 {
    reg.*
}

fun write_reg(reg: ^mut u32, value: u32) () {
    reg.* = value;
}

fun cast_reg(addr: usize) ^mut u32 {
    addr as ^mut u32
}

fun readonly_from_mut(reg: ^mut u32) ^u32 {
    reg
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let bad = pipeline(
        r#"
fun write_readonly(reg: ^u32, value: u32) () {
    reg.* = value;
}
"#,
    );
    assert!(
        bad.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("pointer is read-only")),
        "{:?}",
        bad.diagnostics
    );
}

#[test]
fn accepts_explicit_return_without_tail_expression() {
    let checked = pipeline(
        r#"
extern fun printf(fmt: &u8, ...);

fun main() i32 {
    let mut hello = b"hello, world!\n\0";
    printf(&hello[0]);
    return 0;
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn reports_mismatched_return_and_binding_types() {
    let checked = pipeline(
        r#"
fun bad(flag: bool) i32 {
    let mut x: bool = 1;
    flag
}
"#,
    );
    assert!(checked.diagnostics.len() >= 2, "{:?}", checked.diagnostics);
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer"))
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("function body"))
    );
}

#[test]
fn successful_builtin_mutable_place_checks_retain_provider_demands() {
    let checked = pipeline(
        r#"
fun main() i32 {
    let mut values: [i32; 1] = [0];
    values[0] = 1;
    let mut value = 0;
    let pointer = &mut value;
    pointer.* = 2;
    _ = &pointer.*;
    values[0]
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    for trait_name in [
        nia_symbol::known::INDEX_TRAIT,
        nia_symbol::known::INDEX_MUT_TRAIT,
        nia_symbol::known::DEREF_TRAIT,
        nia_symbol::known::DEREF_MUT_TRAIT,
    ] {
        assert!(
            checked.provider_demands.iter().any(|demand| matches!(
                demand.request,
                crate::ProviderRequest::TraitImpl { trait_name: found, .. } if found == trait_name
            )),
            "missing mutable place provider demand for {trait_name:?}: {:?}",
            checked.provider_demands
        );
    }
}

#[test]
fn checks_optional_and_error_union_construction_and_propagation() {
    let checked = pipeline(
        r#"
fun maybe(flag: bool) ?i32 {
    if flag {
        return ?1;
    }
    null
}

fun ok(value: i32) i32!i32 {
    !value
}

fun fail(error: i32) i32!i32 {
    error!
}

fun use_error(value: i32!i32) i32!i32 {
    let mut unwrapped = value.?;
    !unwrapped
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn materializes_const_ranges_at_runtime() {
    let checked = pipeline(
        r#"
const BOUNDS: usize..usize = 2usize..5usize;

fun first(bounds: usize..usize) usize {
    bounds.start()
}

fun main() usize {
    first(BOUNDS)
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn error_propagation_rejects_missing_into_error_conversion() {
    let checked = pipeline(
        r#"
trait IntoError[Target] {
    fun intoError(self) Target;
}

enum SourceError: i32 {
    Failed = 1,
    _,
}

enum TargetError: i32 {
    Converted = 2,
    _,
}

extend SourceError : IntoError[TargetError] {
    fun intoError(self) TargetError { TargetError::Converted }
}

fun propagate(value: SourceError!i32) TargetError!i32 {
    !(value.?)
}
"#,
    );

    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("to implement `IntoError[")),
        "{:?}",
        checked.diagnostics
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.summary.contains("to implement `IntoError["))
        .expect("missing IntoError diagnostic");
    assert!(diagnostic.notes.iter().any(|note| {
        note.contains("error type `SourceError`")
            && note.contains("returns error type `TargetError`")
    }));
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| note.contains("no direct, visible `IntoError` implementation"))
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| { help.contains("implement `IntoError[TargetError]` for `SourceError`") })
    );
    assert!(diagnostic.labels.len() >= 2, "{:?}", diagnostic.labels);
    assert!(
        checked.provider_demands.iter().any(|demand| {
            matches!(
                demand.request,
                crate::ProviderRequest::TraitImpl {
                    target_type_name: Some(name),
                    trait_name,
                    ref trait_type_arguments,
                    ..
                } if name == sym("SourceError")
                    && trait_name == nia_symbol::known::INTO_ERROR_TRAIT
                    && trait_type_arguments
                        .iter()
                        .map(|argument| argument.name)
                        .collect::<Vec<_>>()
                        == vec![Some(sym("TargetError"))]
            )
        }),
        "{:?}",
        checked.provider_demands,
    );
}

#[test]
fn error_propagation_ignores_same_named_source_trait() {
    let checked = pipeline(
        r#"
trait IntoError[Target] {
    fun intoError(self, context: i32) Target;
}

struct SourceError {}
struct TargetError {}

extend SourceError : IntoError[TargetError] {
    fun intoError(self, context: i32) TargetError {
        _ = context;
        {}
    }
}

fun propagate(value: SourceError!i32) TargetError!i32 {
    !(value.?)
}
"#,
    );

    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("to implement `IntoError[")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn rejects_error_union_construction_without_expected_type() {
    let checked = pipeline(
        r#"
fun bad() i32 {
    let mut a = !10i32;
    let mut b = 20i32!;
    a + b
}
"#,
    );

    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("requires an expected error union type")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn explains_try_propagation_return_boundary_and_operand_type() {
    let checked = pipeline(
        r#"
fun optional_boundary(value: ?i32) i32 {
    value.?
}

fun invalid_operand(value: i32) i32 {
    value.?
}
"#,
    );
    let optional = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("optional propagation requires an optional function return type")
        })
        .expect("optional propagation boundary diagnostic");
    assert!(
        optional
            .notes
            .iter()
            .any(|note| { note.contains("enclosing function returns `i32`") })
    );
    assert!(
        optional
            .help
            .iter()
            .any(|help| { help.contains("handle the empty case") })
    );

    let invalid = checked
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("requires optional or error union operand")
        })
        .expect("invalid propagation operand diagnostic");
    assert!(invalid.labels.iter().any(|label| {
        label
            .message
            .as_deref()
            .is_some_and(|message| message.contains("non-propagatable type `i32`"))
    }));
    assert!(invalid.help.iter().any(|help| help.contains("remove `.?`")));
}

#[test]
fn unresolved_try_operand_does_not_report_a_propagation_cascade() {
    let checked = pipeline(
        r#"
fun bad() i32 {
    missing.?
}

"#,
    );

    assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
    assert!(
        checked.diagnostics[0]
            .summary
            .contains("unknown value `missing`")
    );
}

#[test]
fn structural_unresolved_try_operand_does_not_report_a_propagation_cascade() {
    let checked = pipeline(
        r#"
fun bad() i32 {
    (?missing).?
}
"#,
    );
    assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
    assert!(
        checked.diagnostics[0]
            .summary
            .contains("unknown value `missing`")
    );
}

#[test]
fn checks_optional_and_error_union_if_patterns() {
    let checked = pipeline(
        r#"
fun unwrap_optional(value: ?i32) i32 {
    match value {
        ?x => {
            x
        },
        null => {
            0
        },
    }
}

fun unwrap_error(value: i32!i32) i32 {
    match value {
        !x => {
            x
        },
        e! => {
            e
        },
    }
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let missing = pipeline(
        r#"
fun bad(value: ?i32) i32 {
    let unwrapped: i32 = if value is ?x {
        x
    };
    unwrapped
}
"#,
    );
    assert!(
        missing
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("non-exhaustive if pattern")),
        "{:?}",
        missing.diagnostics
    );

    let wrong_target = pipeline(
        r#"
fun bad(value: i32) i32 {
    match value {
        ?x => {
            x
        },
        _ => {
            0
        },
    }
}
"#,
    );
    assert!(
        wrong_target
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("requires an optional target")),
        "{:?}",
        wrong_target.diagnostics
    );
}
