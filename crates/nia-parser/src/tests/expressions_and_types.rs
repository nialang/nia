// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn nested_bracket_type_retains_ambiguous_const_argument() {
    let (module, errors) = parse_module("fun inspect() () { consume[Buffer[COUNT]]() }");
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("function");
    };
    let tail = function.body.as_ref().unwrap().tail.as_ref().unwrap();
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("call");
    };
    let ExprKind::BracketSuffix { args, .. } = &callee.kind else {
        panic!("bracket arguments");
    };
    let TypeKind::Path { segments } = &args[0].ty.as_ref().unwrap().kind else {
        panic!("type path");
    };
    assert!(
        matches!(&segments[0].args[0], TypeArg::TypeOrConst { expr, .. } if matches!(expr.kind, ExprKind::Ident(name) if name == sym("COUNT")))
    );
}

// A bracket argument containing `bool`, a keyword no expression contains,
// is the array type it spells, not a failed array expression (issue #3).
#[test]
fn bracket_argument_with_bool_element_is_an_array_type() {
    let (module, errors) = parse_module("fun inspect() () { consume[[bool; 10]]() }");
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("function");
    };
    let tail = function.body.as_ref().unwrap().tail.as_ref().unwrap();
    let ExprKind::Call { callee, .. } = &tail.kind else {
        panic!("call");
    };
    let ExprKind::BracketSuffix { args, .. } = &callee.kind else {
        panic!("bracket arguments");
    };
    assert!(args[0].expr.is_none(), "{:?}", args[0].expr);
    assert!(
        matches!(
            &args[0].ty.as_ref().expect("type reading").kind,
            TypeKind::Array { .. }
        ),
        "{:?}",
        args[0].ty
    );
}

#[test]
fn rejected_type_recovery_reports_the_error_and_keeps_following_items() {
    for source in [
        "fun invalid(value: self) {} fun after() {}",
        "struct Invalid { field: self, next: i32 } fun after() {}",
        "fun invalid() { let value: i32 extra = 0; } fun after() {}",
    ] {
        let (module, errors) = parse_module(source);
        assert!(
            errors
                .iter()
                .any(|error| error.message == "invalid type syntax"),
            "{source}: {errors:?}"
        );
        assert!(matches!(&module.items.last().expect("following item").kind,
            ItemKind::Function(function) if function.name == sym("after")));
    }
}

#[test]
fn bracket_arguments_keep_receiver_and_namespace_value_readings() {
    let source = "fun main() { let a = buffer[self.len + index]; let b = buffer[self::OFFSET]; let c = buffer[root::OFFSET]; let d = buffer[super::OFFSET]; }";
    let (module, errors) = parse_module(source);
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("function")
    };
    for (index, stmt) in function
        .body
        .as_ref()
        .expect("body")
        .stmts
        .iter()
        .enumerate()
    {
        let StmtKind::Binding(binding) = &stmt.kind else {
            panic!("binding")
        };
        let ExprKind::BracketSuffix { args, .. } = &binding.value.as_ref().expect("value").kind
        else {
            panic!("bracket suffix")
        };
        let value = args[0].expr.as_ref().expect("value interpretation");
        if index == 0 {
            assert!(matches!(value.kind, ExprKind::Binary { .. }));
        } else {
            assert!(matches!(value.kind, ExprKind::Qualified { .. }));
        }
    }
    let (_, errors) = parse_module("fun invalid(value: self) {} ");
    assert!(
        !errors.is_empty(),
        "bare self is a receiver value, not a type"
    );
}

#[test]
fn preserves_self_qualified_types_in_signatures_and_bodies() {
    let source = "fun identity(value: self::model::Hidden) self::model::Hidden { let local: self::model::Hidden = value; local }";
    let (module, errors) = parse_module(source);
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("function")
    };
    let body = function.body.as_ref().expect("body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("binding")
    };
    for ty in [
        function.params[0].ty.as_ref().expect("parameter type"),
        function.return_type.as_ref().expect("return type"),
        binding.ty.as_ref().expect("binding type"),
    ] {
        let TypeKind::Path { segments } = &ty.kind else {
            panic!("qualified path: {ty:?}")
        };
        assert_eq!(segments.len(), 3);
        assert!(matches!(
            segments[0].kind,
            nia_ast::PathSegmentKind::SelfValue
        ));
        assert_eq!(&source[ty.span.start..ty.span.end], "self::model::Hidden");
    }
}

