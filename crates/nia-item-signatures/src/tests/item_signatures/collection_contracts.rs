use super::*;

#[test]
fn external_symbol_attributes_are_typed_and_directional() {
    let signatures = signatures(
        r#"
@[linkName("foreign_add")]
extern fun add(a: i32, b: i32) i32;
@[exportName("published_add")]
pub extern fun publish(a: i32, b: i32) i32 { a + b }
"#,
    );
    assert!(
        signatures.diagnostics.is_empty(),
        "{:?}",
        signatures.diagnostics
    );
    assert_eq!(
        signatures
            .functions
            .values()
            .find(|signature| signature.name == sym("add"))
            .and_then(|signature| signature.external_name.as_deref()),
        Some("foreign_add")
    );
    assert_eq!(
        signatures
            .functions
            .values()
            .find(|signature| signature.name == sym("publish"))
            .and_then(|signature| signature.external_name.as_deref()),
        Some("published_add")
    );
}

#[test]
fn external_symbol_attributes_reject_wrong_direction_and_no_mangle() {
    let signatures = signatures(
        r#"
@[linkName("bad")]
fun internal() () {}
@[linkName("bad")]
extern fun defined() () {}
@[exportName("bad")]
extern fun imported();
@[noMangle]
fun plain() () {}
"#,
    );
    let diagnostics = signatures
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("linkName")),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("exportName")),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("noMangle")),
        "{diagnostics:?}"
    );
    let link_direction = signatures
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("`@[linkName]` requires an `extern` function")
        })
        .expect("linkName direction diagnostic");
    assert!(
        link_direction
            .primary_message()
            .is_some_and(|message| message.contains("not declared `extern`")),
        "{link_direction:?}"
    );
    assert!(
        link_direction
            .help
            .iter()
            .any(|help| help.contains("add `extern`")),
        "{link_direction:?}"
    );
    let export_direction = signatures
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("`@[exportName]` requires an extern function definition")
        })
        .expect("exportName direction diagnostic");
    assert!(
        export_direction
            .help
            .iter()
            .any(|help| help.contains("add a body")),
        "{export_direction:?}"
    );
}

#[test]
fn external_symbol_attributes_validate_statics_duplicates_and_arguments() {
    let signatures = signatures(
        r#"
@[linkName("errno_slot")]
extern static errno: i32;
@[exportName("bad_export")]
extern static exported: i32;
@[linkName("bad_local")]
static local: i32 = 0;
@[noMangle]
extern static raw: i32;
@[unknown]
static unknown: i32 = 0;
@[linkName("first")]
@[exportName("second")]
extern fun conflict();
@[linkName()]
extern fun missing();
@[linkName(1)]
extern fun non_string();
@[linkName("")]
extern fun empty();
@[linkName("bad\0symbol")]
extern fun nul();
"#,
    );

    assert_eq!(
        signatures
            .globals
            .values()
            .find(|signature| signature.external_name.as_deref() == Some("errno_slot"))
            .and_then(|signature| signature.external_name.as_deref()),
        Some("errno_slot")
    );
    let diagnostics = signatures
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("exportName"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("requires an `extern` static"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("noMangle"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("unknown static attribute"))
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|message| message.contains("duplicate external symbol attribute"))
            .count(),
        1
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("exactly one string literal"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("expects one string literal"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|message| message.contains("contain no NUL"))
    );
    let invalid_name = signatures
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .summary
                .contains("external symbol name must be non-empty")
        })
        .expect("invalid external name diagnostic");
    assert!(
        invalid_name
            .primary_message()
            .is_some_and(|message| message.contains("invalid external symbol name")),
        "{invalid_name:?}"
    );
    assert!(
        invalid_name
            .help
            .iter()
            .any(|help| help.contains("non-empty string")),
        "{invalid_name:?}"
    );
}

