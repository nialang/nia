// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn mutable_place_failures_explain_the_required_trait() {
    let checked = pipeline(
        r#"
fun invalid[T](pointer: T) ()
where T: Deref[Target = i32] {
    _ = &mut pointer.*;
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic.summary.contains("not assignable")
                && diagnostic.summary.contains("T: DerefMut")
                && diagnostic
                    .notes
                    .iter()
                    .any(|note| note.contains("DerefMut"))
                && diagnostic.help.iter().any(|help| help.contains("DerefMut"))
        }),
        "{:?}",
        checked.diagnostics
    );
    let checked = pipeline(
        r#"
fun valid[T](pointer: T) ()
where T: DerefMut[Target = i32] {
    _ = &mut pointer.*;
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn place_operations_do_not_reject_structural_error_recovery_types() {
    let checked = pipeline(
        r#"
fun invalid() () {
    _ = (&missing_index)[0usize];
    _ = (&missing_deref).*;
}
"#,
    );
    let summaries = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    for name in ["missing_index", "missing_deref"] {
        assert!(
            summaries
                .iter()
                .any(|summary| summary.contains(&format!("unknown value `{name}`"))),
            "missing {name} root: {summaries:?}"
        );
    }
    assert!(
        summaries.iter().all(|summary| {
            !summary.contains("does not implement Index")
                && !summary.contains("does not implement Deref")
                && !summary.contains("requires an index")
        }),
        "{summaries:?}"
    );
}

#[test]
fn invalid_index_arguments_do_not_request_trait_providers() {
    for index in ["missing", "&missing", "(missing, 1)"] {
        let checked = pipeline(&format!(
            "fun write(xs: &mut [u8]) () {{ xs[{index}] = 1; }}"
        ));
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.summary.contains("unknown value `missing`")),
            "{:?}",
            checked.diagnostics
        );
        assert!(
            checked.provider_demands.iter().all(|d| !matches!(
                d.request,
                crate::ProviderRequest::TraitImpl {
                    trait_name: nia_symbol::known::INDEX_MUT_TRAIT | nia_symbol::known::INDEX_TRAIT,
                    ..
                }
            )),
            "{index}: {:?}",
            checked.provider_demands
        );
    }
}

