// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;
use nia_imports::{ModuleMap, SourcePath};

#[test]
fn restricted_export_diagnostics_cover_values_types_namespaces_and_selectors() {
    let root = temp_dir("restricted_export_diagnostics");
    write(
        &root.join("root.nia"),
        "pub module facade; pub module source; pub module relay;",
    );
    write(
        &root.join("source.nia"),
        "pub fun answer() i32 { 42 } pub struct Number {} pub enum Choice { Yes } pub module sub;",
    );
    write(&root.join("source/sub.nia"), "pub fun answer() i32 { 42 }");
    write(
        &root.join("facade.nia"),
        "pub(root) using root::source::{answer as value, Number, Choice, sub as Scoped};",
    );
    // A public directive preserves the earlier restriction; it does not reject
    // the declaration or silently drop the selected name.
    write(
        &root.join("relay.nia"),
        "pub using root::facade::{value, Number, Choice, Scoped};",
    );
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("root.nia").to_string_lossy()),
    )
    .unwrap();
    let external = root.join("external.nia");
    for source in [
        "using dep::relay; fun main() i32 { relay::value() }",
        "using dep::relay; fun main(x: relay::Number) i32 { _ = x; 0 }",
        "using dep::relay; fun main() i32 { _ = relay::Choice::Yes; 0 }",
        "using dep::relay; fun main() i32 { relay::Scoped::answer() }",
        "using dep::relay::value; fun main() i32 { value() }",
        "using dep::relay::{Number, Scoped}; fun main() i32 { 0 }",
        "using dep::relay::Scoped::answer; fun main() i32 { answer() }",
        "using dep::relay; fun main() i32 { using relay::value; value() }",
    ] {
        write(&external, source);
        let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
        let errors = program
            .diagnostics
            .iter()
            .filter(|d| d.diagnostic.severity() == nia_diagnostic::Severity::Error)
            .collect::<Vec<_>>();
        assert!(!errors.is_empty(), "{source}");
        for error in errors {
            if error.diagnostic.cause.is_some() {
                assert!(
                    error
                        .diagnostic
                        .summary
                        .contains("export path restricts access"),
                    "{source}: {error:?}"
                );
                continue;
            }
            assert!(
                error
                    .diagnostic
                    .summary
                    .contains("is restricted by its export path"),
                "{source}: {error:?}"
            );
            assert!(
                error
                    .diagnostic
                    .notes
                    .iter()
                    .any(|note| note.contains("pub(root)")),
                "{source}: {error:?}"
            );
            assert!(
                error.path.as_str().ends_with("external.nia"),
                "re-export declarations must remain valid: {error:?}"
            );
        }
    }
}

#[test]
fn restricted_reexport_facades_work_inside_the_package_without_leaking() {
    let root = temp_dir("restricted_reexport_facades");
    write(
        &root.join("main.nia"),
        "pub module api; module values; module client; using root::client; fun main() i32 { client::run() }",
    );
    write(
        &root.join("values.nia"),
        "pub(root) struct Number { value: i32 } pub(root) const answer: i32 = 42; pub(root) enum Choice { Yes, No } pub(root) fun make() Number { .{ value: answer } }",
    );
    write(
        &root.join("api.nia"),
        "pub(root) using root::values::{Number, answer, Choice, make};",
    );
    write(
        &root.join("client.nia"),
        "using root::api; using api::{Number, make}; using api::Choice::Yes; pub fun run() i32 { let value: Number = make(); _ = Yes; value.value + api::answer }",
    );
    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);

    let external = root.join("external.nia");
    write(
        &external,
        "using dep::api::{Number, answer, Choice, make}; fun main() i32 { answer }",
    );
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("main.nia").to_string_lossy()),
    )
    .unwrap();
    let program = check_program_with_map(external.to_string_lossy().into_owned(), map);
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error)
    );
}

#[test]
fn facade_public_items_and_providers_do_not_publish_private_namespaces() {
    let root = temp_dir("facade_private_implementation");
    write(
        &root.join("root.nia"),
        r#"
pub module api;
module types;
module methods;
"#,
    );
    write(&root.join("types.nia"), "pub struct Number { value: i32 }");
    write(
        &root.join("methods.nia"),
        r#"
using root::types::Number;
extend Number { pub fun answer(&self) i32 { self.value } }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
using root::{types, methods};
pub using types::Number;
pub using methods;
"#,
    );
    let external = root.join("external.nia");
    write(
        &external,
        "using dep::api; fun main(value: api::Number) i32 { value.answer() }",
    );
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("root.nia").to_string_lossy()),
    )
    .unwrap();
    let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
    assert_no_error_diagnostics(&program.diagnostics);

    write(&external, "using dep::api::methods; fun main() i32 { 0 }");
    let program = check_program_with_map(external.to_string_lossy().into_owned(), map);
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error)
    );
}

