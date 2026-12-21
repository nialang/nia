// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn parses_explicit_generic_function_instantiation() {
    let (module, errors) = parse_module(
        r#"
fun id[T](value: T) T { value }
fun main() i32 {
    id[i32](1)
}

"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    assert!(matches!(callee.kind, ExprKind::BracketSuffix { .. }));
}

#[test]
fn recovers_when_generic_argument_replay_cannot_produce_a_type() {
    let (module, errors) = parse_module(
        r#"
fun main() i32 {
    missing[&]
}
"#,
    );
    assert!(
        !errors.is_empty(),
        "malformed generic argument must be diagnosed"
    );
    let _ = module;
}

#[test]
fn generic_type_or_const_arguments_retain_both_origins() {
    let source = "type Alias = Box[i32];\n";
    let version = version(1);
    let LoweredModule {
        module,
        errors,
        origins,
    } = lower_with(source, Some(version));

    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::TypeAlias(alias) = &module.items[0].kind else {
        panic!("expected type alias");
    };
    let Some(TypeRef {
        kind: TypeKind::Path { segments },
        ..
    }) = alias.ty.as_ref()
    else {
        panic!("expected path type");
    };
    let [segment] = segments.as_slice() else {
        panic!("expected one path segment");
    };
    let [TypeArg::TypeOrConst { ty, expr }] = segment.args.as_slice() else {
        panic!("expected ambiguous type or const argument");
    };

    assert_eq!(
        origins
            .locator(SyntaxKind::Type, ty.span)
            .unwrap()
            .source_version(),
        version
    );
    assert_eq!(
        origins
            .locator(SyntaxKind::Expr, expr.span)
            .unwrap()
            .source_version(),
        version
    );
}