#[test]
fn parses_unit_and_tuple_types_and_values() {
    let (module, errors) = parse_module(
        r#"
fun values(unit: (), single: (i32,), pair: (i32, bool), grouped: (i32)) () {
    let a = ();
    let b = (1,);
    let c = (1, true);
    let d = (1);
    ()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Tuple { elems }) if elems.is_empty()
    ));
    assert!(matches!(
        function.params[1].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Tuple { elems }) if elems.len() == 1
    ));
    assert!(matches!(
        function.params[2].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Tuple { elems }) if elems.len() == 2
    ));
    assert!(matches!(
        function.params[3].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Path { .. })
    ));
    assert!(matches!(
        function.return_type.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Tuple { elems }) if elems.is_empty()
    ));

    let body = function.body.as_ref().expect("expected body");
    for (index, expected_len) in [0, 1, 2].into_iter().enumerate() {
        let StmtKind::Binding(binding) = &body.stmts[index].kind else {
            panic!("expected binding");
        };
        assert!(matches!(
            binding.value.as_ref().map(|value| &value.kind),
            Some(ExprKind::Tuple(elems)) if elems.len() == expected_len
        ));
    }
    let StmtKind::Binding(grouped) = &body.stmts[3].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        grouped.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::Integer(_))
    ));
    assert!(matches!(
        body.tail.as_ref().map(|value| &value.kind),
        Some(ExprKind::Tuple(elems)) if elems.is_empty()
    ));
}

#[test]
fn parses_tuple_projections_separately_from_named_fields() {
    let (module, errors) = parse_module(
        r#"
struct Pair {
    left: (i32, bool),
}

fun project(pair: Pair) bool {
    let first = (1, true).0;
    pair.left.0.1
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(first) = &body.stmts[0].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        first.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::TupleField { index: 0, .. })
    ));

    let tail = body.tail.as_ref().expect("expected tail");
    let ExprKind::TupleField { lhs, index: 1 } = &tail.kind else {
        panic!("expected outer tuple projection");
    };
    let ExprKind::TupleField { lhs, index: 0 } = &lhs.kind else {
        panic!("expected nested tuple projection");
    };
    assert!(matches!(lhs.kind, ExprKind::Field { .. }));
}

