// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{AlternateKind, GreenElement, GreenNode, SyntaxKind, parse};

#[test]
fn declaration_documentation_uses_adjacent_full_line_comment_tokens() {
    for (source, expected) in [
        (
            "/// First line\r\n///\r\n///     code\r\n@[debug]\r\npub fun f() () {}",
            Some("First line\n\n    code"),
        ),
        ("/// Separate paragraph\n\n@[debug] fun f() () {}", None),
        ("//// A divider\n@[debug] fun f() () {}", None),
        (
            "fun earlier() () {} /// Trailing\n@[debug] fun f() () {}",
            None,
        ),
        (
            "/// Unrelated\n// Ordinary comment\n@[debug] fun f() () {}",
            None,
        ),
    ] {
        let tree = parse(source, None).unwrap().tree;
        let start = source.find("@[debug]").unwrap();
        assert_eq!(
            tree.leading_documentation(start).as_deref(),
            expected,
            "{source}"
        );
    }
}

#[test]
fn token_collection_handles_deep_expression_trees_iteratively() {
    let source = format!(
        "fun f(a: i32) i32 {{ {} }}",
        std::iter::repeat_n("a", 900)
            .collect::<Vec<_>>()
            .join(" + ")
    );
    let parse = parse(&source, None).expect("deep expression should parse");
    let tokens = parse.tree.tokens();

    assert_eq!(
        tokens
            .iter()
            .filter(|token| token.text.as_ref() == "a")
            .count(),
        901
    );
    assert_eq!(
        tokens.last().map(|token| token.kind.clone()),
        Some(nia_lexer::TokenKind::Eof)
    );
}

#[test]
fn excessively_deep_syntax_tree_returns_a_parse_error() {
    let source = format!(
        "fun f(a: i32) i32 {{ {} }}",
        std::iter::repeat_n("a", 10_000)
            .collect::<Vec<_>>()
            .join(" + ")
    );
    let parse = parse(&source, None).expect("deep source should produce a recoverable parse");

    assert!(
        parse
            .errors
            .iter()
            .any(|error| { error.message.contains("syntax-tree depth limit") })
    );
}