// An `extern static` with an initializer defines its symbol, so it takes
// `@[exportName]` like an `extern fun` with a body, and both definitions
// take `@[section]`.
#[test]
fn extern_static_definitions_take_export_names_and_sections() {
    let signatures = signatures_ok(
        r#"
@[exportName("app_counter")]
@[section(".data.app")]
extern static mut counter: u32 = 5;
extern static errno: i32;
@[section(".text.boot")]
extern fun boot() {}
"#,
    );
    let defined = signatures
        .globals
        .values()
        .find(|signature| signature.external_name.as_deref() == Some("app_counter"))
        .expect("defined extern static");
    assert!(defined.is_extern && defined.is_definition && defined.is_mutable);
    assert_eq!(defined.section.as_deref(), Some(".data.app"));
    let declared = signatures
        .globals
        .values()
        .find(|signature| signature.external_name.is_none())
        .expect("declared extern static");
    assert!(declared.is_extern && !declared.is_definition);
    assert_eq!(declared.section, None);
    assert!(
        signatures
            .functions
            .values()
            .any(|signature| signature.section.as_deref() == Some(".text.boot"))
    );
}

// Only a definition of an external symbol has code or storage of its own to
// place, and a definition is never named with `@[linkName]`.
#[test]
fn section_attributes_require_extern_definitions() {
    let signatures = signatures(
        r#"
@[section(".a")]
static plain: u32 = 1;
@[section(".b")]
extern static imported: u32;
@[section(".c")]
fun local() {}
@[section(".d")]
extern fun foreign();
@[section(".e")]
@[section(".f")]
extern static twice: u32 = 1;
@[section("")]
extern static empty: u32 = 1;
@[linkName("defined")]
extern static named: u32 = 1;
"#,
    );
    let diagnostics = signatures
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    for (expected, count) in [
        ("`@[section]` requires an `extern` static definition", 2),
        ("`@[section]` requires an `extern` function definition", 2),
        ("duplicate `@[section]` attribute on static", 1),
        ("section name must be non-empty and contain no NUL bytes", 1),
        (
            "`@[linkName]` is only valid on an external static declaration",
            1,
        ),
    ] {
        assert_eq!(
            diagnostics
                .iter()
                .filter(|message| **message == expected)
                .count(),
            count,
            "{expected}: {diagnostics:?}"
        );
    }
    assert_eq!(diagnostics.len(), 7, "{diagnostics:?}");
    let twice = signatures
        .globals
        .values()
        .find(|signature| signature.section.as_deref() == Some(".e"))
        .expect("the first section is kept");
    assert!(twice.is_definition);
}

#[test]
fn collects_item_signatures_without_checking_bodies() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
extern fun printf(fmt: &u8, ...);
extern static errno: i32;

struct Point {
x: i32,
y: i32,
}

extend Point {
pub const Origin: i32 = 0;
fun len2(&self) i32 { missing + self.x }
}

enum Color: u8 {
Red,
Green,
}

type Byte = u8;
static mut counter: i32 = 0;

fun add(a: i32, b: i32) i32 {
a + b
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(defs.diagnostics.is_empty(), "{:?}", defs.diagnostics);
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let type_store = TypeStore::new().expect("create type store");
    let lowered = lower_module_types_with_context(
        module_id,
        &module,
        &resolved,
        TypeLoweringContext::empty(&type_store),
    )
    .expect("lower module types");
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let signatures = collect_item_signatures(ItemSignatureInput {
        source: ItemSignatureSource::Module(&module),
        defs: &defs,
        lowered: &lowered,
        type_store: &type_store,
        symbols: None,
    })
    .expect("collect item signatures");
    assert!(
        signatures.diagnostics.is_empty(),
        "{:?}",
        signatures.diagnostics
    );
    assert_eq!(signatures.structs.len(), 1);
    assert_eq!(signatures.enums.len(), 1);
    assert_eq!(signatures.type_aliases.len(), 1);
    assert_eq!(signatures.globals.len(), 2);
    assert_eq!(signatures.functions.len(), 3);
    assert!(
        signatures
            .functions
            .values()
            .any(|signature| signature.is_variadic)
    );
    assert_eq!(signatures.trait_impls.len(), 1);
    let impl_signature = &signatures.trait_impls[0];
    assert_eq!(impl_signature.methods.len(), 1);
    assert_eq!(impl_signature.methods[0].name, sym("len2"));
    assert_eq!(impl_signature.methods[0].visibility, Visibility::Private);
    assert!(
        signatures
            .functions
            .contains_key(&impl_signature.methods[0].def_id)
    );
    assert_eq!(impl_signature.associated_values.len(), 1);
    assert_eq!(impl_signature.associated_values[0].name, sym("Origin"));
    assert_eq!(
        impl_signature.associated_values[0].visibility,
        Visibility::Public
    );
    assert!(
        signatures
            .consts
            .contains_key(&impl_signature.associated_values[0].def_id)
    );
}