#[test]
fn parses_explicit_capture_closures() {
    let (module, errors) = parse_module(
        r#"
fun make(base: i32) () {
    let offset = 2;
    let add = \[base, offset] value: i32 -> {
        base + offset + value
    };
    let stateless = \value: i32 -> { value };
    ()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[1].kind else {
        panic!("expected closure binding");
    };
    let ExprKind::Closure {
        captures,
        params,
        body: closure_body,
    } = &binding.value.as_ref().expect("expected closure value").kind
    else {
        panic!("expected closure expression");
    };
    assert_eq!(captures.len(), 2);
    assert_eq!(params.len(), 1);
    assert!(matches!(closure_body.kind, ExprKind::Block(_)));

    let StmtKind::Binding(stateless_binding) = &body.stmts[2].kind else {
        panic!("expected stateless closure binding");
    };
    let ExprKind::Closure { captures, .. } = &stateless_binding
        .value
        .as_ref()
        .expect("expected closure value")
        .kind
    else {
        panic!("expected closure expression");
    };
    assert!(captures.is_empty());
}

#[test]
fn parses_closure_parameters_without_type_annotations() {
    let (module, errors) = parse_module(
        r#"
fun main() () {
    let callback = \left, right -> { left + right };
    ()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("expected closure binding");
    };
    let ExprKind::Closure { params, .. } = &binding.value.as_ref().expect("closure").kind else {
        panic!("expected closure");
    };
    assert_eq!(params.len(), 2);
    assert!(params.iter().all(|param| param.ty.is_none()));
}

#[test]
fn parses_closure_capture_modes_and_expression_body() {
    let (module, errors) = parse_module(
        r#"
fun main(x: i32, y: i32, z: i32) () {
    let callback = \[x, &y, &mut z] a, b -> x + y.* + z.* + a + b;
    ()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("expected closure binding");
    };
    let ExprKind::Closure { captures, body, .. } = &binding.value.as_ref().expect("closure").kind
    else {
        panic!("expected closure");
    };
    assert!(matches!(captures[0].value.kind, ExprKind::Ident(_)));
    assert!(matches!(
        captures[1].value.kind,
        ExprKind::Unary {
            op: UnaryOp::RefReadOnly,
            ..
        }
    ));
    assert!(matches!(
        captures[2].value.kind,
        ExprKind::Unary {
            op: UnaryOp::Ref,
            ..
        }
    ));
    assert!(!matches!(body.kind, ExprKind::Block(_)));
}

#[test]
fn parses_consecutive_closures_as_right_nested_expressions() {
    let (module, errors) = parse_module(
        r#"
fun main() () {
    let curried = \x: i32, y: i32 -> \[x, y] z: i32 -> x * y + z;
    ()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("expected closure binding");
    };
    let ExprKind::Closure {
        params: outer_params,
        body: outer_body,
        ..
    } = &binding.value.as_ref().expect("outer closure").kind
    else {
        panic!("expected outer closure");
    };
    assert_eq!(outer_params.len(), 2);
    let ExprKind::Closure {
        captures,
        params: inner_params,
        body: inner_body,
    } = &outer_body.kind
    else {
        panic!("expected the outer body to be the inner closure");
    };
    assert_eq!(captures.len(), 2);
    assert_eq!(inner_params.len(), 1);
    assert!(matches!(inner_body.kind, ExprKind::Binary { .. }));
}

#[test]
fn closure_capture_entries_must_be_names() {
    let (_module, errors) = parse_module(
        r#"
fun main(x: i32) () {
    let callback = \[captured = x] -> captured;
    ()
}
"#,
    );
    assert!(errors.iter().any(|error| {
        error
            .message
            .contains("expected `]` after closure captures")
    }));
}

#[test]
fn rejects_empty_closure_capture_list() {
    let (_module, errors) = parse_module(
        r#"
fun main() () {
    let callback = \[] value -> value;
    ()
}
"#,
    );
    assert!(errors.iter().any(|error| {
        error
            .message
            .contains("empty closure capture list must be omitted")
    }));
}

#[test]
fn rejects_non_identifier_closure_parameters() {
    let (_module, errors) = parse_module(
        r#"
fun main() () {
    let callback = \value: i32, ... -> value;
    ()
}
"#,
    );
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("expected closure parameter name"))
    );
}

#[test]
fn rejects_non_canonical_tuple_projection_fields() {
    for (field, expected) in [
        ("0x1", "tuple field must be a decimal integer"),
        ("1_0", "tuple field must be a decimal integer"),
        ("01", "tuple field must not contain leading zeroes"),
        (
            "99999999999999999999999999999999999999999999999999",
            "tuple field index is too large",
        ),
    ] {
        let source = format!(
            r#"
fun project(pair: (i32, bool)) i32 {{
    pair.{field}
}}
"#
        );
        let (_, errors) = parse_module(&source);
        assert!(
            errors.iter().any(|error| error.message.contains(expected)),
            "missing `{expected}` for `.{field}` in {errors:?}"
        );
    }
}

#[test]
fn reports_malformed_tuple_types_values_and_patterns() {
    for (source, expected) in [
        (
            "fun malformed() () { let value = 1 as (i32, bool u8); }",
            "expected `,` or `)` after type parameter",
        ),
        (
            "fun value() () { let pair = (1, true false); }",
            "expected `)` after tuple",
        ),
        (
            "fun bind() () { let (first, second third) = (1, 2); }",
            "expected binding pattern",
        ),
    ] {
        let (_, errors) = parse_module(source);
        assert!(
            errors.iter().any(|error| error.message.contains(expected)),
            "missing `{expected}` in {errors:?}"
        );
    }
}

#[test]
fn parses_opaque_only_as_a_distinct_type_syntax() {
    let (module, errors) = parse_module(
        r#"
extern fun use_pointer(value: &opaque) &mut opaque;
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Pointer { elem, .. }) if matches!(elem.kind, TypeKind::Opaque)
    ));
    assert!(matches!(
        function.return_type.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Pointer { elem, .. }) if matches!(elem.kind, TypeKind::Opaque)
    ));
}