#[test]
fn restricted_provider_publication_stays_within_its_scope() {
    let root = temp_dir("restricted_provider_publication");
    write(
        &root.join("root.nia"),
        r#"
pub module api;
pub module relay;
module types;
module methods;
module client;
using root::client;
fun main() i32 { client::run() }
"#,
    );
    write(&root.join("types.nia"), "pub struct Number { value: i32 }");
    write(
        &root.join("methods.nia"),
        r#"
using root::types::Number;
extend Number { pub fun answer(&self) i32 { self.value } }
"#,
    );
    write(
        &root.join("api.nia"),
        "pub using root::types::Number; pub(root) using root::methods;",
    );
    write(
        &root.join("client.nia"),
        "using root::api; pub fun run() i32 { let n: api::Number = .{ value: 42 }; n.answer() }",
    );
    write(
        &root.join("relay.nia"),
        "pub using root::api::{Number, methods};",
    );
    let program = check_program(root.join("root.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);

    let external = root.join("external.nia");
    write(
        &external,
        "using dep::api; fun main(n: api::Number) i32 { n.answer() }",
    );
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("root.nia").to_string_lossy()),
    )
    .unwrap();
    for facade in ["api", "relay"] {
        write(
            &external,
            &format!("using dep::{facade}; fun main(n: {facade}::Number) i32 {{ n.answer() }}"),
        );
        let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
        assert!(
            program.diagnostics.iter().any(|diagnostic| diagnostic
                .diagnostic
                .summary
                .starts_with("unknown method")
                && diagnostic.diagnostic.summary.contains("answer")),
            "{:?}",
            program.diagnostics
        );
    }
}

#[test]
fn restricted_reexport_alias_chains_do_not_widen_access() {
    let root = temp_dir("restricted_reexport_alias_chains");
    write(
        &root.join("root.nia"),
        "pub module api; pub module relay; pub module source; module client; using root::client; fun main() i32 { client::run() }",
    );
    write(
        &root.join("source.nia"),
        "pub enum Choice { Yes, No } pub fun answer() i32 { 42 }",
    );
    write(
        &root.join("api.nia"),
        "pub(root) using root::source::{Choice, answer};",
    );
    write(
        &root.join("relay.nia"),
        r#"
using root::api::Choice as LocalChoice;
pub(root) using LocalChoice::Yes as Ready;
pub(root) using root::api::{Choice as Decision, answer as value};
"#,
    );
    write(
        &root.join("client.nia"),
        "using root::relay::{Decision, Ready, value}; pub fun run() i32 { let decision: Decision = Ready; _ = decision; value() }",
    );
    let program = check_program(root.join("root.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);

    let external = root.join("external.nia");
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("root.nia").to_string_lossy()),
    )
    .unwrap();
    for source in [
        "using dep::relay::value; fun main() i32 { value() }",
        "using dep::relay::Decision; fun main(value: Decision) i32 { _ = value; 0 }",
        "using dep::relay::Ready; fun main() i32 { _ = Ready; 0 }",
        "using dep::relay; fun main() i32 { relay::value() }",
    ] {
        write(&external, source);
        let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
        assert!(
            program
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.diagnostic.severity()
                    == nia_diagnostic::Severity::Error),
            "{source}"
        );
    }
}

#[test]
fn restricted_module_aliases_preserve_parent_and_package_boundaries() {
    let root = temp_dir("restricted_module_aliases");
    write(
        &root.join("root.nia"),
        "pub module family; pub module source; module outside; using root::family::client; fun main() i32 { client::run() }",
    );
    write(
        &root.join("source.nia"),
        "pub struct Number { value: i32 } pub fun answer() i32 { 42 }",
    );
    write(
        &root.join("family.nia"),
        "pub module api; pub module relay; pub module client;",
    );
    write(
        &root.join("family/api.nia"),
        "pub(super) using root::source as Shared; pub(root) using root::source as Package;",
    );
    write(
        &root.join("family/relay.nia"),
        "pub(root) using super::api::Shared as Relay;",
    );
    write(
        &root.join("family/client.nia"),
        "using super::api::{Shared, Package}; using super::relay::Relay; pub fun run() i32 { let n: Shared::Number = .{ value: Package::answer() }; n.value + Relay::answer() }",
    );
    write(
        &root.join("outside.nia"),
        "using root::family::api::Package; fun run() i32 { Package::answer() }",
    );
    let entry = root.join("root.nia").to_string_lossy().into_owned();
    assert_no_error_diagnostics(&check_program(entry.clone()).diagnostics);

    for path in ["api::Shared", "relay::Relay"] {
        write(
            &root.join("outside.nia"),
            &format!("using root::family::{path} as Hidden; fun run() i32 {{ Hidden::answer() }}"),
        );
        let program = check_program(entry.clone());
        assert!(
            program.diagnostics.iter().any(|diagnostic| {
                diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error
            }),
            "{path}: {:?}",
            program.diagnostics
        );
    }
    write(&root.join("outside.nia"), "");
    let mut map = ModuleMap::new();
    map.insert("dep", SourcePath::new(&entry)).unwrap();
    for path in ["api::Shared", "api::Package", "relay::Relay"] {
        let external = root.join("external.nia");
        write(
            &external,
            &format!("using dep::family::{path} as Hidden; fun main() i32 {{ Hidden::answer() }}"),
        );
        let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
        assert!(
            program.diagnostics.iter().any(|diagnostic| {
                diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error
            }),
            "{path}: {:?}",
            program.diagnostics
        );
    }
}