#[test]
fn parses_generic_type_prefix_associated_call() {
    let (module, errors) = parse_module(
        r#"
struct Box[T] {
    value: T,
}

extend[T] Box[T] {
    fun make(value: T) Box[T] {
        Self { value }
    }
}

fun main() Box[i32] {
    Box[i32]::make(1)
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[2].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    let ExprKind::Qualified { lhs, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    assert!(matches!(lhs.kind, ExprKind::BracketSuffix { .. }));
}

#[test]
fn parses_structural_type_target_associated_call() {
    let (module, errors) = parse_module(
        r#"
extend[T] &T {
    fun is_null(self) bool {
        self as usize == 0
    }
}

fun main(ptr: &u8) bool {
    [&u8]::is_null(ptr)
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    let ExprKind::Qualified { lhs, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    assert!(matches!(lhs.kind, ExprKind::TypeTarget { .. }));
}

#[test]
fn parses_trait_target_associated_const_projection() {
    let (module, errors) = parse_module(
        r#"
trait Simd {
    const Lanes: usize;
}

fun lanes[T]() usize where T: Simd {
    [T as Simd]::Lanes
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Qualified { lhs, name, .. } = &tail.kind else {
        panic!("expected qualified projection");
    };
    assert_eq!(*name, sym("Lanes"));
    assert!(matches!(lhs.kind, ExprKind::TraitTarget { .. }));
}

#[test]
fn retains_the_selected_name_span_in_qualified_values() {
    let source = r#"
fun main() i32 {
    missing::value()
}
"#;
    let (module, errors) = parse_module(source);
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let call = function
        .body
        .as_ref()
        .and_then(|body| body.tail.as_ref())
        .expect("expected call");
    let ExprKind::Call { callee, .. } = &call.kind else {
        panic!("expected call expression");
    };
    let ExprKind::Qualified { name_span, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    let start = source.find("value").expect("selected name source span");
    assert_eq!(*name_span, Span::new(start, start + "value".len()));
}

#[test]
fn parses_deep_pointer_structural_type_target_associated_call() {
    let (module, errors) = parse_module(
        r#"
extend &&&&&& &&i32 {
    fun is_null(self) bool {
        self as usize == 0
    }
}

fun main(ptr: &&&&&& &&i32) bool {
    [&&&&&& &&i32]::is_null(ptr)
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    let ExprKind::Qualified { lhs, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    assert!(matches!(lhs.kind, ExprKind::TypeTarget { .. }));
}

#[test]
fn parses_array_structural_type_target_associated_call() {
    let (module, errors) = parse_module(
        r#"
extend[T] [T; 3] {
    fun first(self) T {
        self[0]
    }
}

fun main(triple: [i32; 3]) i32 {
    [[i32; 3]]::first(triple)
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    let ExprKind::Qualified { lhs, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    assert!(matches!(lhs.kind, ExprKind::TypeTarget { .. }));
}

#[test]
fn parses_array_structural_type_target_in_binary_expr() {
    let (module, errors) = parse_module(
        r#"
extend[T] [T; 3] {
    fun first(self) T {
        self[0]
    }
}

fun zero() i32 {
    0
}

fun main(triple: [i32; 3]) i32 {
    [[i32; 3]]::first(triple) + zero() as i32
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[2].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    assert!(matches!(tail.kind, ExprKind::Binary { .. }));
}

#[test]
fn parses_explicit_associated_type_projection() {
    let (module, errors) = parse_module(
        r#"
trait Source {
    type Item;

    fun get(&self) [Self as Source]::Item;
}

fun read[T](value: &T) [T as Source]::Item
where T: Source {
    value.get()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Trait(item_trait) = &module.items[0].kind else {
        panic!("expected trait");
    };
    let return_ty = item_trait.methods[0]
        .function
        .return_type
        .as_ref()
        .expect("expected return type");
    assert!(matches!(return_ty.kind, TypeKind::Projection { .. }));
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let return_ty = function.return_type.as_ref().expect("expected return type");
    assert!(matches!(return_ty.kind, TypeKind::Projection { .. }));
}

#[test]
fn parses_generic_trait_associated_type_projection() {
    let (module, errors) = parse_module(
        r#"
trait Add[Rhs] {
    type Output;

    fun add(&self, rhs: Rhs) [Self as Add[Rhs]]::Output;
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Trait(item_trait) = &module.items[0].kind else {
        panic!("expected trait");
    };
    let return_ty = item_trait.methods[0]
        .function
        .return_type
        .as_ref()
        .expect("expected return type");
    let TypeKind::Projection {
        trait_ref, name, ..
    } = &return_ty.kind
    else {
        panic!("expected projection");
    };
    assert_eq!(*name, sym("Output"));
    let TypeKind::Path { segments } = &trait_ref.kind else {
        panic!("expected trait path");
    };
    assert_eq!(type_path_name(&segments[0]), Some(sym("Add")));
    assert_eq!(segments[0].args.len(), 1);
}

#[test]
fn parses_range_types_and_expressions() {
    let (module, errors) = parse_module(
        r#"
trait Slice[R] {
    type Output;
}

fun take[S](items: S, end: usize) [S as Slice[usize..usize]]::Output
where S: Slice[..] {
    0..end
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let return_ty = function.return_type.as_ref().expect("expected return type");
    let TypeKind::Projection { trait_ref, .. } = &return_ty.kind else {
        panic!("expected projection");
    };
    let TypeKind::Path { segments } = &trait_ref.kind else {
        panic!("expected trait path");
    };
    assert!(matches!(
        segments[0].args[0],
        TypeArg::Type(TypeRef {
            kind: TypeKind::Range { .. },
            ..
        })
    ));
    let bound = &function.where_clause.predicates[0].bounds[0];
    let TypeKind::Path { segments } = &bound.kind else {
        panic!("expected bound path");
    };
    assert!(matches!(
        segments[0].args[0],
        TypeArg::Type(TypeRef {
            kind: TypeKind::Range {
                start: None,
                end: None,
                ..
            },
            ..
        })
    ));
    let body = function.body.as_ref().expect("expected body");
    assert!(matches!(
        body.tail.as_ref().map(|tail| &tail.kind),
        Some(ExprKind::Range(_))
    ));
}

#[test]
fn parses_associated_type_bindings_in_where_bounds() {
    let (module, errors) = parse_module(
        r#"
trait Add[Rhs] {
    type Output;
}

trait Mapper[A, B] {
    type C;
    type D;
}

fun add_same[T](a: T, b: T) T
where T: Add[T, Output = T] {
    a
}

fun mapped[T, A, B](value: T) T
where T: Mapper[A, B, C = i32, D = bool] {
    value
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(add_same) = &module.items[2].kind else {
        panic!("expected function");
    };
    let add_bound = &add_same.where_clause.predicates[0].bounds[0];
    let TypeKind::Path { segments } = &add_bound.kind else {
        panic!("expected path bound");
    };
    assert_eq!(segments[0].args.len(), 2);
    assert!(matches!(
        segments[0].args[1],
        TypeArg::AssocBinding {
            key: nia_ast::AssocBindingKey::Name(ref name),
            ..
        } if *name == sym("Output")
    ));
    let ItemKind::Function(mapped) = &module.items[3].kind else {
        panic!("expected function");
    };
    let mapper_bound = &mapped.where_clause.predicates[0].bounds[0];
    let TypeKind::Path { segments } = &mapper_bound.kind else {
        panic!("expected path bound");
    };
    assert_eq!(segments[0].args.len(), 4);
    assert!(matches!(
        segments[0].args[2],
        TypeArg::AssocBinding {
            key: nia_ast::AssocBindingKey::Name(ref name),
            ..
        } if *name == sym("C")
    ));
    assert!(matches!(
        segments[0].args[3],
        TypeArg::AssocBinding {
            key: nia_ast::AssocBindingKey::Name(ref name),
            ..
        } if *name == sym("D")
    ));
}

#[test]
fn parses_trait_associated_const_requirements() {
    let (module, errors) = parse_module(
        r#"
trait Simd {
    type Lane;
    const Lanes: usize;
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Trait(item_trait) = &module.items[0].kind else {
        panic!("expected trait");
    };
    assert_eq!(item_trait.associated_types.len(), 1);
    assert_eq!(item_trait.associated_values.len(), 1);
    assert_eq!(item_trait.associated_values[0].name, sym("Lanes"));
    assert!(matches!(
        item_trait.associated_values[0].ty.kind,
        TypeKind::Path { .. }
    ));

    let (_, errors) = parse_module(
        r#"
trait Bad {
    const Value: usize = 1usize;
}
"#,
    );
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("cannot have initializers")),
        "{errors:?}"
    );
}

#[test]
fn parses_structural_type_targets_after_if_statements() {
    let (module, errors) = parse_module(
        r#"
extend[T] &T {
    fun is_null(self) bool {
        self as usize == 0
    }
}

extend[T] [T; 3] {
    fun first(self) T {
        self[0]
    }
}

fun zero() usize {
    0usize
}

fun main(ptr: &u8, triple: [i32; 3]) i32 {
    if [&u8]::is_null(ptr) {}
    [[i32; 3]]::first(triple) + zero() as i32
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[3].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    assert!(matches!(tail.kind, ExprKind::Binary { .. }));
}

#[test]
fn parses_index_before_field_as_index_not_generic_instantiation() {
    let (module, errors) = parse_module(
        r#"
fun main(items: &[i32], i: usize) i32 {
    items[i].value
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Field { lhs, .. } = &tail.kind else {
        panic!("expected field");
    };
    assert!(matches!(lhs.kind, ExprKind::BracketSuffix { .. }));
}

#[test]
fn parses_lowercase_generic_associated_call_with_colon_colon() {
    let (module, errors) = parse_module(
        r#"
struct box[T] {
    value: T,
}

extend[T] box[T] {
    fun make(value: T) box[T] {
        Self { value }
    }
}

fun main() box[i32] {
    box[i32]::make(1)
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[2].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("expected call");
    };
    let ExprKind::Qualified { lhs, .. } = &callee.kind else {
        panic!("expected qualified callee");
    };
    assert!(matches!(lhs.kind, ExprKind::BracketSuffix { .. }));
}

#[test]
fn projection_arguments_retain_type_and_associated_value_readings() {
    let (module, errors) =
        parse_module("type Result[X] = Pair[[X as Source]::Item, [X as Source]::Count];");
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::TypeAlias(alias) = &module.items[0].kind else {
        panic!()
    };
    let TypeKind::Path { segments } = &alias.ty.as_ref().unwrap().kind else {
        panic!()
    };
    assert_eq!(segments[0].args.len(), 2);
    for arg in &segments[0].args {
        let TypeArg::TypeOrConst { ty, expr } = arg else {
            panic!("missing projection reading")
        };
        let TypeKind::Projection { name, .. } = ty.kind else {
            panic!()
        };
        let ExprKind::Qualified {
            lhs, name: member, ..
        } = &expr.kind
        else {
            panic!()
        };
        assert_eq!(name, *member);
        assert!(matches!(lhs.kind, ExprKind::TraitTarget { .. }));
        assert_eq!(ty.span, expr.span);
    }
}