#[test]
fn qualified_enum_value_before_if_block_is_not_a_struct_literal() {
    let (module, errors) = parse_module(
        r#"
enum Mode {
    Active,
}

fun main(mode: Mode) i32 {
    if mode == Mode::Active {
        1
    } else {
        0
    }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    assert!(matches!(
        body.tail.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::If { .. })
    ));
}

#[test]
fn parses_function_body_statements_and_expressions() {
    let (module, errors) = parse_module(
        r#"
fun main() i32 {
    let mut x = 1 + 2 * 3 << 1;
    defer cleanup();
    if x > 3 {
        x = x + 1;
    }
    for i in 0..3 {
        x += i;
        x >>= 1;
    }
    match x {
        0 => return 1,
        _ => return 0,
    }
    x
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    assert_eq!(body.stmts.len(), 5);
    assert!(matches!(body.stmts[0].kind, StmtKind::Binding(_)));
    assert!(matches!(body.stmts[1].kind, StmtKind::Defer(_)));
    assert!(matches!(body.stmts[2].kind, StmtKind::Expr(_)));
    assert!(matches!(body.stmts[3].kind, StmtKind::ForIn(_)));
    let StmtKind::Expr(expr) = &body.stmts[4].kind else {
        panic!("expected match");
    };
    let ExprKind::Match(matched) = &expr.kind else {
        panic!("expected match expression");
    };
    assert!(matches!(
        &matched.arms[0].body,
        MatchArmBody::Stmt(boxed) if matches!(boxed.as_ref(), Stmt {
            kind: StmtKind::Return(_),
            ..
        })
    ));
    assert!(body.tail.is_some());
}

#[test]
fn parses_structured_types_and_aggregate_literals() {
    let (module, errors) = parse_module(
        r#"
struct Header {
    bytes: [u8; _],
    callback: &fun(i32, ...) (),
}

fun make() Header {
    let mut data: [u8; _] = [0; 8];
    let mut more: [u8; _] = [1, 2, 3];
    let mut header = Header { bytes: data, callback: cb };
    header
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Struct(header) = &module.items[0].kind else {
        panic!("expected struct");
    };
    assert!(matches!(
        header.fields[0].ty.kind,
        TypeKind::Array {
            len: ArrayLen::Infer,
            ..
        }
    ));
    assert!(matches!(
        header.fields[1].ty.kind,
        TypeKind::Pointer { .. } | TypeKind::FunctionPointer { .. }
    ));
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        binding.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::ArrayLiteral { .. })
    ));
    let StmtKind::Binding(more) = &body.stmts[1].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        more.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::ArrayLiteral { .. })
    ));
    let StmtKind::Binding(header) = &body.stmts[2].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        header.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::TypedStructLiteral { .. })
    ));
    let tail = body.tail.as_ref().expect("expected tail");
    assert!(matches!(tail.kind, ExprKind::Ident(_)));
}

#[test]
fn parses_callable_interface_types() {
    let (module, errors) = parse_module(
        r#"
type Callback = Fun(i32, bool) i32;
type CallbackRef = &Fun(i32) i32;
type CallbackMut = &mut Fun(i32) i32;
type UnitCallback = Fun();
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let aliases = module
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::TypeAlias(alias) => alias.ty.as_ref().expect("alias target"),
            _ => panic!("expected type alias"),
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        &aliases[0].kind,
        TypeKind::Callable {
            params,
            return_type: Some(_),
        } if params.len() == 2
    ));
    assert!(matches!(
        &aliases[1].kind,
        TypeKind::Pointer {
            is_readonly: true,
            elem,
        } if matches!(elem.kind, TypeKind::Callable { .. })
    ));
    assert!(matches!(
        &aliases[2].kind,
        TypeKind::Pointer {
            is_readonly: false,
            elem,
        } if matches!(elem.kind, TypeKind::Callable { .. })
    ));
    assert!(matches!(
        &aliases[3].kind,
        TypeKind::Callable {
            params,
            return_type: None,
        } if params.is_empty()
    ));
}

#[test]
fn rejects_variadic_callable_interface_types() {
    let (_, errors) = parse_module("type Callback = Fun(i32, ...);");
    assert!(
        errors.iter().any(|error| error
            .message
            .contains("callable interface types cannot be variadic")),
        "{errors:?}"
    );
}

#[test]
fn parses_casts_builtins_and_nominal_struct_literals() {
    let (module, errors) = parse_module(
        r#"
struct Pair[T] {
    value: T,
}

fun make(ptr: &u8, xs: &[i32; _]) Pair[i32] {
    let mut size = std::builtin::size[Pair[i32]]();
    let mut offset = std::builtin::offset[Pair[i32]]("value");
    let mut addr = ptr as usize;
    let mut first = xs[0];
    let mut value = ptr.*;
    Pair[i32] { value: (addr + size + offset) as i32 }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(size) = &body.stmts[0].kind else {
        panic!("expected binding");
    };
    let Some(ExprKind::Call { callee, args }) = size.value.as_ref().map(|value| &value.kind) else {
        panic!("expected builtin call");
    };
    assert!(args.is_empty());
    assert!(matches!(callee.kind, ExprKind::BracketSuffix { .. }));
    let StmtKind::Binding(offset) = &body.stmts[1].kind else {
        panic!("expected binding");
    };
    let Some(ExprKind::Call { callee, args }) = offset.value.as_ref().map(|value| &value.kind)
    else {
        panic!("expected offset builtin call");
    };
    assert_eq!(args.len(), 1);
    assert!(matches!(callee.kind, ExprKind::BracketSuffix { .. }));
    let StmtKind::Binding(addr) = &body.stmts[2].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        addr.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::Cast { .. })
    ));
    let StmtKind::Binding(first) = &body.stmts[3].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        first.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::BracketSuffix { .. })
    ));
    let StmtKind::Binding(value) = &body.stmts[4].kind else {
        panic!("expected binding");
    };
    assert!(matches!(
        value.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::Unary {
            op: UnaryOp::Deref,
            ..
        })
    ));
    let tail = body.tail.as_ref().expect("expected tail");
    assert!(matches!(tail.kind, ExprKind::TypedStructLiteral { .. }));
}