#[test]
fn rejects_method_generics_shadowing_enclosing_generics() {
    let (module, errors) = parse_module(
        r#"
trait Carrier[T] {
    fun convert[T](self, value: T) T;
}

struct Box[T] { value: T }

extend[T] Box[T] {
    fun convert[T](self, value: T) T { value }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(defs.diagnostics.is_empty(), "{:?}", defs.diagnostics);
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let type_store = TypeStore::new().expect("create type store");
    let lowered = lower_module_types_with_context(
        module_id,
        &module,
        &resolved,
        TypeLoweringContext::empty(&type_store),
    )
    .expect("lower module types");
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let signatures = collect_item_signatures(ItemSignatureInput {
        source: ItemSignatureSource::Module(&module),
        defs: &defs,
        lowered: &lowered,
        type_store: &type_store,
        symbols: None,
    })
    .expect("collect item signatures");
    let shadow_diagnostics = signatures
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .summary
                .contains("method generic parameter cannot shadow enclosing generic parameter")
        })
        .count();
    assert_eq!(shadow_diagnostics, 2, "{:?}", signatures.diagnostics);
}

#[test]
fn supertrait_associated_bindings_are_signature_type_roots() {
    let signatures = signatures_ok(
        r#"
trait Parent {
    type Item;
}

trait Child : Parent[Item = (i32, bool)] {}
"#,
    );

    let child = signatures
        .traits
        .values()
        .find(|signature| !signature.supertraits.is_empty())
        .expect("Child trait signature");
    let supertrait = child.supertraits.first().expect("Parent supertrait");
    let binding = supertrait
        .associated_type_bindings
        .first()
        .expect("Parent::Item binding");
    assert_eq!(binding.name, sym("Item"));
    assert!(signatures.type_roots().contains(&binding.ty));
}

#[test]
fn collects_item_signatures_from_active_item_tree_only() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
@[if false]
fun skipped() i32 { 0 }
@[if true]
fun selected() i32 { 1 }
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let tree = ModuleItemTree::from_module(&module);
    let active = tree.active_items(&mut BoolResolver(false)).unwrap();
    let active_module = active.to_module();
    let defs =
        collect_module_defs_from_active_item_tree(module_id, &active).expect("collect definitions");
    assert!(defs.diagnostics.is_empty(), "{:?}", defs.diagnostics);
    let resolved = resolve_module_types(&active_module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let type_store = TypeStore::new().expect("create type store");
    let lowered = lower_module_types_with_context(
        module_id,
        &active_module,
        &resolved,
        TypeLoweringContext::empty(&type_store),
    )
    .expect("lower module types");
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);

    let signatures = collect_item_signatures(ItemSignatureInput {
        source: ItemSignatureSource::ActiveItemTree(&active),
        defs: &defs,
        lowered: &lowered,
        type_store: &type_store,
        symbols: None,
    })
    .expect("collect item signatures");
    assert!(
        signatures.diagnostics.is_empty(),
        "{:?}",
        signatures.diagnostics
    );
    assert_eq!(signatures.functions.len(), 1);
    assert_eq!(active.items.len(), 1);
    assert!(matches!(
        &active_module.items[0].kind,
        nia_ast::ItemKind::Function(function) if function.name == sym("selected")
    ));
}

#[test]
fn trait_impl_ids_ignore_type_formatting() {
    let before = signatures_ok(
        r#"
struct Box[T] { value: T }
extend[T] &Box[T] {
fun get(self) T { self.value }
}
"#,
    );
    let after = signatures_ok(
        r#"
struct Box[T] { value: T }
extend[T] & Box[ T ] {
fun get(self) T { self.value }
}
"#,
    );

    assert_eq!(before.trait_impls.len(), 1);
    assert_eq!(after.trait_impls.len(), 1);
    assert_eq!(before.trait_impls[0].impl_id, after.trait_impls[0].impl_id);
}