#[test]
fn constrained_index_uses_the_trait_index_type() {
    let checked = pipeline(
        r#"
fun inspect[T](value: T) usize
where T: Index[bool, Output = usize] {
    value[true]
}
"#,
    );

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn records_size_and_align_builtin_values() {
    let checked = pipeline(
        r#"
struct Pair {
    a: u8,
    b: i32,
}

fun main() usize {
    let mut size = std::builtin::size[Pair]();
    let mut align = std::builtin::align[Pair]();
    size + align
}

"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        checked
            .facts
            .iter_node_builtin_values()
            .any(|(_, value)| *value == BuiltinValue::Usize(8))
    );
    assert!(
        checked
            .facts
            .iter_node_builtin_values()
            .any(|(_, value)| *value == BuiltinValue::Usize(4))
    );
}

#[test]
fn layout_builtins_do_not_reject_error_recovery_types() {
    let checked = pipeline(
        r#"
fun main() usize {
    std::builtin::size[Missing]()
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
            .any(|summary| summary.contains("unknown type `Missing`")),
        "{summaries:?}"
    );
    assert!(
        summaries
            .iter()
            .all(|summary| !summary.contains("requires Missing: Sized")),
        "{summaries:?}"
    );
}

#[test]
fn required_builtin_types_report_each_nested_unresolved_leaf() {
    for ty in ["&Missing", "(Missing, i32)", "?Missing", "(Missing, Other)"] {
        let source = format!("fun inspect() () {{ _ = std::builtin::size[{ty}](); }}");
        let checked = pipeline(&source);
        let expected = if ty.contains("Other") { 2 } else { 1 };
        assert_eq!(
            checked.diagnostics.len(),
            expected,
            "{ty}: {:?}",
            checked.diagnostics
        );
        for diagnostic in checked.diagnostics.iter() {
            assert_eq!(diagnostic.code.as_str(), "E0201", "{ty}: {diagnostic:?}");
            let span = diagnostic.primary_span().expect("leaf span");
            assert!(
                matches!(&source[span.start..span.end], "Missing" | "Other"),
                "{ty}: {diagnostic:?}"
            );
        }
    }
    let checked = pipeline(
        r#"
struct Buffer[N: usize] { values: [i32; N] }
fun inspect[COUNT: usize]() () where Buffer[COUNT]: Sized { _ = std::builtin::size[Buffer[COUNT]](); }
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn records_field_offset_builtin_values() {
    let checked = pipeline(
        r#"
extern struct Pair {
    a: u8,
    b: u32,
}

union Bits {
    i: i32,
    f: f32,
}

fun main() usize {
    let mut b = std::builtin::offset[Pair]("b");
    let mut f = std::builtin::offset[Bits]("f");
    b + f
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        checked
            .facts
            .iter_node_builtin_values()
            .any(|(_, value)| *value == BuiltinValue::Usize(4))
    );
    assert!(
        checked
            .facts
            .iter_node_builtin_values()
            .any(|(_, value)| *value == BuiltinValue::Usize(0))
    );
    let body = checked
        .ir
        .function_bodies
        .values()
        .next()
        .expect("main body");
    assert!(body.stmts.iter().any(|stmt| {
        matches!(
            stmt.kind,
            nia_body_ir::TypedStmtKind::Binding(nia_body_ir::TypedBinding {
                value: Some(nia_body_ir::TypedExpr {
                    kind: nia_body_ir::TypedExprKind::BuiltinValue(
                        nia_body_ir::BuiltinConst::Usize(4)
                    ),
                    ..
                }),
                ..
            })
        )
    }));
}

#[test]
fn records_layout_builtins_for_const_generic_nominal_instances() {
    let checked = pipeline(
        r#"
struct Packet[N: usize] {
    marker: u8,
    values: [u32; N],
}

fun main() usize
where Packet[3]: Sized {
    std::builtin::size[Packet[3]]()
        + std::builtin::align[Packet[3]]()
        + std::builtin::offset[Packet[3]]("marker")
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let values = checked
        .facts
        .iter_node_builtin_values()
        .map(|(_, value)| value.clone())
        .collect::<Vec<_>>();
    assert!(values.contains(&BuiltinValue::Usize(16)), "{values:?}");
    assert!(values.contains(&BuiltinValue::Usize(4)), "{values:?}");
    assert!(values.contains(&BuiltinValue::Usize(12)), "{values:?}");
}

#[test]
fn rejects_invalid_field_offset_builtins() {
    let checked = pipeline(
        r#"
struct Pair {
    a: u8,
}

fun missing() usize {
    std::builtin::offset[Pair]("b")
}

fun non_aggregate() usize {
    std::builtin::offset[u32]("x")
}

fun non_string() usize {
    std::builtin::offset[Pair](0)
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("has no field `b`")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("requires a struct or union")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("field name must be a string literal")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn accepts_layout_builtins_as_array_lengths() {
    let checked = pipeline(
        r#"
struct Pair {
    a: u8,
    b: i32,
}

fun take_size(xs: [u8; std::builtin::size[Pair]()]) u8 {
    xs[0]
}

fun main() u8 {
    let mut exact: [u8; std::builtin::size[Pair]()] = [b'\0'; 8];
    let mut aligned: [u8; std::builtin::align[Pair]()] = [b'\0'; 4];
    _ = take_size(exact);
    aligned[0]
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        !body_ir_contains_error_expr(&checked.ir),
        "{:#?}",
        checked.ir
    );
}

#[test]
fn materializes_runtime_uses_of_const_string_values() {
    let checked = pipeline_with_len_provider(
        r#"
const default_value = b"default\0";
const text_value = "nia";

fun take_bytes(xs: &[u8]) usize {
    xs.len()
}

fun main() usize {
    let mut selected: &u8 = &default_value[0];
    let mut bytes: &[u8] = &default_value;
    let mut chars: &[char] = &text_value;
    (selected as usize) + take_bytes(&default_value) + bytes.len() + chars.len()
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn materializes_frozen_const_array_pointers_as_runtime_slices() {
    let checked = pipeline_with_len_provider(
        r#"
const values: &[usize] = &[5, 9, 13];

fun main() usize {
    values.len() + values[1]
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        !body_ir_contains_error_expr(&checked.ir),
        "{:#?}",
        checked.ir
    );
}

fn body_ir_contains_error_expr(ir: &nia_body_ir::BodyIr) -> bool {
    ir.function_bodies
        .values()
        .any(|body| typed_body_contains_error_expr(body))
}

fn typed_body_contains_error_expr(body: &nia_body_ir::TypedBody) -> bool {
    body.stmts.iter().any(typed_stmt_contains_error_expr)
        || body
            .tail
            .as_deref()
            .is_some_and(typed_expr_contains_error_expr)
}

fn typed_stmt_contains_error_expr(stmt: &nia_body_ir::TypedStmt) -> bool {
    match &stmt.kind {
        nia_body_ir::TypedStmtKind::Binding(binding) => binding
            .value
            .as_ref()
            .is_some_and(typed_expr_contains_error_expr),
        nia_body_ir::TypedStmtKind::PatternBinding(binding) => {
            typed_expr_contains_error_expr(&binding.value)
        }
        nia_body_ir::TypedStmtKind::Expr(expr)
        | nia_body_ir::TypedStmtKind::Defer(expr)
        | nia_body_ir::TypedStmtKind::Return(Some(expr)) => typed_expr_contains_error_expr(expr),
        nia_body_ir::TypedStmtKind::ForIn(for_in) => {
            typed_expr_contains_error_expr(&for_in.iter)
                || typed_body_contains_error_expr(&for_in.body)
        }
        nia_body_ir::TypedStmtKind::While(while_stmt) => {
            typed_expr_contains_error_expr(&while_stmt.cond)
                || typed_body_contains_error_expr(&while_stmt.body)
        }
        nia_body_ir::TypedStmtKind::Loop(loop_stmt) => {
            typed_body_contains_error_expr(&loop_stmt.body)
        }
        nia_body_ir::TypedStmtKind::Return(None)
        | nia_body_ir::TypedStmtKind::Break
        | nia_body_ir::TypedStmtKind::Continue => false,
    }
}

fn typed_expr_contains_error_expr(expr: &nia_body_ir::TypedExpr) -> bool {
    match &expr.kind {
        nia_body_ir::TypedExprKind::Error => true,
        nia_body_ir::TypedExprKind::StaticArrayPointer { array, .. }
        | nia_body_ir::TypedExprKind::Unary { expr: array, .. }
        | nia_body_ir::TypedExprKind::Cast { expr: array, .. }
        | nia_body_ir::TypedExprKind::Discard(array)
        | nia_body_ir::TypedExprKind::OptionalSome { expr: array }
        | nia_body_ir::TypedExprKind::ErrorOk { expr: array }
        | nia_body_ir::TypedExprKind::ErrorErr { expr: array }
        | nia_body_ir::TypedExprKind::TraitObjectUpcast { expr: array, .. }
        | nia_body_ir::TypedExprKind::TraitObjectCoercion { expr: array, .. } => {
            typed_expr_contains_error_expr(array)
        }
        nia_body_ir::TypedExprKind::Tuple(elems)
        | nia_body_ir::TypedExprKind::EnumVariant { fields: elems, .. } => {
            elems.iter().any(typed_expr_contains_error_expr)
        }
        nia_body_ir::TypedExprKind::Binary { lhs, rhs, .. }
        | nia_body_ir::TypedExprKind::Index { lhs, index: rhs } => {
            typed_expr_contains_error_expr(lhs) || typed_expr_contains_error_expr(rhs)
        }
        nia_body_ir::TypedExprKind::Call { args, .. } => {
            args.iter().any(typed_expr_contains_error_expr)
        }
        nia_body_ir::TypedExprKind::Slice { lhs, range, .. } => {
            typed_expr_contains_error_expr(lhs)
                || range
                    .start
                    .as_deref()
                    .is_some_and(typed_expr_contains_error_expr)
                || range
                    .end
                    .as_deref()
                    .is_some_and(typed_expr_contains_error_expr)
        }
        nia_body_ir::TypedExprKind::Block(body) => typed_body_contains_error_expr(body),
        nia_body_ir::TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            typed_expr_contains_error_expr(cond)
                || typed_body_contains_error_expr(then_branch)
                || else_branch
                    .as_deref()
                    .is_some_and(typed_expr_contains_error_expr)
        }
        _ => false,
    }
}

#[test]
fn materializes_const_byte_string_call_arguments() {
    let checked = pipeline_with_len_provider(
        r#"
const default_value = b"default\0";

fun take_bytes(xs: &[u8]) usize {
    xs.len()
}

fun main() usize {
    take_bytes(&default_value)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn builtin_array_receivers_use_contextual_slice_adjustments() {
    let checked = pipeline(
        r#"
fun main() i32 {
    let values = [1i32, 2];
    let mut writable = [3i32, 4];
    let read = values.ptr();
    let write = writable.ptrMut();
    write.* = 5;
    let literal = b"text\0".ptr();
    read.* + write.* + literal[0] as i32
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let addresses = checked
        .facts
        .iter_node_expr_adjustments()
        .filter_map(|(_, plan)| match plan.steps.as_slice() {
            [
                ExprAdjustment::AddressOf(address),
                ExprAdjustment::PointerArrayToSlice(view),
            ] => {
                assert_eq!(address.target_ty, view.pointer_ty);
                assert_eq!(address.is_readonly, view.is_readonly);
                Some(address.is_readonly)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(addresses.len(), 3);
    assert_eq!(addresses.iter().filter(|readonly| **readonly).count(), 2);
}

#[test]
fn builtin_mutable_array_receivers_require_a_writable_place() {
    for source in [
        "fun main() () { let values = [1i32, 2]; _ = values.ptrMut(); }",
        "fun main() () { _ = [1i32, 2].ptrMut(); }",
        "fun main() () { _ = b\"text\\0\".ptrMut(); }",
        "fun main(values: &[i32; 2]) () { _ = values.ptrMut(); }",
    ] {
        let checked = pipeline(source);
        assert!(!checked.diagnostics.is_empty(), "{source}");
        assert!(
            checked.facts.iter_node_expr_adjustments().all(|(_, plan)| {
                !plan.steps.iter().any(|step| {
                    matches!(
                        step,
                        ExprAdjustment::AddressOf(_) | ExprAdjustment::PointerArrayToSlice(_)
                    )
                })
            }),
            "a rejected receiver must not retain a partial conversion: {source}"
        );
    }
}

#[test]
fn checks_slices_len_ptr_and_indexing() {
    let checked = pipeline_with_len_provider(
        r#"
fun read(xs: & [i32]) i32 {
    xs[0]
}

fun write(xs: &mut [i32]) i32 {
    xs[0] = 10;
    xs[0]
}

fun main() i32 {
    let mut xs: [i32; 4] = [1, 2, 3, 4];
    let mut s = & xs[..];
    let mut t = & xs[1..=2];
    let mut p = & xs[0];
    let mut single = & p[..];
    _ = s.ptr();
    xs.len() as i32 + s.len() as i32 + t.len() as i32 + single.len() as i32 + read(s)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn preserves_full_range_span_for_slice_trait_calls() {
    let source = r#"
fun take[S](items: S) [S as Slice[..]]::Output
where S: Slice[..] {
    & items[..]
}
"#;
    let checked = pipeline(source);
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);

    let range = checked
        .ir
        .function_bodies
        .values()
        .filter_map(|body| body.tail.as_deref())
        .find_map(|tail| match &tail.kind {
            nia_body_ir::TypedExprKind::Call {
                callee:
                    nia_body_ir::TypedCallee::BuiltinTraitMethodCall(
                        nia_body_ir::BuiltinTraitMethodCall {
                            method: nia_ids::BuiltinTraitMethod::Slice,
                            ..
                        },
                    ),
                args,
            } => args.first(),
            _ => None,
        })
        .expect("lowered Slice call range argument");
    assert!(matches!(range.kind, nia_body_ir::TypedExprKind::Range(_)));
    let start = source.find("items[..]").expect("slice expression");
    assert_eq!(
        range.span,
        nia_span::Span::new(start, start + "items[..]".len())
    );
}

#[test]
fn checks_memory_intrinsic_builtins() {
    let checked = pipeline(
        r#"
fun main() () {
    let mut dst: [u8; 4] = [0, 0, 0, 0];
    let src: [u8; 4] = [1, 2, 3, 4];
    std::builtin::memcpy(&mut dst[..], &src[..]);
    std::builtin::memmove(&mut dst[1..], &dst[0..3]);
    std::builtin::memset(&mut dst[..], 0);
    let mut ints: [i32; 2] = [0, 0];
    let src_ints: [i32; 2] = [1, 2];
    std::builtin::memcpy[i32](&mut ints[..], &src_ints[..]);
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let body = checked
        .ir
        .function_bodies
        .values()
        .next()
        .expect("main body");
    let intrinsic_count = body
        .stmts
        .iter()
        .filter(|stmt| {
            matches!(
                stmt.kind,
                nia_body_ir::TypedStmtKind::Expr(nia_body_ir::TypedExpr {
                    kind: nia_body_ir::TypedExprKind::MemoryIntrinsic(_),
                    ..
                })
            )
        })
        .count();
    assert_eq!(intrinsic_count, 4);
}

#[test]
fn rejects_invalid_memory_intrinsic_builtins() {
    let checked = pipeline(
        r#"
fun readonly(xs: & [u8]) () {
    std::builtin::memcpy(xs, xs);
}

fun memset_non_byte() () {
    let mut xs: [i32; 2] = [1, 2];
    std::builtin::memset(&mut xs[..], 0);
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("destination must be mutable")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("destination element")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn offset_preserves_unresolved_field_name_root() {
    let checked = pipeline(
        r#"
struct Point { x: i32 }

fun main() () {
    _ = std::builtin::offset[Point](missing);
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
            .filter(|summary| summary.contains("unknown value"))
            .count(),
        1,
        "{summaries:?}"
    );
    assert!(
        summaries
            .iter()
            .all(|summary| !summary.contains("field name must be a string literal")),
        "{summaries:?}"
    );
}

#[test]
fn rejects_bare_range_index_and_readonly_slice_assignment() {
    let checked = pipeline(
        r#"
fun main(xs: & [i32]) i32 {
    let mut y = xs[..];
    xs[0] = 1;
    0
}
"#,
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .summary
                .contains("range index expression must be taken as a slice pointer")
        }),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.summary.contains("slice is read-only") }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_array_literal_element_types() {
    let checked = pipeline(
        r#"
fun main(flag: bool) i32 {
    let mut xs: [i32; 2] = [1, flag];
    let mut ys: [i32; 3] = [flag; 3];
    0
}
"#,
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("array literal element"))
            .count(),
        2
    );
}

#[test]
fn checks_array_literal_lengths_and_inferred_lengths() {
    let checked = pipeline(
        r#"
fun take_pair(xs: [i32; 2]) i32 {
    xs[0]
}

fun main() i32 {
    let mut inferred: [i32; 2] = [1, 2];
    let mut repeated: [i32; 3] = [1; 3];
    let mut too_many: [i32; 2] = [1, 2, 3];
    let mut bad_repeat: [i32; 2] = [1; 3];
    take_pair([1, 2])
}
"#,
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("array literal length mismatch"))
            .count(),
        2
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer"))
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("call argument"))
    );
}

#[test]
fn infers_unannotated_array_literal_bindings() {
    let checked = pipeline(
        r#"
static mut global_xs = [1, 2, 3];

fun take_triplet(xs: [i32; 3]) i32 {
    xs[2]
}

fun take_i64_triplet(xs: [i64; 3]) i64 {
    xs[2]
}

fun take_matrix(xs: [[i32; 2]; 2]) i32 {
    xs[1][0]
}

struct Box[T] {
    value: T,
}

fun take_box_matrix(xs: [[Box[i32]; 2]; 2]) i32 {
    xs[1][0].value
}

fun main() i32 {
    let mut xs = [1, 2, 3];
    let mut repeated = [1; 3];
    let mut anchored = [1, xs[0], 3];
    let mut suffix_anchored = [1, 2i64, 3];
    let mut matrix = [[1, 2], [3, 4]];
    let mut typed_matrix = [
        [Box[i32] { value: 1 }, Box[i32] { value: 2 }],
        [Box[i32] { value: 3 }, Box[i32] { value: 4 }],
    ];
    let mut bad = [xs[0], true];
    _ = take_triplet(global_xs);
    _ = take_triplet(xs);
    _ = take_triplet(repeated);
    _ = take_triplet(anchored);
    _ = take_i64_triplet(suffix_anchored);
    _ = take_matrix(matrix);
    _ = take_box_matrix(typed_matrix);
    0
}
"#,
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("array literal element"))
            .count(),
        1,
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("array literal requires an expected")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("call argument")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_pointer_to_nested_fixed_array_parameters() {
    let checked = pipeline(
        r#"
fun touch(xs: &mut ([[i32; 2]; 2])) () {
    _ = xs;
}

fun main() () {
    let mut matrix: [[i32; 2]; 2] = [[1, 2], [3, 4]];
    touch(&mut matrix);
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn checks_mutable_slice_iteration() {
    let checked = pipeline_with_len_provider(
        r#"
struct SliceIterMut[T]
where T: Sized
{
    ptr: &mut T,
    len: usize,
    index: usize,
}

extend[T] SliceIterMut[T]
where T: Sized
{
    fun from_raw_parts(ptr: &mut T, len: usize) SliceIterMut[T] {
        Self { ptr, len, index: 0 }
    }
}

extend[T] SliceIterMut[T] : Iterator
where T: Sized
{
    type Item = &mut T;

    fun next(&mut self) ?&mut T {
        if self.index >= self.len {
            null
        } else {
            let item = (self.ptr as usize + self.index * std::builtin::size[T]()) as &mut T;
            self.index += 1usize;
            ?item
        }
    }
}

extend[T] [T]
where T: Sized
{
    fun iter_mut(&mut self) SliceIterMut[T] {
        SliceIterMut[T]::from_raw_parts(self.ptrMut(), self.len())
    }
}

fun main() () {
    let mut values: [i32; 3] = [1, 2, 3];
    let mut slice = &mut values[..];
    for value in slice.iter_mut() {
        value.* = value.* + 1;
    }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn reports_invalid_array_repeat_count() {
    let checked = pipeline(
        r#"
fun main() i32 {
    let mut bad: [i32; 2] = [1; 1 / 0];
    0
}
"#,
    );
    assert!(checked.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .summary
            .contains("array repeat count is not a valid constant")
            && diagnostic.summary.contains("division by zero")
    }));
}

#[test]
fn checks_large_array_repeat_count_from_const_binding() {
    let checked = pipeline(
        r#"
const N: usize = 1048576;

fun main() i32 {
    let mut buffer: [u8; N] = [0u8; N];
    0
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        checked
            .facts
            .iter_node_array_repeat_counts()
            .any(|(_, count)| *count == nia_ty::ArrayLenTy::ConstValue(1048576)),
        "{:?}",
        checked
            .facts
            .iter_node_array_repeat_counts()
            .collect::<Vec<_>>()
    );
}

#[test]
fn checks_text_and_byte_string_literal_types() {
    let checked = pipeline(
        r#"
fun main() i32 {
    let mut text: [char; 3] = "中a\n";
    let mut adjacent_text: [char; 9] = "中" "" "a\n" "" "b" "c" "" "done";
    let mut inferred_text: [char; _] = "hi";
    let mut split_text: [char; 11] = (
        "hello\n"
        "world"
    );
    let mut split_bytes: [u8; 11] = (
        b"hello\n"
        b"world"
    );
    let mut bytes: [u8; 4] = b"nia\0";
    let mut adjacent_bytes: [u8; 4] = b"" b"n" b"" b"i" b"" b"a" b"" b"\0";
    let mut nul_terminated: [u8; 4] = b"nia\0";
    let mut adjacent_nul_terminated: [u8; 4] = b"" b"n" b"" b"i" b"" b"a" b"" b"\0";
    let mut wrong_text_len: [char; 2] = "中a\n";
    let mut bad_bytes: [u8; 3] = "nia";
    let mut byte: u8 = b'a';
    let mut ch: char = 'a';
    let mut code: u32 = ch as u32;
    let mut bad_char: char = code as char;
    let mut bad_byte: u8 = 'a';
    0
}
"#,
    );
    assert_eq!(
        checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.summary.contains("binding initializer"))
            .count(),
        3
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("cannot cast u32 to char")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("text"))
    );
}

#[test]
fn checks_index_and_address_of_array_elements() {
    let checked = pipeline(
        r#"
extern fun puts(ptr: &u8) i32;

static hello = b"hello\0";

fun main(flag: bool) i32 {
    let mut xs: [u8; 2] = [1, 2];
    let mut p: &u8 = &xs[0];
    let mut c: &u8 = &hello[0];
    _ = puts(&hello[0]);
    _ = xs[flag];
    0
}
"#,
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("binding initializer"))
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("call argument"))
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("[u8; 2]: Index[bool]")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn checks_literal_and_pointer_array_to_slice_coercions_and_rvalue_reference_targets() {
    let checked = pipeline(
        r#"
fun take(xs: & [i32]) i32 {
    xs.len() as i32
}

fun mutate(xs: &mut [i32]) i32 {
    xs[0] = 9;
    xs[0]
}

fun bytes(xs: & [u8]) i32 {
    xs.len() as i32
}

fun main() i32 {
    let mut ro: & [char] = &"abc";
    let mut rb: & [u8] = &b"abc";
    let mut rc: & [u8] = &b"hi\0";
    let mut cast_text: & [char] = &"abc" as &[char];
    let mut cast_bytes: & [u8] = &b"abc" as &[u8];
    let mut cast_cbytes: & [u8] = &b"hi\0" as &[u8];
    let mut arr: [i32; 2] = [6, 7];
    let mut from_place: & [i32] = &arr;
    let mut cast_from_place: & [i32] = &arr as &[i32];
    let mut from_string: & [u8] = &b"hi\0";
    let mut literal_ptr: &u8 = (&b"hi\0").ptr();
    _ = take(&[1, 2, 3]);
    _ = mutate(&mut [4, 5]);
    _ = bytes(&b"hi\0");
    _ = literal_ptr;

    let mut int_ptr: &i32 = &10;
    let mut sum_ptr: &i32 = &(1 + 2);
    let mut call_ptr: &i32 = &make();
    let mut temp_slice: & [i32] = & [1, 2, 3][..];
    0
}

fun make() i32 {
    42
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
            .any(|diagnostic| diagnostic.summary.contains("call argument")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("reference target")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        !checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("slice target")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        pointer_array_to_slice_adjustment_count(&checked.facts) >= 3,
        "{:?}",
        checked
            .facts
            .iter_node_expr_adjustments()
            .collect::<Vec<_>>()
    );
}

#[test]
fn keeps_array_to_slice_casts_explicit_while_allowing_auto_address() {
    let checked = pipeline(
        r#"
fun take(xs: &[i32]) i32 {
    xs[0]
}

fun main() i32 {
    let mut arr: [i32; 2] = [1, 2];
    let mut from_place: &[i32] = arr;
    let mut from_literal: &[i32] = [3, 4];
    let mut cast_place = arr as &[i32];
    let mut cast_literal = [7, 8] as &[i32];
    take(arr) + take([5, 6])
}
"#,
    );
    let messages = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        !messages
            .iter()
            .any(|message| message.contains("expected &[i32], got [i32; 2]")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .filter(|message| message.contains("invalid cast: cannot cast [i32; 2] to &[i32]"))
            .count()
            >= 2,
        "{messages:?}"
    );
}

#[test]
fn automatically_addresses_values_for_slice_parameters() {
    let checked = pipeline(
        r#"
fun take(xs: &[i32]) i32 { xs[0] }

fun main() i32 {
    let values: [i32; 2] = [1, 2];
    take(values) + take([3, 4])
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        pointer_array_to_slice_adjustment_count(&checked.facts) >= 2,
        "{:?}",
        checked
            .facts
            .iter_node_expr_adjustments()
            .collect::<Vec<_>>()
    );
}

#[test]
fn automatically_addresses_string_array_values_for_slice_parameters() {
    let checked = pipeline_with_len_provider(
        r#"
fun take_text(text: &[char]) usize {
    text.len()
}

fun take_bytes(bytes: &[u8]) usize {
    bytes.len()
}

fun main() usize {
    let text = "nia";
    let bytes = b"nia";
    take_text("nia") + take_text(text) + take_bytes(b"nia") + take_bytes(bytes)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(
        pointer_array_to_slice_adjustment_count(&checked.facts) >= 4,
        "{:?}",
        checked
            .facts
            .iter_node_expr_adjustments()
            .collect::<Vec<_>>()
    );
}

#[test]
fn automatically_addresses_readonly_and_mutable_pointer_parameters() {
    let checked = pipeline(
        r#"
fun read(value: &i32) i32 { value.* }

fun write(value: &mut i32) i32 {
    value.* = value.* + 1;
    value.*
}

fun main() i32 {
    let mut value = 4;
    read(value) + write(value)
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_automatic_mutable_address_of_readonly_values() {
    let checked = pipeline(
        r#"
fun write(value: &mut i32) () { value.* = 1; }

fun main(value: &i32) () {
    write(value)
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("expected &mut i32")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn coerces_mutable_references_and_slices_to_readonly_expected_types() {
    let checked = pipeline(
        r#"
fun read_ptr(x: &i32) i32 {
    x.*
}

fun read_slice(xs: &[i32]) i32 {
    xs[0]
}

fun generic_ptr[T](x: &T) T {
    x.*
}

fun generic_slice[T](xs: &[T]) T {
    xs[0]
}

fun main(mut_ptr: &mut i32, mut_slice: &mut [i32]) i32 {
    let mut ro_ptr: &i32 = mut_ptr;
    let mut ro_slice: &[i32] = mut_slice;
    read_ptr(mut_ptr)
        + read_slice(mut_slice)
        + generic_ptr(mut_ptr)
        + generic_slice(mut_slice)
        + ro_ptr.*
        + ro_slice[0]
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_readonly_references_and_slices_for_mutable_expected_types() {
    let checked = pipeline(
        r#"
fun write_ptr(x: &mut i32) () {
    x.* = 1;
}

fun write_slice(xs: &mut [i32]) () {
    xs[0] = 1;
}

fun main(ro_ptr: &i32, ro_slice: &[i32]) () {
    write_ptr(ro_ptr);
    write_slice(ro_slice);
}
"#,
    );
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("expected &mut i32, got &i32")),
        "{:?}",
        checked.diagnostics
    );
    assert!(
        checked.diagnostics.iter().any(|diagnostic| diagnostic
            .summary
            .contains("expected &mut [i32], got &[i32]")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn indexes_mutable_pointer_values_as_indirect_places() {
    let checked = pipeline(
        r#"
fun slice(xs: &mut [i32]) &mut [i32] {
    xs
}

fun main(xs: &mut [i32]) i32 {
    slice(xs)[0usize] = 41;
    slice(xs)[0usize] += 1;
    slice(xs)[0usize]
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn slices_mutable_pointer_values_as_indirect_places() {
    let checked = pipeline(
        r#"
fun slice(xs: &mut [i32]) &mut [i32] {
    xs
}

fun write(xs: &mut [i32]) () {
    xs[0] = 1;
}

fun main(xs: &mut [i32], ptr: &mut i32) () {
    let view = xs;
    write(&mut view[1..3]);
    write(&mut slice(view)[0..1]);
    let raw = ptr;
    write(&mut raw[0..2]);
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn rejects_mutable_slices_through_readonly_pointer_values() {
    for (body, pointer) in [
        ("let view = xs; _ = &mut view[0..1];", "&[i32]"),
        ("let raw = ptr; _ = &mut raw[0..1];", "&i32"),
    ] {
        let checked = pipeline(&format!(
            "fun main(xs: &[i32], ptr: &i32) () {{\n    {body}\n}}\n"
        ));
        // The pointee type rejects the slice; the `let` binding is irrelevant.
        let expected = format!("{pointer}: SliceMut");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.summary.contains(&expected)),
            "{body}: {:?}",
            checked.diagnostics
        );
        assert!(
            !checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.summary.contains("local is let")),
            "{body}: {:?}",
            checked.diagnostics
        );
    }
}

#[test]
fn mutable_slices_of_array_values_still_require_a_writable_binding() {
    let checked =
        pipeline("fun main() () {\n    let xs: [i32; 4] = [0; 4];\n    _ = &mut xs[0..1];\n}\n");
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.summary.contains("local is let")),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn rejects_array_pointer_to_element_pointer_coercions() {
    let checked = pipeline(
        r#"
fun main() () {
    let mut bytes: [u8; 4] = [1, 2, 3, 0];
    let mut byte_ptr: &u8 = b"hello";
    let mut array_ptr: &u8 = bytes;
    _ = byte_ptr;
    _ = array_ptr;
}
"#,
    );
    let messages = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        messages
            .iter()
            .filter(|message| message.contains("expected &u8"))
            .count()
            >= 2,
        "{messages:?}"
    );
}