#[test]
fn parses_nominal_field_shorthand_and_self_construction() {
    let (module, errors) = parse_module(
        r#"
struct Point {
    x: i32,
    y: i32,
}

extend Point {
    fun shifted(self, x: i32) Self {
        Self { x, y: self.y }
    }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Extend(extend) = &module.items[1].kind else {
        panic!("expected extend");
    };
    let body = extend.methods[0]
        .function
        .body
        .as_ref()
        .expect("expected method body");
    let Some(ExprKind::TypedStructLiteral { ty, fields }) =
        body.tail.as_ref().map(|expr| &expr.kind)
    else {
        panic!("expected `Self` struct literal");
    };
    assert!(matches!(ty.kind, TypeKind::SelfType));
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].name, sym("x"));
    assert!(matches!(fields[0].value.kind, ExprKind::Ident(name) if name == sym("x")));
}

#[test]
fn rejects_anonymous_aggregate_expressions() {
    let (_, errors) = parse_module(
        r#"
fun make() () {
    let value = { x: 1 };
    _ = value;
}
"#,
    );
    assert!(!errors.is_empty());
}

#[test]
fn parses_omitted_aggregate_and_member_constructors() {
    let (module, errors) = parse_module(
        r#"
struct Point {
    x: i32,
    y: i32,
}

enum Color {
    Red,
    Data(i32),
    Resize { value: i32 },
}

fun make(point: Point, color: Color) Point {
    let a: Point = .{ x: 1, y: 2 };
    let b: Color = .Red;
    let c: Color = .Data(3);
    let d: Color = .Resize { value: 4 };
    _ = point;
    _ = color;
    _ = b;
    _ = c;
    _ = d;
    a
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[2].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(aggregate) = &body.stmts[0].kind else {
        panic!("expected omitted aggregate binding");
    };
    assert!(matches!(
        aggregate.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::OmittedAggregateLiteral { fields }) if fields.len() == 2
    ));
    let StmtKind::Binding(unit) = &body.stmts[1].kind else {
        panic!("expected omitted unit variant binding");
    };
    assert!(matches!(
        unit.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::OmittedMember { name }) if *name == sym("Red")
    ));
    let StmtKind::Binding(payload) = &body.stmts[2].kind else {
        panic!("expected omitted payload variant binding");
    };
    assert!(matches!(
        payload.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::Call { callee, args })
            if args.len() == 1 && matches!(callee.kind, ExprKind::OmittedMember { name } if name == sym("Data"))
    ));
    let StmtKind::Binding(named) = &body.stmts[3].kind else {
        panic!("expected omitted named payload binding");
    };
    assert!(matches!(
        named.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::QualifiedStructLiteral { target, fields })
            if fields.len() == 1 && matches!(target.kind, ExprKind::OmittedMember { name } if name == sym("Resize"))
    ));
}

#[test]
fn rejects_removed_at_prefixed_builtin_call_syntax() {
    let (_, errors) = parse_module(
        r#"
fun size() usize {
    @size[usize]()
}
"#,
    );
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("expected expression")),
        "{errors:?}"
    );
}