#[test]
fn linear_bracket_nesting_in_all_observed_shapes() {
    // These forms used to reparse the same suffix at every nesting level.
    // Keep the nesting substantial so ordinary test runs catch regressions.
    let nested_array = format!("{}1{}", "[".repeat(32), "]".repeat(32));
    let expression = format!("fun sample() () {{ {nested_array}; }}");
    let parsed = parse(&expression, None).expect("nested array literal parses");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_slice = format!("{}i32{}", "[".repeat(32), "]".repeat(32));
    let ty = format!("&{nested_slice}");
    let source = format!("type Nested = {ty};");
    let parsed = parse(&source, None).expect("nested slice type parses");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_array_type = format!("{}i32; 1{}", "[".repeat(24), "]".repeat(24));
    let source = format!("type Nested = {nested_array_type};");
    let parsed = parse(&source, None).expect("nested array type parses");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let unclosed_calls = format!("fun sample() () {{ {}", "f(".repeat(32));
    let parsed = parse(&unclosed_calls, None).expect("incomplete call chain recovers");
    assert!(!parsed.errors.is_empty());

    let nested_references = format!("{}i32", "&".repeat(32));
    let source = format!("type Nested = {nested_references};");
    let parsed = parse(&source, None).expect("nested pointer types parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_slices = format!("{}i32{}", "&[".repeat(24), "]".repeat(24));
    let source = format!("type Nested = {nested_slices};");
    let parsed = parse(&source, None).expect("nested slice references parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let incomplete_slices = format!("type Nested = {}i32", "&[".repeat(24));
    let parsed = parse(&incomplete_slices, None).expect("incomplete nested slices recover");
    assert!(!parsed.errors.is_empty());

    let invalid_nested_slices = format!("type Nested = {}i32;{};", "&[".repeat(32), "]".repeat(32));
    let parsed = parse(&invalid_nested_slices, None)
        .expect("invalid element types in nested slices recover");
    assert!(!parsed.errors.is_empty());

    let invalid_nested_projections = format!(
        "type Nested = {}T{};",
        "[".repeat(32),
        "]::Assoc".repeat(32)
    );
    let parsed = parse(&invalid_nested_projections, None)
        .expect("non-projection bracket types recover without repeated parsing");
    assert!(!parsed.errors.is_empty());

    let nested_type_targets = (0..24).fold("T".to_owned(), |inner, _| format!("[{inner}]::make()"));
    let nested_type_targets = format!("fun sample() () {{ {nested_type_targets}; }}");
    let parsed = parse(&nested_type_targets, None).expect("nested type targets parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_calls = format!(
        "fun sample() () {{ {}0{}; }}",
        "f(".repeat(24),
        ")".repeat(24)
    );
    let parsed = parse(&nested_calls, None).expect("nested calls parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_assign_calls = format!("fun sample(x: i32) i32 {{ {}1; 0 }}", "f(x = ".repeat(24));
    let parsed = parse(&nested_assign_calls, None).expect("nested assignment-in-calls parse");
    assert!(!parsed.errors.is_empty()); // x = inside a call arg is a parse error

    let unclosed_calls_with_semicolon = format!("fun sample() () {{ {} ; }}", "f(".repeat(24));
    let parsed = parse(&unclosed_calls_with_semicolon, None)
        .expect("incomplete calls before a statement stop recover");
    assert!(!parsed.errors.is_empty());

    let nested_slice_ranges = (0..24).fold("0".to_owned(), |inner, _| format!("a[{inner}..2]"));
    let nested_slice_ranges =
        format!("fun sample(a: &[i32]) () {{ let _ = {nested_slice_ranges}; }}");
    let parsed = parse(&nested_slice_ranges, None).expect("nested slice ranges parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let nested_assignment_calls = format!(
        "fun sample(value: i32) i32 {{ value = {} ; 0 }}",
        "f(".repeat(24)
    );
    let parsed = parse(&nested_assignment_calls, None)
        .expect("nested calls in an incomplete assignment recover");
    assert!(!parsed.errors.is_empty());
}

#[test]
fn qualified_projection_targets_remain_recognized_after_bracket_lookahead() {
    for source in [
        "type Projected = [Self as Iterator]::Item;",
        "fun sample[T]() () { [T]::make(); }",
        "type ProjectedPointer[T, U] = &[T as U]::Item;",
        "type PointerToArray[T] = &[T; 2];",
        "type SliceOfPointers[T] = &[&T];",
    ] {
        let parsed = parse(source, None).expect("qualified projection parses");
        assert!(parsed.errors.is_empty(), "{source}: {:?}", parsed.errors);
    }
}

#[test]
fn runtime_integer_value_edits_exclude_const_and_type_changes() {
    for (template, old, new, expected) in [
        ("fun f() i32 { VALUE }", "2", "3", true),
        ("fun f() i32 { VALUE }", "12", "123", true),
        ("fun f() u8 { return (VALUE); }", "0xffu8", "1u8", true),
        ("fun f() u8 { VALUE }", "254", "256", false),
        ("fun f() u8 { VALUE }", "2", "3u32", false),
        ("const fun f() i32 { VALUE }", "2", "3", false),
        ("fun f() i32 { useValue(VALUE) }", "2", "3", false),
        ("fun f() () { v.push(a, VALUE).?; }", "30", "31", true),
        ("fun f() () { v.push(VALUE); }", "64u8", "67u8", true),
        ("fun f() () { v.push(VALUE); }", "127", "128", false),
        ("fun f() () { v.push(VALUE); }", "30u8", "30u16", false),
        ("fun f() () { v.push(VALUE); }", "30", "f()", false),
        ("fun f() () { v.push([x; VALUE]); }", "30", "31", false),
        ("fun f() () { const x = v.push(VALUE); }", "30", "31", false),
        (
            "fun f() () { const x = F[v.push(VALUE)]; }",
            "30",
            "31",
            false,
        ),
        ("const fun f() () { v.push(VALUE); }", "30", "31", false),
        ("fun f() i32 { const x = VALUE; x }", "2", "3", false),
        ("fun f() [i32; VALUE] { [] }", "2", "3", false),
        ("fun f() i32 { VALUE }", "foo()", "3", false),
        ("fun f() i32 { VALUE }", "2", ")", false),
        (
            "using root::VALUE; fun f() i32 { 2 }",
            "api",
            "api::Point",
            false,
        ),
    ] {
        let old = template.replace("VALUE", old);
        let new = template.replace("VALUE", new);
        let edit = crate::TextEdit::between(&old, &new);
        let old = parse(&old, None).unwrap();
        let new = parse(&new, None).unwrap();
        assert_eq!(
            old.changes_runtime_integer_value(&new, &edit),
            expected,
            "{template}"
        );
    }
}

#[test]
fn provider_interface_ignores_only_non_const_function_bodies() {
    let parse = |source| parse(source, None).unwrap();
    let original = parse("using std::io;\npub fun read(value: i32) i32 { value + 1 }\n");
    for edited in [
        "using std::io;\npub fun read(value: i32) i32 { value + 2 }\n",
        "using std::io;\npub fun read(value: i32) i32 { value + helper() }\n",
    ] {
        assert!(
            original.same_provider_interface(&parse(edited), false),
            "{edited}"
        );
    }
    for edited in [
        "using std::mem;\npub fun read(value: i32) i32 { value + 1 }\n",
        "using std::io;\npub fun read(value: i64) i32 { value + 1 }\n",
        "using std::io;\nconst fun read(value: i32) i32 { value + 2 }\n",
        "using std::io;\nconst fun read(value: i32) i32 { value + 1 }\n",
    ] {
        assert!(
            !original.same_provider_interface(&parse(edited), false),
            "{edited}"
        );
    }
}

#[test]
fn provider_interface_recovery_is_confined_to_runtime_function_bodies() {
    let original = parse("fun read(value: i32) i32 { value + 1 }", None).unwrap();
    let incomplete = parse("fun read(value: i32) i32 { value. }", None).unwrap();
    assert!(!incomplete.errors.is_empty());
    assert!(!original.same_provider_interface(&incomplete, false));
    assert!(original.same_provider_interface(&incomplete, true));
    assert!(incomplete.same_provider_interface(&original, true));
    for edited in [
        "fun read(value: ) i32 { value + 1 }",
        "fun read(value: i32) i32 { value.",
        "const fun read(value: i32) i32 { value. }",
    ] {
        let edited = parse(edited, None).unwrap();
        assert!(!original.same_provider_interface(&edited, true));
    }
}

#[test]
fn provider_demand_syntax_ignores_runtime_literal_values_only() {
    let parse = |source| parse(source, None).unwrap();
    let original = parse(
        r#"@[if os == "linux"]
pub fun read() i32 { 1 }
"#,
    );
    assert!(original.same_provider_demand_syntax(&parse(
        r#"@[if os == "linux"]
pub fun read() i32 { 2 }
"#
    )));
    assert!(!original.same_provider_demand_syntax(&parse(
        r#"@[if os == "linux"]
pub fun read() i32 { helper() }
"#
    )));
    assert!(!original.same_provider_demand_syntax(&parse(
        r#"@[if os == "windows"]
pub fun read() i32 { 1 }
"#
    )));
    assert!(!original.same_provider_demand_syntax(&parse(
        r#"@[if os == "linux"]
const fun read() i32 { 2 }
"#
    )));
}

#[test]
fn delimiter_limit_matches_across_edits_and_recovers() {
    let expression = |levels| format!("{}1{}", "(".repeat(levels), ")".repeat(levels));
    let source = |expr| format!("fun sample() i32 {{ {expr} }}");
    // The function body contributes one delimiter.
    let at_limit = source(expression(crate::MAX_DELIMITER_DEPTH - 1));
    let valid = parse(&at_limit, None).unwrap();
    assert!(valid.errors.is_empty());

    let over_limit = source(expression(crate::MAX_DELIMITER_DEPTH));
    let invalid = parse(&over_limit, None).unwrap();
    assert_eq!(invalid.errors.len(), 1);
    let error = &invalid.errors[0];
    assert_eq!(error.span.end, over_limit.find('1').unwrap());
    assert!(error.message.contains("nesting limit"));
    assert_eq!(invalid.tree.full_text(), over_limit);
    assert_eq!(
        valid
            .reparse(&crate::TextEdit::between(&at_limit, &over_limit), None)
            .unwrap(),
        invalid,
    );
    assert_eq!(
        invalid
            .reparse(&crate::TextEdit::between(&over_limit, &at_limit), None)
            .unwrap(),
        valid,
    );
}

#[test]
fn incremental_expression_growth_enforces_tree_depth_and_recovers() {
    let source = "fun sample() i32 { 1 }";
    let parsed = parse(source, None).unwrap();
    let deep_expression = vec!["1"; 2_000].join(" + ");
    let deep_source = format!("fun sample() i32 {{ {deep_expression} }}");
    let deep = parsed
        .reparse(&crate::TextEdit::between(source, &deep_source), None)
        .unwrap();

    assert!(
        deep.errors
            .iter()
            .any(|error| { error.message.contains("syntax-tree depth limit") })
    );
    assert_eq!(deep.tree.full_text(), deep_source);

    let recovered = deep
        .reparse(&crate::TextEdit::between(&deep_source, source), None)
        .unwrap();
    assert!(recovered.errors.is_empty(), "{:?}", recovered.errors);
    assert_eq!(recovered, parsed);
}

#[test]
fn deeply_recursive_expression_grammar_grows_the_parser_stack() {
    let binary = format!("fun sample() i32 {{ {} }}", vec!["1"; 900].join(" + "));
    let parsed = parse(&binary, None).unwrap();
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let unary = format!("fun sample() i32 {{ {}1 }}", "-".repeat(1_000));
    let parsed = parse(&unary, None).unwrap();
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    for expression in [
        vec!["1"; 2_000].join(" + "),
        format!("{}1", "-".repeat(1_500)),
    ] {
        let source = format!("fun sample() i32 {{ {expression} }}");
        let parsed = parse(&source, None).unwrap();
        assert!(
            parsed
                .errors
                .iter()
                .any(|error| error.message.contains("syntax-tree depth limit")),
            "deep expression must be rejected before recursive compiler passes"
        );
        assert_eq!(parsed.tree.full_text(), source);
    }
}

#[test]
fn incomplete_nested_index_candidates_preserve_recovery_without_reparsing_exponentially() {
    for depth in [7, 9, 24] {
        let expression = format!("{}value", "array[".repeat(depth));
        let source = format!("fun sample() i32 {{ let result = {expression}; 0 }}");
        let parsed = parse(&source, None).unwrap();
        assert!(!parsed.errors.is_empty(), "depth {depth}");
        assert_eq!(parsed.tree.full_text(), source, "depth {depth}");
    }
}

fn kinds(node: &GreenNode, output: &mut Vec<SyntaxKind>) {
    output.push(node.kind().clone());
    for child in node.child_nodes() {
        kinds(child, output);
    }
}

fn assert_source_coverage(node: &GreenNode, source: &str) {
    for child in node.children() {
        let span = match child {
            GreenElement::Node(child) => {
                assert_source_coverage(child, source);
                child.span()
            }
            GreenElement::Token(token) => {
                assert_eq!(
                    source.get(token.span().start..token.span().end),
                    Some(token.text())
                );
                token.span()
            }
        };
        assert!(node.span().start <= span.start && span.end <= node.span().end);
    }
}

#[test]
fn speculative_type_snapshots_keep_nested_const_alternates() {
    for argument in [
        "Buffer[COUNT]",
        "Wrap[Buffer[COUNT]]",
        "(Buffer[COUNT], &Wrap[Buffer[OTHER]])",
    ] {
        let source = format!("fun inspect() () {{ consume[{argument}](); }}");
        let parsed = parse(&source, None).expect("grammar");
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        for name in ["COUNT", "OTHER"] {
            for (start, _) in source.match_indices(name) {
                let span = nia_span::Span::new(start, start + name.len());
                let alternate = parsed
                    .alternate(AlternateKind::ConstArg, span)
                    .expect("nested const interpretation must survive the outer rewind");
                assert_source_coverage(alternate, &source);
            }
        }
    }
}

#[test]
fn nested_ranges_keep_type_readings_when_followed_by_a_call() {
    let source = "fun sample() () { consume[Buffer[START..END]](); }";
    let parsed = parse(source, None).expect("nested generic range parses");
    assert!(
        parsed
            .alternates
            .iter()
            .any(|alternate| alternate.kind == AlternateKind::BracketType),
        "the call context must retain its type-argument reading"
    );
}

// `bool`, `never`, and `opaque` are keywords that only a type can contain.
// An expression reading of a bracket argument that holds one fails, and its
// recovery must not displace the type reading that covers the argument.
#[test]
fn bracket_arguments_with_type_only_keywords_are_types() {
    for argument in [
        "bool",
        "[bool]",
        "[bool; 10]",
        "(bool, i32)",
        "&[bool]",
        "[[bool; 2]; 3]",
        "[never; 0]",
        "[&opaque; 2]",
        "&[opaque]",
    ] {
        let source = format!("fun sample() () {{ consume[{argument}](); }}");
        let parsed = parse(&source, None).expect("generic call parses");
        assert!(parsed.errors.is_empty(), "{argument}: {:?}", parsed.errors);
        assert_eq!(parsed.tree.full_text(), source);
    }
}

#[test]
fn complete_grammar_retains_nested_productions_and_semantic_alternates() {
    let source = "type Stored = Box[N];\nfun f[T](x: T) T { let y = call[T](x); match y { ?v => v, null => x, } }";
    let parsed = parse(source, None).expect("valid grammar tree");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    let mut actual = Vec::new();
    kinds(parsed.tree.green_root(), &mut actual);
    for expected in [
        SyntaxKind::TypeAliasDecl,
        SyntaxKind::TypeOrConstArg,
        SyntaxKind::FunctionDecl,
        SyntaxKind::GenericParamList,
        SyntaxKind::Param,
        SyntaxKind::Block,
        SyntaxKind::LetStmt,
        SyntaxKind::CallExpr,
        SyntaxKind::BracketArg,
        SyntaxKind::MatchExpr,
        SyntaxKind::OptionalPattern,
        SyntaxKind::NullPattern,
    ] {
        assert!(actual.contains(&expected), "missing {expected:?}");
    }
    assert!(
        parsed
            .alternates
            .iter()
            .any(|alternate| alternate.kind == AlternateKind::ConstArg)
    );
    assert!(
        parsed
            .alternates
            .iter()
            .any(|alternate| alternate.kind == AlternateKind::BracketType)
    );
    assert_eq!(parsed.tree.full_text(), source);
    assert_source_coverage(parsed.tree.green_root(), source);
}

#[test]
fn recovery_regions_are_lossless_and_preserve_later_declarations() {
    for source in [
        "module module retained;",
        "fun broken(value) {}\nmodule retained;",
        "fun broken[T(value: T) T;\nmodule retained;",
        "struct Broken { value: , next: i32 }\nmodule retained;",
        "fun broken() { call(, value); later(); }\nmodule retained;",
        "fun broken() { let = value; later(); }\nmodule retained;",
        "@[if ] fun broken() {}\nmodule retained;",
    ] {
        let parsed = parse(source, None).expect("recovered grammar tree");
        assert!(!parsed.errors.is_empty(), "{source}");
        assert_eq!(parsed.tree.full_text(), source);
        assert_source_coverage(parsed.tree.green_root(), source);
        let mut actual = Vec::new();
        kinds(parsed.tree.green_root(), &mut actual);
        assert!(
            actual.contains(&SyntaxKind::Error) || actual.contains(&SyntaxKind::Missing),
            "{source}"
        );
        let last = parsed
            .tree
            .green_root()
            .child_nodes()
            .last()
            .expect("retained item");
        assert!(last.child(&SyntaxKind::ModuleDecl).is_some(), "{source}");
    }
}

#[test]
fn parenthesized_block_like_expressions_continue_across_line_breaks() {
    // A bare `if` ends its statement at a line break, but in parentheses it is
    // an operand, so the binary expression continues on the next line.
    let source = "fun sample(a: bool) i32 {\n    let x = (if a { 1 } else { 0 })\n        + (match a { true => 1, false => 0 })\n        + 2;\n    x\n}\n";
    let parsed = parse(source, None).expect("parenthesized operands parse");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);

    let statement = "fun sample(a: bool) i32 {\n    if a { 1 } else { 0 }\n    - 1\n}\n";
    let parsed = parse(statement, None).expect("statement-level if parses");
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
}
