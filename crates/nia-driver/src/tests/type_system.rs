// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;
use crate::{CheckRequest, DriverError, DriverOutput, NiaOptimizationLevel};
use nia_mangle::{MangleModuleId, MangleSymbolKind, demangle_stable_symbol};
use nia_symbol::{SymbolId, known, stable_hash};

#[test]
fn default_integer_literal_range_is_checked_before_emit() {
    let root = temp_dir("default_integer_literal_range_is_checked_before_emit");
    write(
        &root.join("main.nia"),
        "fun main() i32 { let value = 3000000000; value }\n",
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("out of range")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn default_signed_integer_literal_range_uses_the_signed_value() {
    let root = temp_dir("default_signed_integer_literal_range_uses_the_signed_value");
    write(
        &root.join("main.nia"),
        "fun main() i32 { let value = -2147483648; value }\n",
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);

    let invalid_root = temp_dir("default_signed_integer_literal_range_rejects_underflow");
    write(
        &invalid_root.join("main.nia"),
        "fun main() i32 { let value = -2147483649; value }\n",
    );
    let invalid_program =
        check_program(invalid_root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        invalid_program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("out of range")),
        "{:?}",
        invalid_program.diagnostics
    );
}

#[test]
fn default_float_literal_range_is_checked_before_emit() {
    let root = temp_dir("default_float_literal_range_is_checked_before_emit");
    write(
        &root.join("main.nia"),
        "fun main() f64 { let value = 1e400; value }\n",
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("out of range")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn duplicate_parameter_diagnostic_keeps_previous_declaration() {
    let root = temp_dir("duplicate_parameter_diagnostic_keeps_previous_declaration");
    write(
        &root.join("main.nia"),
        r#"
fun main(value: i32, value: i32) i32 {
    value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("duplicate parameter name")
        })
        .expect("duplicate parameter diagnostic");
    assert_eq!(diagnostic.diagnostic.related.len(), 1);
    assert!(
        diagnostic.diagnostic.related[0]
            .message
            .contains("already declared")
    );
    assert!(
        diagnostic.diagnostic.related[0].span.start
            < diagnostic.diagnostic.primary_span().unwrap().start
    );
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("rename")),
        "duplicate bindings should include rename help: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn parse_errors_are_published_once_per_module() {
    let cases = [
        (
            "fun main() i32 { let value = 1 value }\n",
            "fun helper() i32 { 2 }\n",
            "main.nia",
        ),
        (
            "module child;\nfun main() i32 { 0 }\n",
            "fun helper() i32 { let other = 2 other }\n",
            "child.nia",
        ),
    ];
    for (index, (main, child, broken)) in cases.into_iter().enumerate() {
        let root = temp_dir(&format!(
            "parse_errors_are_published_once_per_module_{index}"
        ));
        write(&root.join("main.nia"), main);
        write(&root.join("child.nia"), child);

        let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
        let [diagnostic] = program.diagnostics.as_slice() else {
            panic!(
                "{broken}: expected one parse error: {:?}",
                program.diagnostics
            );
        };
        assert!(diagnostic.path.as_str().ends_with(broken), "{diagnostic:?}");
        assert_eq!(diagnostic.diagnostic.code.as_str(), "E0101");
        assert_eq!(
            diagnostic.diagnostic.help.as_slice(),
            ["add the missing `;` to terminate this declaration or statement"]
        );
    }
}

#[test]
fn incremental_parse_error_edits_match_clean_diagnostics() {
    let broken = "fun main() i32 { let value = 1 value }\n";
    let fixed = "fun main() i32 { let value = 1; value }\n";
    let other = "fun main() i32 { value + }\n";
    let driver = test_driver();
    let summaries = |driver: &crate::Driver| {
        let program = driver.analyze_all_modules(CheckRequest::new("main.nia"));
        program
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.diagnostic.code.as_str().to_string(),
                    diagnostic.diagnostic.summary.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    for source in [broken, fixed, other, broken] {
        driver.set_source("main.nia", source).expect("edit source");
        let clean = test_driver();
        clean.set_source("main.nia", source).expect("clean source");
        let incremental = summaries(&driver);
        assert_eq!(incremental, summaries(&clean), "{source:?}");
        assert_eq!(
            incremental
                .iter()
                .filter(|(code, _)| code == "E0101")
                .count(),
            usize::from(source != fixed) * incremental.len(),
            "{source:?}: {incremental:?}"
        );
    }
}

#[test]
fn chained_into_error_propagation_labels_the_propagated_operand() {
    let root = temp_dir("chained_into_error_propagation_labels_the_propagated_operand");
    let source = r#"
enum First: i32 {
    Failed = 1,
    _,
}

enum Middle: i32 {
    Failed = 2,
    _,
}

enum Last: i32 {
    Failed = 3,
    _,
}

extend First : std::builtin::IntoError[Middle] {
    fun intoError(self) Middle { Middle::Failed }
}

extend Middle : std::builtin::IntoError[Last] {
    fun intoError(self) Last { Last::Failed }
}

fun produce() First!i32 {
    First::Failed!
}

fun propagate() Last!i32 {
    !(produce().?)
}

fun main() i32 {
    0
}
"#;
    write(&root.join("main.nia"), source);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = &program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("does not chain `IntoError` conversions from `First` to `Last`")
        })
        .unwrap_or_else(|| panic!("chained conversion diagnostic: {:?}", program.diagnostics))
        .diagnostic;
    let operand_start = source.find("produce().?").expect("operand");
    let operand = diagnostic
        .labels
        .iter()
        .find(|label| {
            label
                .message
                .as_deref()
                .is_some_and(|message| message.contains("propagated error value has type `First`"))
        })
        .unwrap_or_else(|| panic!("propagated operand label: {diagnostic:?}"));
    assert_eq!(operand.span.start, operand_start, "{diagnostic:?}");
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| note.contains("does not compose multiple `IntoError` conversions")),
        "{diagnostic:?}"
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| help.contains("add a direct `IntoError[Last]` implementation for `First`")),
        "{diagnostic:?}"
    );
}