#[test]
fn parses_nominal_and_array_literals() {
    let (module, errors) = parse_module(
        r#"
struct Box[T] {
    value: T,
}

struct Point {
    x: i32,
    y: i32,
}

fun make() i32 {
    let mut p = Point{x: 1, y: 2};
    let mut xs = [1, 2, 3];
    let mut boxes = [Box { value: 1 }];
    let mut matrix = [
        [Box[i32] { value: 1 }, Box[i32] { value: 2 }],
        [Box[i32] { value: 3 }, Box[i32] { value: 4 }],
    ];
    p.x + xs[0]
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[2].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(point) = &body.stmts[0].kind else {
        panic!("expected point binding");
    };
    assert!(matches!(
        point.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::TypedStructLiteral { .. })
    ));
    let StmtKind::Binding(array) = &body.stmts[1].kind else {
        panic!("expected array binding");
    };
    assert!(matches!(
        array.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::ArrayLiteral { .. })
    ));
    let StmtKind::Binding(generic_array) = &body.stmts[2].kind else {
        panic!("expected generic array binding");
    };
    assert!(matches!(
        generic_array.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::ArrayLiteral { .. })
    ));
    let StmtKind::Binding(matrix) = &body.stmts[3].kind else {
        panic!("expected matrix binding");
    };
    assert!(matches!(
        matrix.value.as_ref().map(|value| &value.kind),
        Some(ExprKind::ArrayLiteral { .. })
    ));
}

#[test]
fn parses_slice_types_and_ranges() {
    let (module, errors) = parse_module(
        r#"
fun take(xs: &[i32], ys: &mut [i32]) usize {
    let mut a = &xs[..];
    let mut b = &xs[0..2];
    let mut c = &xs[0..=2];
    let mut d = &xs[1..];
    let mut e = &xs[..3];
    let mut f = &xs[..=4];
    a.len() + b.len() + c.len() + d.len() + e.len() + f.len()
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Slice {
            is_readonly: true,
            ..
        })
    ));
    assert!(matches!(
        function.params[1].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Slice {
            is_readonly: false,
            ..
        })
    ));
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(binding) = &body.stmts[0].kind else {
        panic!("expected binding");
    };
    let Some(ExprKind::Unary { expr, .. }) = binding.value.as_ref().map(|value| &value.kind) else {
        panic!("expected slice borrow");
    };
    assert!(matches!(
        expr.kind,
        ExprKind::Index {
            index: nia_ast::IndexArg::Range(_),
            ..
        }
    ));
}

#[test]
fn parses_slice_pointee_type_and_extend_target() {
    let (module, errors) = parse_module(
        r#"
fun take(xs: [i32]) () {}

extend[T] [T] {
    fun len2(& self) usize {
        self.len()
    }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::SlicePointee { .. })
    ));
    let ItemKind::Extend(extend) = &module.items[1].kind else {
        panic!("expected extend");
    };
    assert!(matches!(extend.target.kind, TypeKind::SlicePointee { .. }));
}