#[test]
fn formal_export_scope_manifest_matches_compiler_cases() {
    let matrix: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../formal/NiaFormal/export_scope_matrix.json"
    ))
    .unwrap();
    let rules = matrix["rules"]
        .as_array()
        .expect("scoped export rule inventory")
        .iter()
        .map(|rule| rule.as_str().expect("scoped export rule name"))
        .collect::<Vec<_>>();
    assert_eq!(rules, nia_defs::SCOPED_EXPORT_RULE_NAMES);
    assert_eq!(
        matrix["compiler_cases"],
        serde_json::json!([
            "restricted_reexport_facades_work_inside_the_package_without_leaking",
            "facade_public_items_and_providers_do_not_publish_private_namespaces",
            "restricted_provider_publication_stays_within_its_scope",
            "restricted_reexport_alias_chains_do_not_widen_access",
            "restricted_module_aliases_preserve_parent_and_package_boundaries",
            "restricted_export_diagnostics_cover_values_types_namespaces_and_selectors",
        ])
    );
}

#[test]
fn using_brings_imported_function_into_scope() {
    let root = temp_dir("using_brings_imported_function_into_scope");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
using math::add;

fun main() i32 {
    add(40, 2)
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_supports_group_and_rename() {
    let root = temp_dir("using_supports_group_and_rename");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
using math::{add, sub as minus};

fun main() i32 {
    add(40, minus(4, 2))
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub fun add(a: i32, b: i32) i32 { a + b }
pub fun sub(a: i32, b: i32) i32 { a - b }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_group_supports_nested_enum_wildcard() {
    let root = temp_dir("using_group_supports_nested_enum_wildcard");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
using math::{add, sub as minus, Operator::*};

fun main(flag: bool) math::Operator {
    let mut n = add(40, minus(4, 2));
    if flag { Add } else { Sub }
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub enum Operator: u8 { Add, Sub }
pub fun add(a: i32, b: i32) i32 { a + b }
pub fun sub(a: i32, b: i32) i32 { a - b }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_wildcard_imports_public_surface() {
    let root = temp_dir("using_wildcard_imports_public_surface");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
using math::*;

fun main(p: Point) i32 {
    add(p.x, p.y)
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub struct Point { x: i32, y: i32 }
pub fun add(a: i32, b: i32) i32 { a + b }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_wildcard_imports_pub_using_reexports() {
    let root = temp_dir("using_wildcard_imports_pub_using_reexports");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impl;
using root::facade;
using facade::*;

fun main(p: Point) i32 {
    add(p.x, p.y)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::impl;
pub using impl::*;
"#,
    );
    write(
        &root.join("impl.nia"),
        r#"
pub struct Point { x: i32, y: i32 }
pub fun add(a: i32, b: i32) i32 { a + b }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_using_wildcard_preserves_non_public_child_module_restrictions() {
    let root = temp_dir("pub_using_wildcard_does_not_reexport_non_public_child_modules");
    write(
        &root.join("main.nia"),
        r#"
module parent;
using root::parent;

fun main() i32 {
    parent::facade::internal::secret()
}
"#,
    );
    write(
        &root.join("parent.nia"),
        r#"
pub module facade;
pub(super) module source;
"#,
    );
    std::fs::create_dir_all(root.join("parent")).expect("create parent dir");
    write(
        &root.join("parent/facade.nia"),
        r#"
using super::source;
pub using source::*;
"#,
    );
    write(
        &root.join("parent/source.nia"),
        r#"
pub(super) module internal;
pub fun visible() i32 { 1 }
"#,
    );
    std::fs::create_dir_all(root.join("parent/source")).expect("create source dir");
    write(
        &root.join("parent/source/internal.nia"),
        r#"
pub fun secret() i32 { 42 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("is restricted by its export path")
                && diagnostic
                    .diagnostic
                    .notes
                    .iter()
                    .any(|note| note.contains("pub(super)"))
        }),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn pub_using_module_namespace_is_visible_downstream() {
    let root = temp_dir("pub_using_module_namespace_is_visible_downstream");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impl;
using root::facade;

fun main() i32 {
    facade::impl::add(40, 2)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::impl;
pub using impl;
"#,
    );
    write(
        &root.join("impl.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_wildcard_brings_reexported_module_namespace_into_scope() {
    let root = temp_dir("using_wildcard_brings_reexported_module_namespace_into_scope");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impl;
using root::facade;
using facade::*;

fun main() i32 {
    impl::add(40, 2)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::impl;
pub using impl;
"#,
    );
    write(
        &root.join("impl.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_using_reexports_for_downstream_modules() {
    let root = temp_dir("pub_using_reexports_for_downstream_modules");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impl;
using root::facade;

fun main() i32 {
    facade::add(40, 2)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::impl;
pub using impl::add;
"#,
    );
    write(
        &root.join("impl.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_using_group_supports_nested_enum_wildcard() {
    let root = temp_dir("pub_using_group_supports_nested_enum_wildcard");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module math;
using root::facade;

fun main(flag: bool) facade::Operator {
    let mut n = facade::add(40, facade::minus(4, 2));
    if flag { facade::Add } else { facade::Sub }
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::math;
pub using math::{Operator, add, sub as minus, Operator::*};
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub enum Operator: u8 { Add, Sub }
pub fun add(a: i32, b: i32) i32 { a + b }
pub fun sub(a: i32, b: i32) i32 { a - b }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_using_root_group_reexports_modules_items_and_variants() {
    let root = temp_dir("pub_using_root_group_reexports_modules_items_and_variants");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module math;
module palette;
using root::facade;

fun main(flag: bool) facade::palette::Color {
    let mut n = facade::add(40, 2);
    if flag { facade::Red } else { facade::DDD }
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::math;
using root::palette;
pub using {math, math::add, palette, palette::Color::{Red, DDD}};
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );
    write(
        &root.join("palette.nia"),
        r#"pub enum Color: u8 { Red, DDD }"#,
    );

    let program = check_all_modules(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_supports_deep_nested_module_groups() {
    let root = temp_dir("using_supports_deep_nested_module_groups");
    write(
        &root.join("main.nia"),
        r#"
module rootmod;
module a;
module b;
module c;
module d;
module e;
module f;
module h;
using root::rootmod;
using rootmod::a::{b::c::foo, d::e::{f::goo, g}, h::Color::*};

fun main(flag: bool) rootmod::a::h::Color {
    let mut n = foo(40, 2) + goo(1) + g(2);
    if flag { Red } else { Blue }
}
"#,
    );
    write(
        &root.join("rootmod.nia"),
        r#"
using root::a;
pub using a;
"#,
    );
    write(
        &root.join("a.nia"),
        r#"
using root::b;
using root::d;
using root::h;
pub using {b, d, h};
"#,
    );
    write(
        &root.join("b.nia"),
        r#"
using root::c;
pub using c;
"#,
    );
    write(
        &root.join("c.nia"),
        r#"pub fun foo(a: i32, b: i32) i32 { a + b }"#,
    );
    write(
        &root.join("d.nia"),
        r#"
using root::e;
pub using e;
"#,
    );
    write(
        &root.join("e.nia"),
        r#"
using root::f;
pub using f;
pub fun g(a: i32) i32 { a + 3 }
"#,
    );
    write(&root.join("f.nia"), r#"pub fun goo(a: i32) i32 { a + 4 }"#);
    write(&root.join("h.nia"), r#"pub enum Color: u8 { Red, Blue }"#);

    let program = check_all_modules(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_unknown_name_reports_diagnostic() {
    let root = temp_dir("using_unknown_name_reports_diagnostic");
    let source = r#"
module math;
using root::math;
using math::missing;

fun main() i32 { 0 }
"#;
    write(&root.join("main.nia"), source);
    write(
        &root.join("math.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("could not be resolved")
        }),
        "{:?}",
        program.diagnostics
    );
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("could not be resolved")
        })
        .expect("unresolved using diagnostic");
    assert_eq!(
        diagnostic.diagnostic.primary_span().unwrap().start,
        source.find("missing").expect("selected import name")
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message == "the `using` directive is here"),
        "missing using directive evidence: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn using_group_error_highlights_failed_selector() {
    let root = temp_dir("using_group_error_highlights_failed_selector");
    let source = r#"
module api;
using root::api;
using root::api::{present, missing_value};

fun main() () {}
"#;
    write(&root.join("main.nia"), source);
    write(&root.join("api.nia"), "pub fun present() () {}");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("could not be resolved")
        })
        .expect("group using diagnostic");
    assert_eq!(
        diagnostic.diagnostic.primary_span().unwrap().start,
        source.find("missing_value").expect("failed selector span")
    );
}

#[test]
fn using_private_item_reports_declaration_evidence() {
    let root = temp_dir("using_private_item_reports_declaration_evidence");
    let source = "\nmodule api;\nusing root::api;\nusing api::hidden;\n\nfun main() () {}\n";
    let api_source = "fun hidden() () {}\n";
    write(&root.join("main.nia"), source);
    write(&root.join("api.nia"), api_source);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("imported item is private")
        })
        .expect("private using diagnostic");
    assert!(
        diagnostic.diagnostic.related.iter().any(|related| {
            related.message == "the private item is declared here"
                && related.span.start == api_source.find("fun hidden").unwrap()
                && related
                    .source_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("api.nia"))
        }),
        "missing private declaration evidence: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn qualified_unknown_value_offers_bounded_spelling_help() {
    let root = temp_dir("qualified_unknown_value_offers_bounded_spelling_help");
    write(
        &root.join("main.nia"),
        "module api;\nusing root::api;\nfun main() () { api::pront(); }\n",
    );
    write(&root.join("api.nia"), "pub fun print() () {}\n");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("unknown value `pront`")
        })
        .expect("unknown qualified value diagnostic");
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("did you mean `print`")),
        "missing spelling help: {:?}",
        diagnostic.diagnostic
    );
    assert_eq!(diagnostic.diagnostic.suggestions.len(), 1);
    assert_eq!(
        diagnostic.diagnostic.suggestions[0].edits[0].replacement,
        "print"
    );
}

#[test]
fn qualified_unknown_type_offers_bounded_spelling_help() {
    let root = temp_dir("qualified_unknown_type_offers_bounded_spelling_help");
    write(
        &root.join("main.nia"),
        "module api;\nusing root::api;\nfun main() api::Pint { api::Pint {} }\n",
    );
    write(&root.join("api.nia"), "pub struct Point {}\n");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("unknown type `Pint`")
        })
        .expect("unknown qualified type diagnostic");
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("did you mean `Point`")),
        "missing type spelling help: {:?}",
        diagnostic.diagnostic
    );
    assert_eq!(diagnostic.diagnostic.suggestions.len(), 1);
    assert_eq!(
        diagnostic.diagnostic.suggestions[0].edits[0].replacement,
        "Point"
    );
}

#[test]
fn pub_using_module_path_reexports_module_namespace() {
    let root = temp_dir("pub_using_module_path_reexports_module_namespace");
    write(
        &root.join("main.nia"),
        r#"
module math;
module facade;
using root::facade;

fun main() i32 {
    facade::math::add(40, 2)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
pub using root::math;
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_local_enum_variant_brings_bare_name() {
    let root = temp_dir("using_local_enum_variant_brings_bare_name");
    write(
        &root.join("main.nia"),
        r#"
enum Color: u8 { Red, Black }
using Color::Red;

fun main() Color { Red }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_local_enum_wildcard_brings_all_variants() {
    let root = temp_dir("using_local_enum_wildcard_brings_all_variants");
    write(
        &root.join("main.nia"),
        r#"
enum Color: u8 { Red, Black, Green }
using Color::*;

fun pick(flag: bool) Color {
    if flag { Red } else { Black }
}

fun main() Color { pick(true) }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_cross_module_enum_variant_three_segments() {
    let root = temp_dir("using_cross_module_enum_variant_three_segments");
    write(
        &root.join("main.nia"),
        r#"
module palette;
using root::palette;
using palette::Color::{Red, Black as Dark};

fun main() palette::Color {
    let mut c: palette::Color = Red;
    Dark
}
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"
pub enum Color: u8 { Red, Black, Green }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_using_enum_variant_reexports_for_downstream() {
    let root = temp_dir("pub_using_enum_variant_reexports_for_downstream");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module palette;
using root::facade;

fun main() facade::Color {
    facade::Red
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::palette;
pub using palette::Color;
pub using palette::Color::Red;
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"
pub enum Color: u8 { Red, Black, Green }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_unknown_enum_variant_reports_diagnostic() {
    let root = temp_dir("using_unknown_enum_variant_reports_diagnostic");
    write(
        &root.join("main.nia"),
        r#"
enum Color: u8 { Red, Black }
using Color::Purple;

fun main() Color { Red }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown enum variant")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn qualified_cross_module_enum_variant_access() {
    let root = temp_dir("qualified_cross_module_enum_variant_access");
    write(
        &root.join("main.nia"),
        r#"
module palette;
using root::palette;

fun main() palette::Color {
    let mut c: palette::Color = palette::Color::Red;
    palette::Color::Black
}
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"pub enum Color: u8 { Red, Black, Green }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn lowers_cross_module_enum_equality_as_intrinsic_operator() {
    let root = temp_dir("lowers_cross_module_enum_equality_as_intrinsic_operator");
    write(
        &root.join("main.nia"),
        r#"
module palette;
using root::palette;

fun same(a: palette::Color, b: palette::Color) bool {
    a == b
}
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"pub enum Color: u8 { Red, Black, Green }"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    let main_module = program
        .backend_lowering
        .program
        .modules
        .iter()
        .find(|module| module.name.ends_with("main.nia"))
        .expect("main module");
    let same = main_module
        .functions
        .iter()
        .find(|function| function.name == sym("same"))
        .expect("same function");
    let body = same.function_body.as_ref().expect("same body");
    assert!(
        function_body_contains_builtin_eq(body),
        "{:#?}",
        same.function_body
    );
}

#[test]
fn using_imported_type_supports_enum_variants_and_associated_functions() {
    let root = temp_dir("using_imported_type_supports_enum_variants_and_associated_functions");
    write(
        &root.join("main.nia"),
        r#"
module defs;
using root::defs;

using defs::{Box, Mode};

fun main() i32 {
    let mut box = Box::make(Mode::A);
    box.mode as u8 as i32
}
"#,
    );
    write(
        &root.join("defs.nia"),
        r#"
pub enum Mode: u8 {
    A,
    B,
}

pub struct Box {
    mode: Mode,
}

extend Box {
    pub fun make(mode: Mode) Box {
        Self { mode }
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn match_exhaustive_over_cross_module_enum() {
    let root = temp_dir("match_exhaustive_over_cross_module_enum");
    write(
        &root.join("main.nia"),
        r#"
module palette;
using root::palette;

fun pick(c: palette::Color) i32 {
    match c {
        palette::Color::Red => return 0,
        palette::Color::Black => return 1,
        palette::Color::Green => return 2,
    }
    -1
}

fun main() i32 { pick(palette::Color::Red) }
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"pub enum Color: u8 { Red, Black, Green }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn match_over_cross_module_enum_reports_missing_variants() {
    let root = temp_dir("match_over_cross_module_enum_reports_missing_variants");
    write(
        &root.join("main.nia"),
        r#"
module palette;
using root::palette;

fun pick(c: palette::Color) i32 {
    match c {
        palette::Color::Red => return 0,
    }
    -1
}

fun main() i32 { pick(palette::Color::Red) }
"#,
    );
    write(
        &root.join("palette.nia"),
        r#"pub enum Color: u8 { Red, Black, Green }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("non-exhaustive matched, missing pattern: `Black`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn uses_cross_module_public_union() {
    let root = temp_dir("uses_cross_module_public_union");
    write(
        &root.join("main.nia"),
        r#"
module bits;
using root::bits;

fun main() i32 {
    let mut value = bits::Bits { i: 7 };
    value.i
}
"#,
    );
    write(
        &root.join("bits.nia"),
        r#"pub union Bits { i: i32, f: f32 }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn rejects_cross_module_nia_types_at_extern_abi_boundaries() {
    let root = temp_dir("rejects_cross_module_nia_types_at_extern_abi_boundaries");
    write(
        &root.join("main.nia"),
        r#"
module types;
using root::types;

extern fun bad_struct(point: types::Point);
extern fun bad_union(bits: types::Bits);
extern fun bad_enum(color: types::Color);
"#,
    );
    write(
        &root.join("types.nia"),
        r#"
pub struct Point { x: i32 }
pub union Bits { i: i32 }
pub enum Color: u8 { Red }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    for expected in [
        "normal Nia struct by value",
        "union by value",
        "enum directly",
    ] {
        assert!(
            program
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.diagnostic.summary.contains(expected)),
            "{expected}: {:?}",
            program.diagnostics
        );
    }
}

#[test]
fn entry_checking_rejects_extern_abi_types_with_or_without_calls() {
    let root = temp_dir("entry_checking_rejects_extern_abi_types");
    write(
        &root.join("main.nia"),
        r#"
module types;
using root::types;

extern fun called(flag: bool);
extern fun unreachable(point: types::Point);

fun main() i32 {
    called(true);
    0
}
"#,
    );
    write(
        &root.join("types.nia"),
        r#"
pub struct Point { x: i32 }
extern fun type_module_only(flag: char);
"#,
    );

    // Entry checking materializes only executable-reachable bodies, but C ABI
    // validity is a declaration rule, so every loaded extern signature counts.
    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    for expected in [
        "extern parameter cannot use `bool` directly",
        "extern parameter cannot use normal Nia struct by value",
        "extern parameter cannot use `char` directly",
    ] {
        let diagnostic = program
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.diagnostic.summary.contains(expected))
            .unwrap_or_else(|| panic!("{expected}: {:?}", program.diagnostics));
        assert_eq!(
            diagnostic.diagnostic.code,
            nia_diagnostic::codes::STATIC_CHECK.into(),
            "{expected} must be a user diagnostic, not a backend ICE"
        );
        assert!(!diagnostic.diagnostic.notes.is_empty(), "{diagnostic:?}");
    }
}

#[test]
fn rejects_cross_module_aliases_to_invalid_extern_abi_types() {
    let root = temp_dir("rejects_cross_module_aliases_to_invalid_extern_abi_types");
    write(
        &root.join("main.nia"),
        r#"
module types;
using root::types;

extern fun bad_flag(flag: types::Flag);
extern fun bad_generic(flag: types::Identity[bool]);
extern struct Header { values: types::Repeat[bool, 4] }
"#,
    );
    write(
        &root.join("types.nia"),
        r#"
pub type Flag = bool;
pub type Identity[T] = T;
pub type Repeat[T, N: usize] = [T; N];
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_eq!(
        program
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic
                .diagnostic
                .summary
                .contains("cannot use `bool` directly"))
            .count(),
        3,
        "{:?}",
        program.diagnostics
    );
    assert!(
        program.diagnostics.iter().all(|diagnostic| !diagnostic
            .diagnostic
            .summary
            .contains("invalid type alias arguments")),
        "{:?}",
        program.diagnostics
    );
}

fn using_diagnostics(source: &str, api: &str) -> Vec<(String, String, usize)> {
    let root = temp_dir("using_diagnostics");
    write(&root.join("main.nia"), source);
    write(&root.join("api.nia"), api);
    check_program(root.join("main.nia").to_string_lossy().into_owned())
        .diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.diagnostic.code.as_str().to_string(),
                diagnostic.diagnostic.summary.clone(),
                diagnostic
                    .diagnostic
                    .primary_span()
                    .expect("primary span")
                    .start,
            )
        })
        .collect()
}

#[test]
fn failed_group_selector_leaves_valid_sibling_usable() {
    let source = r#"module api;
using root::api::{present, absent};

fun main() i32 {
    present()
}
"#;
    let diagnostics = using_diagnostics(source, "pub fun present() i32 { 1 }");

    assert_eq!(
        diagnostics,
        [(
            "E0201".to_string(),
            "`using root::...` could not be resolved: name `absent` is unavailable because its `using` directive did not find it".to_string(),
            source.find("absent").expect("absent"),
        )]
    );
}

#[test]
fn unused_import_warning_skips_failed_names_and_marks_the_selector() {
    let source = r#"module api;
using root::api::{present, absent};

fun main() i32 {
    0
}
"#;
    let diagnostics = using_diagnostics(source, "pub fun present() i32 { 1 }");

    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .any(|(code, summary, start)| code == "E0201"
                && summary.contains("name `absent`")
                && *start == source.find("absent").expect("absent")),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|(code, summary, start)| code == "W0201"
                && summary == "unused import `present`"
                && *start == source.find("present").expect("present")),
        "{diagnostics:?}"
    );
}

#[test]
fn a_child_module_does_not_hide_a_reexported_value_of_the_same_name() {
    let root = temp_dir("module_and_reexported_value_share_a_name");
    write(&root.join("root.nia"), "pub module api;");
    write(
        &root.join("api.nia"),
        "pub module answer;\nmodule implementation;\npub using implementation::answer;\n",
    );
    write(&root.join("api/answer.nia"), "pub fun detail() i32 { 2 }");
    write(
        &root.join("api/implementation.nia"),
        "pub fun answer() i32 { 40 }",
    );
    let external = root.join("external.nia");
    let mut map = ModuleMap::new();
    map.insert(
        "dep",
        SourcePath::new(root.join("root.nia").to_string_lossy()),
    )
    .unwrap();
    for source in [
        "fun main() i32 { dep::api::answer() + dep::api::answer::detail() }",
        "using dep::api; fun main() i32 { api::answer() + api::answer::detail() }",
        "using dep::api::answer; fun main() i32 { answer() + answer::detail() }",
        "using dep::api::{answer as a}; fun main() i32 { a() + a::detail() }",
    ] {
        write(&external, source);
        let program = check_program_with_map(external.to_string_lossy().into_owned(), map.clone());
        assert_no_error_diagnostics(&program.diagnostics);
    }
}

/// The names `check` reports as unused imports in the program at `main`.
fn unused_import_names(root: &std::path::Path) -> Vec<String> {
    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.diagnostic.code.as_str() == "W0201"),
        "{:?}",
        program.diagnostics
    );
    let mut names = program
        .diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let summary = &diagnostic.diagnostic.summary;
            Some(
                summary
                    .strip_prefix("unused import `")?
                    .strip_suffix('`')?
                    .to_string(),
            )
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn unused_import_counts_a_path_in_a_cast_target() {
    // A cast's operand and its target type are both paths of the body. The
    // target was skipped, so a module named only there was reported unused.
    let root = temp_dir("unused_import_counts_a_path_in_a_cast_target");
    write(
        &root.join("main.nia"),
        r#"
using std::fs;

fun code(value: i32) i32 {
    (value as fs::Error) as i32
}

fun main() i32 {
    code(2)
}
"#,
    );

    assert!(unused_import_names(&root).is_empty());
}

#[test]
fn unused_import_ignores_providers_selected_for_other_calls() {
    // `len` is a trait method, but the loader also searches every imported
    // module that declares a `len` and selects it; that must not make the
    // import used.
    let root = temp_dir("unused_import_ignores_providers_selected_for_other_calls");
    write(
        &root.join("main.nia"),
        r#"
using std::fs;
using std::option;
using std::slice;

fun size(text: &[char]) usize {
    text.len()
}

fun main() i32 {
    size("abc") as i32
}
"#,
    );

    assert_eq!(unused_import_names(&root), ["fs", "option", "slice"]);
}

#[test]
fn unused_import_keeps_imports_whose_extension_methods_are_called() {
    // Each import makes a called extension method visible, directly or
    // through what its module publishes.
    let root = temp_dir("unused_import_keeps_imports_whose_extension_methods_are_called");
    write(
        &root.join("main.nia"),
        r#"
using std::iter;
using std::option;
using std::slice;

fun positive(values: &[i32], fallback: ?i32) usize {
    _ = fallback.map(\value -> value + 1);
    _ = values.equals(values);
    values.iter().filter(\value -> value.* > 0).count()
}

fun main() i32 {
    let mut values = [2, 1];
    (&mut values[..]).sort();
    positive(&values[..], null) as i32
}
"#,
    );

    assert!(unused_import_names(&root).is_empty());
}

#[test]
fn unused_import_keeps_an_item_import_whose_facade_publishes_the_method() {
    // `parse` is declared in a provider that `api` publishes; importing an
    // item of `api` is what makes it visible.
    let root = temp_dir("unused_import_keeps_an_item_import_whose_facade_publishes_the_method");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api::Marker;

fun main() i32 {
    (&"abc").count()
}
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub module counting;
pub using counting::Marker;
"#,
    );
    std::fs::create_dir_all(root.join("api")).expect("create api module dir");
    write(
        &root.join("api/counting.nia"),
        r#"
pub struct Marker {}

extend [char] {
    pub fun count(&self) i32 {
        self.len() as i32
    }
}
"#,
    );

    assert!(unused_import_names(&root).is_empty());
}

#[test]
fn unused_import_counts_an_import_named_by_another_using() {
    let root = temp_dir("unused_import_counts_an_import_named_by_another_using");
    write(
        &root.join("main.nia"),
        r#"
module defs;
using root::defs;
using defs::*;

fun main() i32 {
    Item {}.value()
}
"#,
    );
    write(
        &root.join("defs.nia"),
        r#"
pub struct Item {}

extend Item {
    pub fun value(self) i32 {
        _ = self;
        1
    }
}
"#,
    );

    assert!(unused_import_names(&root).is_empty());
}

#[test]
fn unused_import_reports_the_first_of_two_imports_with_the_same_methods() {
    // Either import makes `equals` visible. Reporting the first leaves the
    // second, so removing every reported import keeps the program compiling.
    let root = temp_dir("unused_import_reports_the_first_of_two_imports_with_the_same_methods");
    write(
        &root.join("main.nia"),
        r#"
using std::slice;
using std::slice as views;

fun same(text: &[char]) bool {
    text.equals(text)
}

fun main() i32 {
    if same("a") { 0 } else { 1 }
}
"#,
    );

    assert_eq!(unused_import_names(&root), ["slice"]);
}