fn test_symbol(text: &str) -> SymbolId {
    SymbolId::from_stable_hash(stable_hash(text))
}

#[test]
fn codegens_tuple_struct_constructor_projection_and_match() {
    let root = temp_dir("tuple_struct_codegen");
    write(
        &root.join("main.nia"),
        r#"
struct FooId(u64)

fun main() u64 {
    let id = FooId(41u64);
    let projected = id.0;
    match id {
        FooId(value) => projected + value + 1,
    }
}
"#,
    );
    let _program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
}

#[test]
fn error_union_structural_extend_supports_conversion_methods() {
    let root = temp_dir("error_union_structural_extend_supports_conversion_methods");
    write(
        &root.join("main.nia"),
        r#"
enum A: i32 {
    Bad = 1,
    _
}

enum B: i32 {
    Other = 2,
    _
}

fun to_b(error: A) B {
    _ = error;
    B::Other
}

extend[T] A!T {
    fun as_b(self) B!T {
        match self {
            !value => {
                !value
            },
            err! => {
                to_b(err)!
            },
        }
    }
}

fun fail() A!i32 {
    A::Bad!
}

fun main() i32 {
    match fail().as_b() {
        !value => {
            value
        },
        err! => {
            err as i32
        },
    }
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn checks_bodies_against_normalized_type_aliases() {
    let root = temp_dir("checks_bodies_against_normalized_type_aliases");
    write(
        &root.join("main.nia"),
        r#"
type Byte = u8;
fun id(x: Byte) u8 {
    x
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn checks_bodies_against_normalized_generic_type_aliases() {
    let root = temp_dir("checks_bodies_against_normalized_generic_type_aliases");
    write(
        &root.join("main.nia"),
        r#"
type RawPtr[T] = &T;
fun id(p: RawPtr[u8]) &u8 {
    p
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn codegens_interleaved_type_and_const_generic_aliases() {
    let root = temp_dir("codegens_interleaved_type_and_const_generic_aliases");
    write(
        &root.join("main.nia"),
        r#"
type Mixed[T, N: usize, U] = ([T; N], U);

fun id(value: Mixed[u8, 4, u16]) Mixed[u8, 4, u16] {
    value
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn struct_where_clause_constrains_nominal_type_arguments() {
    let root = temp_dir("struct_where_clause_constrains_nominal_type_arguments");
    write(
        &root.join("main.nia"),
        r#"
trait Marker {}

extend i32 : Marker {}

struct Box[T]
where T: Marker {
    value: &T,
}

fun main(value: &Box[bool]) () {
    _ = value;
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("trait bound not satisfied")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn generic_error_union_extension_method_infers_error_parameter_from_receiver() {
    let root =
        temp_dir("generic_error_union_extension_method_infers_error_parameter_from_receiver");
    write(
        &root.join("main.nia"),
        r#"
enum A: i32 {
    Bad = 1,
    _
}

enum B: i32 {
    Other = 2,
    _
}

trait IntoB {
    fun into_b(self) B;
}

extend A : IntoB {
    fun into_b(self) B {
        _ = self;
        B::Other
    }
}

extend[T, Source] Source!T
where Source: IntoB
{
    fun as_b(self) B!T {
        match self {
            !value => {
                !value
            },
            err! => {
                err.into_b()!
            },
        }
    }
}

fun fail() A!i32 {
    A::Bad!
}

fun main() i32 {
    match fail().as_b() {
        !value => {
            value
        },
        err! => {
            err as i32
        },
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn generic_error_union_extension_method_infers_target_parameter_from_expected_return() {
    let root = temp_dir(
        "generic_error_union_extension_method_infers_target_parameter_from_expected_return",
    );
    write(
        &root.join("main.nia"),
        r#"
enum A: i32 {
    Bad = 1,
    _
}

enum B: i32 {
    Other = 2,
    _
}

trait Convert[Target] {
    fun convert(self) Target;
}

extend A : Convert[B] {
    fun convert(self) B {
        _ = self;
        B::Other
    }
}

extend[T, Source, Target] Source!T
where Source: Convert[Target]
{
    fun convert_error(self) Target!T {
        match self {
            !value => {
                !value
            },
            err! => {
                err.convert()!
            },
        }
    }
}

fun fail() A!i32 {
    A::Bad!
}

fun wrap() B!i32 {
    fail().convert_error()
}

fun main() i32 {
    match wrap() {
        !value => {
            value
        },
        err! => {
            err as i32
        },
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn supports_alias_to_pointer_extension_methods_without_void_cascades() {
    let root = temp_dir("supports_alias_to_pointer_extension_methods_without_void_cascades");
    write(
        &root.join("main.nia"),
        r#"
type RawPtr[T] = &T;

extend[T] RawPtr[T] {
    fun is_null(self) bool {
        self as usize == 0
    }
}

fun main(ptr: RawPtr[i32]) () {
    if ptr.is_null() {}
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    assert!(
        !program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("cannot cast () to usize")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        !program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("cannot cast <error type> to usize")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn supports_structural_extension_methods() {
    let root = temp_dir("supports_structural_extension_methods");
    write(
        &root.join("main.nia"),
        r#"
type RawPtr[T] = &T;

extend i32 {
    fun is_zero(self) bool { self == 0 }
}

extend () {
    fun unit(self) i32 { 1 }
}

extend[T] RawPtr[T] {
    fun is_null(self) bool { self as usize == 0 }
}

extend[T] [T] {
    fun size(& self) usize { self.len() }
}

extend[T] &[T] {
    fun ref_size(& self) usize { self.*.len() }
}

extend[T] [T; 3] {
    fun first(self) T { self[0] }
}

extend &fun(i32) i32 {
    fun apply(self, value: i32) i32 { self(value) }
}

fun inc(value: i32) i32 { value + 1 }

fun main(ptr: &i32, xs: & [i32], triple: [i32; 3]) i32 {
    if 0.is_zero() {}
    if ptr.is_null() {}
    {}.unit() + xs.size() as i32 + xs.ref_size() as i32 + triple.first() + (& inc).apply(1)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn type_alias_to_function_pointer_is_callable_and_assignable() {
    let root = temp_dir("type_alias_to_function_pointer_is_callable_and_assignable");
    write(
        &root.join("main.nia"),
        r#"
type StepFn = &fun(i32) i32;

struct Step {
    run: StepFn,
}

fun inc(value: i32) i32 {
    value + 1
}

fun call_direct(run: StepFn, value: i32) i32 {
    run(value)
}

fun main() i32 {
    let step = Step { run: &inc };
    call_direct(step.run, 1) + (step.run)(1)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn supports_for_discard_pattern_without_binding_local() {
    let root = temp_dir("supports_for_discard_pattern_without_binding_local");
    write(
        &root.join("main.nia"),
        r#"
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

fun main() i32 {
    let mut total = 0;
    let mut iter = Counter { current: 0, end: 3 };
    for _ in iter {
        total += 1;
    }
    total
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn rejects_for_pointer_pattern_for_non_pointer_items() {
    let root = temp_dir("rejects_for_pointer_pattern_for_non_pointer_items");
    write(
        &root.join("main.nia"),
        r#"
struct Counter {}

extend Counter : Iterator {
    type Item = i32;

    fun next(&mut self) ?i32 {
        null
    }
}

fun main() () {
    let mut iter = Counter {};
    for &value in iter {}
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("for pattern requires value to be a read-only pointer")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn rejects_for_binding_type_annotations() {
    let root = temp_dir("rejects_for_binding_type_annotations");
    write(
        &root.join("main.nia"),
        r#"
fun main() () {
    for value: usize in 0..3 {}
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("for patterns do not support type annotations")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn rejects_unsized_slice_pointee_as_value_type() {
    let root = temp_dir("rejects_unsized_slice_pointee_as_value_type");
    write(
        &root.join("main.nia"),
        r#"
fun take(xs: [i32]) i32 {
    0
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("slice pointee types are unsized")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn supports_extension_method_specialization() {
    let root = temp_dir("supports_extension_method_specialization");
    write(
        &root.join("main.nia"),
        r#"
extend[T] T {
    fun rank(self) i32 {
        1
    }
}

extend i32 {
    fun rank(self) i32 {
        2
    }
}

extend[T] &T {
    fun ptr_rank(self) i32 {
        3
    }
}

extend &i32 {
    fun ptr_rank(self) i32 {
        4
    }
}

fun main(value: &i32) i32 {
    1.rank() + value.ptr_rank()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn concrete_slice_extension_is_more_specific_than_generic_slice_extension() {
    let root = temp_dir("concrete_slice_extension_is_more_specific_than_generic_slice_extension");
    write(
        &root.join("main.nia"),
        r#"
extend[T] [T] {
    fun rank(& self) i32 {
        1
    }
}

extend [char] {
    fun rank(& self) i32 {
        2
    }
}

fun main(text: &[char]) i32 {
    text.rank()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn concrete_trait_impl_is_more_specific_than_generic_slice_trait_impl() {
    let root = temp_dir("concrete_trait_impl_is_more_specific_than_generic_slice_trait_impl");
    write(
        &root.join("main.nia"),
        r#"
trait Show {
    fun show(& self) i32;
}

extend[T] [T] : Show
where T: Sized + Show
{
    fun show(& self) i32 {
        1
    }
}

extend [char] : Show {
    fun show(& self) i32 {
        2
    }
}

fun main(text: &[char]) i32 {
    text.show()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn concrete_trait_arg_impl_is_more_specific_than_generic_trait_arg_impl() {
    let root = temp_dir("concrete_trait_arg_impl_is_more_specific_than_generic_trait_arg_impl");
    write(
        &root.join("main.nia"),
        r#"
trait Convert[T] {
    fun convert(& self, value: T) i32;
}

struct Target {}

extend[T] Target : Convert[T]
where T: Sized
{
    fun convert(& self, value: T) i32 {
        _ = value;
        1
    }
}

extend Target : Convert[i32] {
    fun convert(& self, value: i32) i32 {
        value
    }
}

fun main(target: &Target) i32 {
    target.convert(2)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn generic_slice_trait_impl_body_uses_element_trait_bound() {
    let root = temp_dir("generic_slice_trait_impl_body_uses_element_trait_bound");
    write(
        &root.join("main.nia"),
        r#"
trait Show {
    fun show(& self) i32;
}

extend i32 : Show {
    fun show(& self) i32 {
        self.*
    }
}

extend[T] [T] : Show
where T: Sized + Show
{
    fun show(& self) i32 {
        self[0].show()
    }
}

fun main(values: &[i32]) i32 {
    values.show()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn generic_nominal_trait_impl_body_uses_element_trait_bound_with_slice_impls() {
    let root =
        temp_dir("generic_nominal_trait_impl_body_uses_element_trait_bound_with_slice_impls");
    write(
        &root.join("main.nia"),
        r#"
struct Formatter {}

trait Format {
    fun format(& self, formatter: &mut Formatter) ();
}

struct List[T] {
    value: T,
}

extend i32 : Format {
    fun format(& self, formatter: &mut Formatter) () {
        _ = formatter;
        _ = self;
    }
}

extend [char] : Format {
    fun format(& self, formatter: &mut Formatter) () {
        _ = formatter;
        _ = self;
    }
}

extend[T] [T] : Format
where T: Sized + Format
{
    fun format(& self, formatter: &mut Formatter) () {
        self[0].format(formatter);
    }
}

extend[T] List[T] : Format
where T: Sized + Format
{
    fun format(& self, formatter: &mut Formatter) () {
        self.value.format(formatter);
    }
}

fun main(list: List[i32], formatter: &mut Formatter) () {
    list.format(formatter);
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn reports_ambiguous_extension_method_specialization() {
    let root = temp_dir("reports_ambiguous_extension_method_specialization");
    write(
        &root.join("main.nia"),
        r#"
struct Pair[A, B] {
    a: A,
    b: B,
}

extend[T] Pair[T, i32] {
    fun rank(self) i32 {
        1
    }
}

extend[U] Pair[i32, U] {
    fun rank(self) i32 {
        2
    }
}

fun main(pair: Pair[i32, i32]) i32 {
    pair.rank()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("ambiguous method `rank`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn supports_structural_extension_associated_functions() {
    let root = temp_dir("supports_structural_extension_associated_functions");
    write(
        &root.join("main.nia"),
        r#"
extend never {
    fun nope(self) () {}
}

extend i32 {
    fun make() i32 { 0 }
}

fun main() i32 {
    [i32]::make()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("extend target must be an extendable value type")),
        "{:?}",
        program.diagnostics
    );
    let invalid_target = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("extend target must be an extendable value type")
        })
        .expect("invalid extension target diagnostic");
    assert!(
        invalid_target
            .diagnostic
            .primary_message()
            .is_some_and(|message| message.contains("not a struct, union, or enum")),
        "{invalid_target:?}"
    );
    assert!(
        invalid_target
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("extend a nominal value type")),
        "{invalid_target:?}"
    );
    assert!(
        !program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("associated functions are not supported")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn reports_generic_type_argument_count_mismatches() {
    let root = temp_dir("reports_generic_type_argument_count_mismatches");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
struct Point {}
struct Box[T] { value: T }
type Pair[T, U] = T;
fun missing_arg(a: Box) {}
fun extra_arg(a: Box[i32, bool]) {}
fun alias_missing_arg(a: Pair[i32]) {}
fun non_generic_arg(a: Point[i32]) {}
fun qualified_missing_arg(a: math::RemoteBox) {}
fun qualified_extra_arg(a: math::RemoteBox[i32, bool]) {}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub struct RemoteBox[T] {
    value: T,
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let mismatch_count = program
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("generic argument count mismatch")
        })
        .count();
    assert_eq!(mismatch_count, 6, "{:?}", program.diagnostics);
}

#[test]
fn checks_qualified_explicit_generic_function_calls() {
    let root = temp_dir("checks_qualified_explicit_generic_function_calls");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
fun main(flag: bool) i32 {
    let mut x: i32 = math::id[i32](1);
    _ = math::id[i32](flag);
    x
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub fun id[T](value: T) T {
    value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        !program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("binding initializer")
        }),
        "{:?}",
        program.diagnostics
    );
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.diagnostic.summary.contains("call argument") })
    );
}

#[test]
fn checks_qualified_inferred_generic_function_calls() {
    let root = temp_dir("checks_qualified_inferred_generic_function_calls");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
fun main(flag: bool) i32 {
    let mut x: i32 = math::id(1);
    _ = math::choose(1, flag);
    x
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub fun id[T](value: T) T {
    value
}

pub fun choose[T](left: T, right: T) T {
    left
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        !program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("binding initializer")
        }),
        "{:?}",
        program.diagnostics
    );
    assert!(program.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .diagnostic
            .summary
            .contains("conflicting inferred type for generic parameter `T`")
    }));
}

#[test]
fn collects_unique_monomorphized_instances() {
    let root = temp_dir("collects_unique_monomorphized_instances");
    write(
        &root.join("main.nia"),
        r#"
fun id[T](value: T) T {
    value
}

fun main() i32 {
    let mut a: i32 = id(1);
    let mut b: i32 = id(2);
    a + b
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    assert_eq!(program.monomorphization.instances.len(), 1);
}

#[test]
fn driver_options_flow_into_checked_program_and_backend_lowering() {
    let root = temp_dir("driver_options_flow_into_checked_program_and_backend_lowering");
    write(
        &root.join("main.nia"),
        r#"
fun main() i32 {
    0
}
"#,
    );

    let path = root.join("main.nia").to_string_lossy().into_owned();
    let default_program = codegen_program(path.clone());
    assert!(
        default_program.diagnostics.is_empty(),
        "{:?}",
        default_program.diagnostics
    );
    assert_eq!(
        default_program.optimization,
        NiaOptimizationLevel::default().policy()
    );
    assert_eq!(
        default_program.backend_lowering.optimization,
        NiaOptimizationLevel::default().policy()
    );

    for level in [
        NiaOptimizationLevel::O0,
        NiaOptimizationLevel::O1,
        NiaOptimizationLevel::O2,
        NiaOptimizationLevel::O3,
        NiaOptimizationLevel::Os,
        NiaOptimizationLevel::Oz,
    ] {
        let program = codegen_program_with_options(path.clone(), level);

        assert!(
            program.diagnostics.is_empty(),
            "{level:?}: {:?}",
            program.diagnostics
        );
        assert_eq!(program.optimization, level.policy(), "{level:?}");
        assert_eq!(
            program.backend_lowering.optimization,
            level.policy(),
            "{level:?}"
        );
        assert_eq!(
            program
                .backend_lowering
                .optimization_report
                .enabled_global_passes,
            if level.policy().prefer_size
                || level
                    .policy()
                    .const_fold
                    .at_least(nia_opt::OptimizationDepth::Full)
            {
                vec!["simplify-static-init"]
            } else {
                Vec::new()
            },
            "{level:?}"
        );
    }
}

#[test]
fn driver_output_renders_internal_diagnostics() {
    let output = DriverOutput::<()> {
        result: Err(DriverError::InternalDiagnostic(
            nia_diagnostic::Diagnostic::from(nia_ice::Ice::new("forced driver failure")),
        )),
    };

    let Err(DriverError::InternalDiagnostic(diagnostic)) = output.result else {
        panic!("expected internal diagnostic");
    };
    assert_eq!(diagnostic.code.as_str(), "I0001");
    assert!(diagnostic.summary.contains("forced driver failure"));
    let rendered = crate::render_driver_error(
        &DriverError::InternalDiagnostic(diagnostic),
        Some("main.nia"),
        Some("fun main() i32 { 0 }\n"),
    );
    assert!(rendered.contains("internal compiler error"), "{rendered}");
}

#[test]
fn driver_facade_formats_inspection_outputs() {
    let tokens = crate::tokens_inspection("fun main() i32 { 0 }\n");
    assert!(tokens.text.contains("Fun"));
    assert!(tokens.text.contains("0..3"));

    let ast = crate::ast_inspection("fun main() i32 { 0 }\n");
    assert!(ast.parse_errors.is_empty(), "{:?}", ast.parse_errors);
    assert!(ast.text.contains("Function"));

    let invalid = crate::ast_inspection("fun main(");
    assert!(!invalid.parse_errors.is_empty());
    let rendered = crate::render_parse_errors("main.nia", "fun main(", &invalid.parse_errors);
    assert!(rendered.starts_with("error[E0101]:"), "{rendered}");
    assert!(rendered.contains("main.nia"), "{rendered}");
}

#[test]
fn driver_checks_in_memory_sources() {
    let driver = test_driver();
    driver
        .set_source(
            "main.nia",
            r#"
fun main() i32 {
    7
}
"#,
        )
        .expect("set source");

    let program = driver.analyze_all_modules(CheckRequest::new("main.nia"));

    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    assert!(driver.loader_and_compiler_share_query_session());
    assert!(
        program
            .modules
            .iter()
            .any(|module| module.path.as_str().ends_with("main.nia")),
        "{:?}",
        program.modules
    );
}

#[test]
fn driver_invalidates_reused_loader_sources() {
    let driver = test_driver();
    driver
        .set_source("main.nia", "fun main() i32 { 1 }")
        .expect("set source");

    let first =
        checked_program_from_output(driver.check_all_modules(CheckRequest::new("main.nia")));
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);

    driver
        .set_source("main.nia", "fun main() i32 { true }")
        .expect("replace source");

    let second =
        checked_program_from_output(driver.check_all_modules(CheckRequest::new("main.nia")));
    assert!(!second.diagnostics.is_empty());
}

#[test]
fn incremental_integer_returns_reach_callers_and_linked_code() {
    let root = temp_dir("incremental-runtime-integer-returns");
    let main = root.join("main.nia");
    let child = root.join("child.nia");
    let driver = test_driver();
    let request =
        CheckRequest::new(main.to_string_lossy()).with_runtime(test_freestanding_runtime());
    let entry = |value| {
        format!(
            "module child;\nusing std::process;\nfun direct() i32 {{ {value} }}\npub fun main(init: process::Init) process::ExitCode!() {{\n_ = init;\nprocess::ExitCode(direct() + child::number() + child::location.column() as i32 + child::location.line() as i32)!\n}}\n"
        )
    };
    let dep = |value, spacing| {
        format!(
            "using std::source;\npub fun number() i32 {{ return ({value}); }}{spacing}pub const location = source::callerLocation();\n"
        )
    };
    let mut previous = None;
    for (direct, cross, spacing) in [
        (1, 2, " "),
        (3, 2, " "),
        (3, 4, " "),
        (3, 14, " "),
        (3, 4, " "),
        (3, 4, "    "),
        (3, 4, " // shifted\n"),
    ] {
        let a = entry(direct);
        let b = dep(cross, spacing);
        if previous.is_none_or(|(value, _, _)| value != direct) {
            write(&main, &a);
            driver.set_source(main.to_string_lossy(), a).unwrap();
        }
        if previous.is_none_or(|(_, value, trivia)| value != cross || trivia != spacing) {
            write(&child, &b);
            driver
                .set_source(child.to_string_lossy(), b.clone())
                .unwrap();
        }
        previous = Some((direct, cross, spacing));
        let artifact = driver
            .link_executable(crate::LinkExecutableRequest::new(
                request.clone(),
                root.join("runner.exe"),
            ))
            .result
            .unwrap();
        let status = std::process::Command::new(artifact.path).status().unwrap();
        let coordinate = b
            .lines()
            .enumerate()
            .find_map(|(line, text)| {
                text.find("source::callerLocation")
                    .map(|column| (line + column + 2) as i32)
            })
            .unwrap();
        assert_eq!(status.code(), Some(direct + cross + coordinate));
    }
}

#[test]
fn incremental_into_error_witness_body_invalidates_const_result() {
    let initial = r#"
enum SourceError: i32 {
    Failed = 1,
    _,
}

enum TargetError: i32 {
    First = 1,
    Second = 2,
    _,
}

extend SourceError : std::builtin::IntoError[TargetError] {
    const fun intoError(self) TargetError {
        TargetError::First
    }
}

const fun propagate(value: SourceError!i32) TargetError!i32 {
    !(value.?)
}

const converted = propagate(SourceError::Failed!);
const width: usize = match converted {
    TargetError::First! => 1,
    TargetError::Second! => 2,
    _ => 3,
};

fun requireOne(value: [i32; 1]) () {
    _ = value;
}

fun main() () {
    let values: [i32; width] = [0; width];
    requireOne(values)
}
"#;
    let edited = initial.replace("TargetError::First\n    }", "TargetError::Second\n    }");

    let driver = test_driver();
    driver.set_source("main.nia", initial).expect("set source");
    let first =
        checked_program_from_output(driver.check_all_modules(CheckRequest::new("main.nia")));
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);

    driver
        .set_source("main.nia", edited.clone())
        .expect("replace source");
    let incremental =
        checked_program_from_output(driver.check_all_modules(CheckRequest::new("main.nia")));

    let clean_driver = test_driver();
    clean_driver
        .set_source("main.nia", edited)
        .expect("set clean source");
    let clean =
        checked_program_from_output(clean_driver.check_all_modules(CheckRequest::new("main.nia")));
    let incremental_summaries = incremental
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    let clean_summaries = clean
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(incremental_summaries, clean_summaries);
    assert!(incremental_summaries.iter().any(|summary| {
        summary.contains("expected [i32; 1]") && summary.contains("got [i32; 2]")
    }));
}

#[test]
fn incremental_error_recovery_closure_body_matches_clean_recomputation() {
    let initial = r#"
using std::result;

enum SourceError: i32 {
    Failed = 1,
    _,
}

enum TargetError: i32 {
    Wrapped = 2,
    _,
}

fun source() SourceError!i32 {
    SourceError::Failed!
}

fun main() TargetError!i32 {
    source().orElse(&\cause: SourceError -> {
        _ = cause;
        !42
    })
}
"#;
    let edited = initial.replace(
        "_ = cause;\n        !42",
        "if true {\n            !42i64\n        } else {\n            true!\n        }",
    );

    let driver = test_driver();
    driver.set_source("main.nia", initial).expect("set source");
    let first = checked_program_from_output(driver.check(CheckRequest::new("main.nia")));
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);

    driver
        .set_source("main.nia", edited.clone())
        .expect("replace source");
    let incremental = checked_program_from_output(driver.check(CheckRequest::new("main.nia")));

    let clean_driver = test_driver();
    clean_driver
        .set_source("main.nia", edited)
        .expect("set clean source");
    let clean = checked_program_from_output(clean_driver.check(CheckRequest::new("main.nia")));
    let incremental_summaries = incremental
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    let clean_summaries = clean
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(incremental_summaries, clean_summaries);
    assert!(
        incremental_summaries
            .iter()
            .any(|summary| summary.contains("type mismatch in error-union success value"))
    );
}

#[test]
fn driver_replaces_compiler_with_loader_query_session() {
    let driver = test_driver();
    driver
        .set_source("main.nia", "fun main() i32 { 1 }")
        .expect("set source");
    let first =
        checked_program_from_output(driver.check_all_modules(CheckRequest::new("main.nia")));
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert!(driver.loader_and_compiler_share_query_session());

    let mut module_map = nia_imports::ModuleMap::new();
    module_map
        .insert("dep", nia_source::SourcePath::new("dep.nia"))
        .expect("insert module map entry");
    let second = checked_program_from_output(
        driver.check_all_modules(CheckRequest::new("main.nia").with_module_map(module_map)),
    );

    assert!(second.diagnostics.is_empty(), "{:?}", second.diagnostics);
    assert!(driver.loader_and_compiler_share_query_session());
}

#[test]
fn compiler_session_settles_providers_before_single_executable_finalization() {
    let driver = test_driver();
    driver
        .set_source(
            "main.nia",
            r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
        )
        .expect("set source");

    let program = checked_program_from_output(
        driver.check(CheckRequest::new("main.nia").with_runtime(test_freestanding_runtime())),
    );

    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    assert!(
        driver.compiler_provider_demand_rounds() > 1,
        "provider discovery should advance the compiler-owned worklist"
    );
    assert_eq!(driver.compiler_query_executions("entry_checked_program"), 1);
    assert!(
        driver.compiler_query_executions("executable_provider_demands") > 0,
        "provider discovery should run before finalization"
    );
}

#[test]
fn incremental_executable_body_check_reuses_inferred_global_types() {
    let driver = test_driver();
    driver
        .set_source(
            "main.nia",
            r#"
static bytes = b"nia";

fun main() u8 {
    bytes[0]
}
"#,
        )
        .expect("set source");

    let program = checked_program_from_output(driver.check(CheckRequest::new("main.nia")));

    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn lowers_monomorphized_function_instances_with_symbolic_names() {
    let root = temp_dir("lowers_monomorphized_function_instances_with_symbolic_names");
    let main_path = root.join("main.nia");
    write(
        &main_path,
        r#"
fun id[T](value: T) T {
    value
}

fun main() i32 {
    id(1)
}
"#,
    );

    let program = codegen_program(main_path.to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    let module = program
        .backend_lowering
        .program
        .modules
        .get(0)
        .expect("backend test module");
    assert_eq!(module.function_instances.len(), 1);
    let symbol = &module.function_instances[0].symbol;
    let source_identity = nia_source::SourceIdentity::new(main_path.to_string_lossy());
    let decoded = demangle_stable_symbol(symbol)
        .unwrap_or_else(|| panic!("invalid canonical function instance symbol: {symbol}"));
    assert_eq!(decoded.kind, MangleSymbolKind::Function);
    assert_eq!(
        decoded.module,
        MangleModuleId::from_normalized_source_path(source_identity.normalized_path())
    );
    assert_eq!(
        decoded.name,
        format!("sym_{:016x}", test_symbol("id").raw())
    );
    assert_eq!(decoded.generic_args.len(), 2);
    assert_eq!(decoded.generic_args[0], "i32");
    assert!(
        decoded.generic_args[1]
            .strip_prefix("context:")
            .is_some_and(|context| {
                context.len() == 16 && context.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
        "{:?}",
        decoded.generic_args
    );
    assert_eq!(module.function_instances[0].name, test_symbol("id"));
    assert_eq!(module.function_instances[0].args.len(), 1);
    assert_eq!(
        module.function_instances[0].args[0],
        program
            .type_store
            .append_for_module(module.id)
            .primitive(nia_ty::PrimitiveTy::I32)
            .expect("intern i32 test type")
    );
    assert_eq!(known::I32, test_symbol("i32"));
}

#[test]
fn allows_recursive_generic_instantiations_with_same_type_args() {
    let root = temp_dir("allows_recursive_generic_instantiations_with_same_type_args");
    write(
        &root.join("main.nia"),
        r#"
fun recurse[T](value: T) T {
    recurse[T](value)
}

fun main() i32 {
    recurse(1)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn allows_indirect_recursive_generic_instantiations_with_same_type_args() {
    let root = temp_dir("allows_indirect_recursive_generic_instantiations_with_same_type_args");
    write(
        &root.join("main.nia"),
        r#"
fun a[T](value: T) T {
    b[T](value)
}

fun b[T](value: T) T {
    a[T](value)
}

fun main() i32 {
    a(1)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn reports_polymorphic_recursive_generic_instantiations() {
    let root = temp_dir("reports_polymorphic_recursive_generic_instantiations");
    write(
        &root.join("main.nia"),
        r#"
fun grow[T](value: &T) i32 {
    grow[&T](&value)
}

fun main() i32 {
    let mut value = 1;
    grow[i32](&value)
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .map(|diagnostic| &diagnostic.diagnostic)
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("generic instantiation did not converge")
        })
        .expect("generic instantiation convergence diagnostic");
    assert_eq!(diagnostic.code.as_str(), "E0601");
    assert!(
        diagnostic
            .primary_message()
            .is_some_and(|message| message.contains("limit"))
    );
    assert!(
        diagnostic
            .notes
            .iter()
            .any(|note| note.contains("already-seen concrete generic instance"))
    );
    assert!(
        diagnostic
            .help
            .iter()
            .any(|help| help.contains("finite set of concrete type arguments"))
    );
}

#[test]
fn computes_layouts_in_check_pipeline() {
    let root = temp_dir("computes_layouts_in_check_pipeline");
    write(
        &root.join("main.nia"),
        r#"
struct Pair {
    a: u8,
    b: i32,
}

fun main(p: Pair) {}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    let entry_id = program.graph.entry();
    let main = program
        .modules
        .iter()
        .find(|module| module.id == entry_id)
        .expect("main module");
    let pair_id = main
        .defs
        .module_scope
        .types
        .get(&sym("Pair"))
        .expect("Pair def");
    let pair_layout = main.layouts.structs.get(&pair_id).expect("Pair layout");
    assert_eq!(
        pair_layout.layout,
        nia_layout::TypeLayout { size: 8, align: 4 }
    );
    assert_eq!(pair_layout.fields[0].offset, 0);
    assert_eq!(pair_layout.fields[1].offset, 4);
}

#[test]
#[cfg_attr(windows, ignore = "verifies Linux kernel ABI layouts")]
fn std_linux_filesystem_struct_layouts_match_kernel_abi() {
    let root = temp_dir("std_linux_filesystem_struct_layouts_match_kernel_abi");
    write(
        &root.join("main.nia"),
        r#"
using std::fs;

fun main(dir: &fs::Dir, path: fs::RelativePathView) () {
    _ = dir.metadata(path, fs::MetadataOptions::init());
}
"#,
    );

    // OpenHow is not necessarily on the entry's reachable body path.
    let program = check_all_modules(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
    let types_module = program
        .modules
        .iter()
        .find(|module| module.path.as_str().ends_with("std/os/linux/stat.nia"))
        .expect("std::os::linux::stat module");
    let statx_id = types_module
        .defs
        .module_scope
        .types
        .get(&sym("Statx"))
        .expect("Statx def");
    let statx_layout = types_module
        .layouts
        .structs
        .get(&statx_id)
        .expect("Statx layout");
    assert_eq!(
        statx_layout.layout,
        nia_layout::TypeLayout {
            size: 256,
            align: 8
        }
    );

    let open_types_module = program
        .modules
        .iter()
        .find(|module| module.path.as_str().ends_with("std/os/linux/types.nia"))
        .expect("std::os::linux::types module");
    let open_how_id = open_types_module
        .defs
        .module_scope
        .types
        .get(&sym("OpenHow"))
        .expect("OpenHow def");
    let open_how_layout = open_types_module
        .layouts
        .structs
        .get(&open_how_id)
        .expect("OpenHow layout");
    assert_eq!(
        open_how_layout.layout,
        nia_layout::TypeLayout { size: 24, align: 8 }
    );
    assert_eq!(open_how_layout.fields[0].offset, 0);
    assert_eq!(open_how_layout.fields[1].offset, 8);
    assert_eq!(open_how_layout.fields[2].offset, 16);
}

#[test]
fn std_dir_paths_reject_unvalidated_path_views() {
    let root = temp_dir("std_dir_paths_reject_unvalidated_path_views");
    write(
        &root.join("main.nia"),
        r#"
using std::fs;

fun scalar(dir: &fs::Dir, path: fs::PathView) () {
    _ = dir.metadata(path, fs::MetadataOptions::init());
}

fun native(dir: &fs::Dir, path: fs::NativePathView) () {
    _ = dir.nativeMetadata(path, fs::MetadataOptions::init());
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let mismatches = program
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.diagnostic.summary.contains("type mismatch"))
        .count();
    assert_eq!(mismatches, 2, "{:?}", program.diagnostics);
}

#[test]
fn checks_cross_module_struct_literals() {
    let root = temp_dir("checks_cross_module_struct_literals");
    write(
        &root.join("main.nia"),
        r#"
module geom;
using root::geom;

fun main() i32 {
    let mut p = geom::Point { x: 40, y: 2 };
    p.x + p.y
}
"#,
    );
    write(
        &root.join("geom.nia"),
        r#"
pub struct Point {
    x: i32,
    y: i32,
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn module_values_index_ambiguous_bracket_suffixes() {
    let root = temp_dir("module_values_index_ambiguous_bracket_suffixes");
    // Every argument here also parses as a type and every callee could take
    // generic arguments, so only the argument's value resolution makes the
    // suffix an index. Parentheses keep the argument an expression.
    write(
        &root.join("main.nia"),
        r#"
struct P { arr: [i32; 4] }
struct M(i32)

static mut slots: [i32; 4] = [0; 4];
static mut count: usize = 1;
const N: usize = 2;
static mut holders: [P; 2] = [P { arr: [0; 4] }; 2];

fun id[T](value: T) T { value }

fun main() i32 {
    let mut local = P { arr: [0; 4] };
    let i = 0usize;
    slots[count] = 1;
    slots[count] += 1;
    local.arr[count] = slots[N];
    holders[count].arr[N] = 3;
    let m = id[M](M(1));
    let pair = id[(i32, i32)]((1, 2));
    _ = m;
    _ = pair;
    slots[(count)] + local.arr[(i)] + id[(i32)](0)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

/// The branches of an `if` or `match` share one type. A branch whose type can
/// only come from its context, such as an unsuffixed literal, takes it from
/// the other branches wherever it is, and the whole expression takes it from
/// an operator's other operand as a lone literal does.
#[test]
fn branches_take_their_shared_type_in_any_order() {
    let root = temp_dir("branches_take_their_shared_type_in_any_order");
    let path = root.join("main.nia");
    write(
        &path,
        r#"
fun ifFirst(c: bool) usize { let x = if c { 1usize } else { 0 }; x }
fun ifLast(c: bool) usize { let x = if c { 0 } else { 1usize }; x }
fun ifChain(c: bool, d: bool) usize { let x = if c { 1usize } else if d { 2 } else { 0 }; x }
fun matchFirst(c: bool) u8 { let x = match c { true => 0, false => 1u8 }; x }
fun operand(c: bool, n: usize) usize { n - (if c { 1 } else { 0 }) }
fun operandLeft(c: bool, n: u8) u8 { (if c { 1 } else { 2 }) + n }
fun compared(c: bool, n: u8) bool { n == (match c { true => 1, false => 2 }) }
fun float(c: bool, f: f32) f32 { f * (if c { 1.5 } else { 2.0 }) }
fun diverges(c: bool) i64 { let z = if c { return 3; } else { 4i64 }; z }
fun main() i32 { 0 }
"#,
    );
    let program = check_program(path.to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

/// A branch still has to fit the type the others give: a literal out of its
/// range and a typed branch of another type are both reported.
#[test]
fn branches_report_what_does_not_fit_the_shared_type() {
    let root = temp_dir("branches_report_what_does_not_fit_the_shared_type");
    let path = root.join("main.nia");
    write(
        &path,
        r#"
fun typed(c: bool) u8 { if c { 1u8 } else { 1u16 } }
fun range(c: bool, n: u8) u8 { n + (if c { 300 } else { 1 }) }
fun kinds(c: bool) usize { let y = if c { 0 } else { true }; 0 }
fun main() i32 { 0 }
"#,
    );
    let program = check_program(path.to_string_lossy().into_owned());
    let mut summaries = program
        .diagnostics
        .iter()
        .map(|d| d.diagnostic.summary.clone())
        .collect::<Vec<_>>();
    summaries.sort();
    assert_eq!(
        summaries,
        [
            "integer literal 300 is out of range for u8 in if branches",
            "type mismatch in if branches: expected bool, got i32",
            "type mismatch in if branches: expected u8, got u16",
        ]
    );
}

/// A `&mut self` method writes through a writable slice or pointer held in a
/// `let` local, which needs no writable place of its own; through a
/// read-only one it reports exactly that.
#[test]
fn writable_views_in_let_locals_are_mutable_receivers() {
    let root = temp_dir("writable_views_in_let_locals_are_mutable_receivers");
    let path = root.join("main.nia");
    write(
        &path,
        r#"
using std::slice;
struct Box { value: u8 }
extend Box { fun bump(&mut self) () { self.value += 1; } }
fun slices(buffer: &mut [u8], input: &[u8]) usize { let s = buffer; s.copyFrom(input) }
fun pointers(b: &mut Box) () { let p = b; p.bump(); }
fun main() i32 { 0 }
"#,
    );
    let program = check_program(path.to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);

    let path = root.join("readonly.nia");
    write(
        &path,
        r#"
struct Box { value: u8 }
extend Box { fun bump(&mut self) () { self.value += 1; } }
fun readonly(b: &Box) () { b.bump(); }
fun value() () { let b = Box { value: 1 }; b.bump(); }
fun main() i32 { 0 }
"#,
    );
    let program = check_program(path.to_string_lossy().into_owned());
    let mut summaries = program
        .diagnostics
        .iter()
        .map(|d| d.diagnostic.summary.clone())
        .collect::<Vec<_>>();
    summaries.sort();
    assert_eq!(
        summaries,
        [
            "receiver cannot be matched through read-only `&T`",
            "receiver is not assignable: local is let",
        ]
    );
}

#[test]
fn unnamed_parameters_hold_their_arguments() {
    let root = temp_dir("unnamed_parameters_hold_their_arguments");
    let source = root.join("main.nia");
    write(
        &source,
        r#"
using std::process;

fun third(_: i32, _: i32, value: i32) i32 {
    value
}

fun pair(f: &Fun(i32, i32) i32) i32 {
    f(10, 20)
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let constant = \_ -> 7;
    let second = \_, y -> y;
    let call = \[constant] x: i32 -> constant(x);
    if third(1, 2, 3) != 3 or call(1) != 7 or pair(second) != 20 or pair(\_, _ -> 4) != 4 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("unnamed parameters must link");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run unnamed parameters");
    assert_eq!(status.code(), Some(0));
}