#[test]
fn parses_concrete_slice_pointee_extend_targets() {
    let (module, errors) = parse_module(
        r#"
trait Format {}

extend [char] : Format {}
extend [u8] {
    fun len2(& self) usize {
        self.len()
    }
}
extend [&[char]] {
    fun partCount(&self) usize {
        self.len()
    }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Extend(char_extend) = &module.items[1].kind else {
        panic!("expected char extend");
    };
    assert!(char_extend.generics.is_empty());
    assert!(matches!(
        char_extend.target.kind,
        TypeKind::SlicePointee { .. }
    ));
    let ItemKind::Extend(byte_extend) = &module.items[2].kind else {
        panic!("expected byte extend");
    };
    assert!(byte_extend.generics.is_empty());
    assert!(matches!(
        byte_extend.target.kind,
        TypeKind::SlicePointee { .. }
    ));
    let ItemKind::Extend(text_parts_extend) = &module.items[3].kind else {
        panic!("expected extend");
    };
    assert!(text_parts_extend.generics.is_empty());
    assert!(matches!(
        &text_parts_extend.target.kind,
        TypeKind::SlicePointee { elem }
            if matches!(
                &elem.kind,
                TypeKind::Slice {
                    is_readonly: true,
                    ..
                }
            )
    ));
}

#[test]
fn parses_bit_not_unary_operator() {
    let (module, errors) = parse_module(
        r#"
fun main(x: u32) u32 {
    ~x
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    assert!(matches!(
        body.tail.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::Unary {
            op: UnaryOp::BitNot,
            ..
        })
    ));
}

#[test]
fn parses_nested_reference_slice_types() {
    let (module, errors) = parse_module(
        r#"
fun take(xs: &&[u8]) {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let Some(ty) = function.params[0].ty.as_ref() else {
        panic!("expected parameter type");
    };
    let TypeKind::Pointer { elem, .. } = &ty.kind else {
        panic!("expected outer pointer");
    };
    assert!(matches!(elem.kind, TypeKind::Slice { .. }));
}

#[test]
fn distinguishes_slice_and_array_pointer_types() {
    let (module, errors) = parse_module(
        r#"
fun take(slice: &[u8], array: &[u8; 3], inferred: &mut [u8; _]) {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Slice {
            is_readonly: true,
            ..
        })
    ));
    let Some(TypeKind::Pointer {
        is_readonly: true,
        elem,
    }) = function.params[1].ty.as_ref().map(|ty| &ty.kind)
    else {
        panic!("expected readonly array pointer");
    };
    assert!(matches!(
        elem.kind,
        TypeKind::Array {
            len: ArrayLen::Expr(_),
            ..
        }
    ));
    let Some(TypeKind::Pointer {
        is_readonly: false,
        elem,
    }) = function.params[2].ty.as_ref().map(|ty| &ty.kind)
    else {
        panic!("expected writable inferred-array pointer");
    };
    assert!(matches!(
        elem.kind,
        TypeKind::Array {
            len: ArrayLen::Infer,
            ..
        }
    ));
}

#[test]
fn does_not_parse_removed_length_first_syntax_as_an_array_type() {
    let (module, _) = parse_module(
        r#"
fun take(values: [3]i32) () {}
"#,
    );
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(
        matches!(
            function.params[0].ty.as_ref().map(|ty| &ty.kind),
            Some(TypeKind::Error)
        ),
        "length-first syntax must not enter the array type AST"
    );
}

#[test]
fn parses_volatile_pointer_types() {
    let (module, errors) = parse_module(
        r#"
fun use_regs(read: ^u32, write: ^mut u32, maybe: ?^mut i32) {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.params[0].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::VolatilePointer {
            is_readonly: true,
            ..
        })
    ));
    assert!(matches!(
        function.params[1].ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::VolatilePointer {
            is_readonly: false,
            ..
        })
    ));
    let Some(TypeKind::Optional { elem }) = function.params[2].ty.as_ref().map(|ty| &ty.kind)
    else {
        panic!("expected optional volatile pointer");
    };
    assert!(matches!(
        elem.kind,
        TypeKind::VolatilePointer {
            is_readonly: false,
            ..
        }
    ));
}

#[test]
fn parses_optional_and_error_union_syntax() {
    let (module, errors) = parse_module(
        r#"
fun maybe(x: bool, err: i32) i32!i32 {
    let mut a: ?i32 = ?10i32;
    let mut b: i32!i32 = !20i32;
    let mut c: i32!i32 = err!;
    if not x {
        return err!;
    }
    b.?
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    assert!(matches!(
        function.return_type.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::ErrorUnion { .. })
    ));
    let body = function.body.as_ref().expect("expected body");
    let StmtKind::Binding(optional) = &body.stmts[0].kind else {
        panic!("expected optional binding");
    };
    assert!(matches!(
        optional.ty.as_ref().map(|ty| &ty.kind),
        Some(TypeKind::Optional { .. })
    ));
    assert!(matches!(
        optional.value.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::OptionalSome { .. })
    ));
    let StmtKind::Binding(ok) = &body.stmts[1].kind else {
        panic!("expected error success binding");
    };
    assert!(matches!(
        ok.value.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::ErrorOk { .. })
    ));
    let StmtKind::Binding(err_binding) = &body.stmts[2].kind else {
        panic!("expected error value binding");
    };
    assert!(matches!(
        err_binding.value.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::ErrorErr { .. })
    ));
    let StmtKind::Expr(if_expr) = &body.stmts[3].kind else {
        panic!("expected if statement");
    };
    let ExprKind::If { cond, .. } = &if_expr.kind else {
        panic!("expected if");
    };
    assert!(matches!(
        cond.kind,
        ExprKind::Unary {
            op: UnaryOp::Not,
            ..
        }
    ));
    assert!(matches!(
        body.tail.as_ref().map(|expr| &expr.kind),
        Some(ExprKind::Try { .. })
    ));
}

#[test]
fn parses_optional_error_union_as_error_union_with_optional_error_type() {
    let (module, errors) = parse_module(
        r#"
fun read() ?Error!i32 {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let Some(return_type) = function.return_type.as_ref() else {
        panic!("expected return type");
    };
    let TypeKind::ErrorUnion { error, .. } = &return_type.kind else {
        panic!("expected outer error union");
    };
    assert!(matches!(error.kind, TypeKind::Optional { .. }));
}

#[test]
fn parses_error_union_optional_as_error_union_of_optional() {
    let (module, errors) = parse_module(
        r#"
fun read() Error!?i32 {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let Some(return_type) = function.return_type.as_ref() else {
        panic!("expected return type");
    };
    let TypeKind::ErrorUnion { value, .. } = &return_type.kind else {
        panic!("expected outer error union");
    };
    assert!(matches!(value.kind, TypeKind::Optional { .. }));
}

#[test]
fn parenthesized_types_override_optional_error_union_precedence() {
    let (module, errors) = parse_module(
        r#"
fun optional_error() (?Error)!i32 {}
fun optional_value() Error!(?i32) {}
fun optional_of_error() ?(Error!i32) {}
fun nested_optional_of_error() ??(Error!i32) {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");

    let ItemKind::Function(optional_error) = &module.items[0].kind else {
        panic!("expected function");
    };
    let return_type = optional_error
        .return_type
        .as_ref()
        .expect("expected return type");
    let TypeKind::ErrorUnion { error, .. } = &return_type.kind else {
        panic!("expected outer error union");
    };
    assert!(matches!(error.kind, TypeKind::Optional { .. }));

    let ItemKind::Function(optional_value) = &module.items[1].kind else {
        panic!("expected function");
    };
    let return_type = optional_value
        .return_type
        .as_ref()
        .expect("expected return type");
    let TypeKind::ErrorUnion { value, .. } = &return_type.kind else {
        panic!("expected outer error union");
    };
    assert!(matches!(value.kind, TypeKind::Optional { .. }));

    let ItemKind::Function(optional_of_error) = &module.items[2].kind else {
        panic!("expected function");
    };
    let return_type = optional_of_error
        .return_type
        .as_ref()
        .expect("expected return type");
    let TypeKind::Optional { elem } = &return_type.kind else {
        panic!("expected outer optional");
    };
    assert!(matches!(elem.kind, TypeKind::ErrorUnion { .. }));

    let ItemKind::Function(nested_optional_of_error) = &module.items[3].kind else {
        panic!("expected function");
    };
    let return_type = nested_optional_of_error
        .return_type
        .as_ref()
        .expect("expected return type");
    let TypeKind::Optional { elem } = &return_type.kind else {
        panic!("expected outer optional");
    };
    let TypeKind::Optional { elem } = &elem.kind else {
        panic!("expected nested optional");
    };
    assert!(matches!(elem.kind, TypeKind::ErrorUnion { .. }));
}

#[test]
fn parses_optional_and_error_union_if_patterns() {
    let (module, errors) = parse_module(
        r#"
fun optional(value: ?i32) i32 {
    if value is ?x {
        x
    } else {
        0
    }
}

fun error_union(value: i32!i32) i32 {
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
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let body = function.body.as_ref().expect("expected body");
    let Some(tail) = &body.tail else {
        panic!("expected tail");
    };
    let ExprKind::IfPattern(if_pattern) = &tail.kind else {
        panic!("expected if pattern");
    };
    assert!(matches!(
        &if_pattern.pattern.kind,
        PatternKind::OptionalSome(inner)
            if matches!(&inner.kind, PatternKind::Bind { name, .. } if *name == sym("x"))
    ));
    assert!(if_pattern.else_branch.is_some());
}

#[test]
fn parses_extern_function_pointer_type_as_a_type_annotation() {
    let (module, errors) = parse_module("struct Header { callback: &extern fun(i32) () }");
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Struct(header) = &module.items[0].kind else {
        panic!("expected struct");
    };
    assert!(matches!(
        &header.fields[0].ty.kind,
        TypeKind::FunctionPointer {
            is_extern: true,
            is_variadic: false,
            ..
        }
    ));
}

#[test]
fn accepts_unnamed_function_and_closure_parameters() {
    let (module, errors) = parse_module(
        r#"
fun ignore(_: i32, kept: u8, _: bool) u8 {
    let pick = \a, _ -> a;
    let typed = \_: i32, b: i32 -> b;
    kept
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let ItemKind::Function(function) = &module.items[0].kind else {
        panic!("expected function");
    };
    let names: Vec<_> = function.params.iter().map(|param| param.name).collect();
    assert_eq!(names, [None, Some(sym("kept")), None]);
    assert!(function.params.iter().all(|param| param.ty.is_some()));
    let statements = &function.body.as_ref().expect("body").stmts;
    for (statement, expected) in statements
        .iter()
        .zip([[Some(sym("a")), None], [None, Some(sym("b"))]])
    {
        let StmtKind::Binding(binding) = &statement.kind else {
            panic!("expected a binding");
        };
        let Some(value) = &binding.value else {
            panic!("expected a binding with a value");
        };
        let ExprKind::Closure { params, .. } = &value.kind else {
            panic!("expected a closure");
        };
        let names: Vec<_> = params.iter().map(|param| param.name).collect();
        assert_eq!(names, expected);
    }
}
