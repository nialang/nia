use super::*;
use nia_diagnostic::DiagnosticCategory;
use nia_ids::ModuleIdAllocator;
use nia_parser::parse_module;
use nia_symbol::stable_hash;

fn sym(text: &str) -> SymbolId {
    SymbolId::from_stable_hash(stable_hash(text))
}

#[test]
fn collects_top_level_defs_into_separate_namespaces() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
module math;
using root::math;
struct Point { x: i32, y: i32 }
enum Color { Red, Green }
type Byte = u8;
fun Point() i32 { 0 }
static mut counter = 0;
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let collection = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(
        collection.diagnostics.is_empty(),
        "{:?}",
        collection.diagnostics
    );
    assert!(collection.module_scope.modules.get(&sym("math")).is_some());
    assert!(collection.module_scope.types.get(&sym("Point")).is_some());
    assert!(collection.module_scope.types.get(&sym("Color")).is_some());
    assert!(collection.module_scope.types.get(&sym("Byte")).is_some());
    assert!(collection.module_scope.values.get(&sym("Point")).is_some());
    assert!(
        collection
            .module_scope
            .values
            .get(&sym("counter"))
            .is_some()
    );
    assert!(collection.def_nodes.entries().count() >= collection.defs.len());
}

#[test]
fn public_surface_facts_rebase_without_revision_or_module_handles() {
    let (module, errors) = parse_module(
        r#"
pub using root::dep::{Thing, Choice::*};
pub struct Local[T] { value: T }
pub enum Choice { First, Second }
pub fun make() () {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let first_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let first_module = first_ids.allocate().expect("allocate module ID");
    let original = collect_module_defs(first_module, &module).expect("collect definitions");
    assert!(
        original.diagnostics.is_empty(),
        "{:?}",
        original.diagnostics
    );
    let facts = PublicSurfaceModuleFacts::from_defs(&original);
    let second_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let second_module = second_ids.allocate().expect("allocate module ID");

    let rebased = facts.materialize_for_public_surface(second_module);

    assert_ne!(first_module, second_module);
    assert_eq!(rebased.module_id, second_module);
    assert_eq!(PublicSurfaceModuleFacts::from_defs(&rebased), facts,);
    assert!(
        rebased
            .defs
            .iter()
            .all(|(_, def)| def.module_id == second_module)
    );
    assert!(rebased.defs.defs.iter().all(|entry| matches!(
        entry.identity.repr,
        DefIdentityRepr::Rehydrated(id) if id == entry.id
    )));
    let first_id = rebased.defs.iter().next().expect("rehydrated definition").0;
    assert_eq!(
        rebased.defs.stable_identity(first_id),
        Some(format!("extend:None:cached-def:{:016x}:[]:[]", first_id.0))
    );
    assert!(rebased.def_nodes.entries().next().is_none());
}

#[test]
fn reports_duplicates_per_namespace() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
struct Thing { a: i32, a: i32 }
struct Thing {}
fun f() {}
fun f() {}
enum E { A, A }
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let collection = collect_module_defs(module_id, &module).expect("collect definitions");
    assert_eq!(collection.diagnostics.len(), 4);
    assert!(collection.diagnostics.iter().any(|diagnostic| {
        diagnostic.code.as_str() == "E0101"
            && diagnostic.category() == DiagnosticCategory::User
            && diagnostic
                .primary_message()
                .is_some_and(|message| message.contains("duplicate type definition"))
    }));
    assert!(collection.diagnostics.iter().any(|diagnostic| {
        diagnostic.code.as_str() == "E0101"
            && diagnostic.category() == DiagnosticCategory::User
            && diagnostic
                .primary_message()
                .is_some_and(|message| message.contains("duplicate value definition"))
    }));
    assert!(collection.diagnostics.iter().any(|diagnostic| {
        diagnostic.code.as_str() == "E0101"
            && diagnostic.category() == DiagnosticCategory::User
            && diagnostic
                .primary_message()
                .is_some_and(|message| message.contains("duplicate struct field"))
    }));
    assert!(collection.diagnostics.iter().any(|diagnostic| {
        diagnostic.code.as_str() == "E0101"
            && diagnostic.category() == DiagnosticCategory::User
            && diagnostic
                .primary_message()
                .is_some_and(|message| message.contains("duplicate enum variant"))
    }));
}

#[test]
fn reports_duplicate_generic_parameters() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
struct Box[T, T] { value: T }
type Alias[T, T] = T;
fun id[T, T](x: T) T { x }
struct Methods[T] {
value: T,
}

extend[T, T] Methods[T] {
fun get[U, U](self) T { self.value }
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let collection = collect_module_defs(module_id, &module).expect("collect definitions");
    let duplicate_count = collection
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.code.as_str() == "E0101"
                && diagnostic.category() == DiagnosticCategory::User
                && diagnostic
                    .primary_message()
                    .is_some_and(|message| message.contains("duplicate generic parameter"))
        })
        .count();
    assert_eq!(duplicate_count, 5, "{:?}", collection.diagnostics);
}

#[test]
fn maps_top_level_bindings_by_binding_node_key() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
static global: i32 = 1;
const answer: i32 = 42;
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let collection = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(
        collection.diagnostics.is_empty(),
        "{:?}",
        collection.diagnostics
    );

    for item in &module.items {
        let nia_ast::ItemKind::Binding(binding) = &item.kind else {
            continue;
        };
        let expected_kind = if binding.is_const() {
            DefKind::Const
        } else {
            DefKind::Global
        };
        let def_id = collection
            .def_nodes
            .get(&binding.node_key)
            .expect("binding node key should map to its definition");
        let def = collection
            .defs
            .get(def_id)
            .expect("binding definition should exist");
        assert_eq!(def.kind, expected_kind);
        assert_eq!(def.name, binding.name);
    }
}

#[test]
fn definition_ids_are_stable_across_unrelated_insertions() {
    let before = collect_ok(
        r#"
pub struct Point { x: i32, y: i32 }
pub enum Color { Red, Green }
trait Show {
fun show(self) i32;
}
extend Point {
fun len(self) i32 { 0 }
}
pub fun main() i32 { 0 }
"#,
    );
    let after = collect_ok(
        r#"
fun helper() i32 { 1 }
pub struct Point { x: i32, y: i32 }
pub enum Color { Red, Green }
trait Show {
fun show(self) i32;
}
extend Point {
fun len(self) i32 { 0 }
}
pub fun main() i32 { 0 }
"#,
    );

    assert_eq!(top_type_id(&before, "Point"), top_type_id(&after, "Point"));
    assert_eq!(top_value_id(&before, "main"), top_value_id(&after, "main"));
    assert_eq!(
        member_id(&before, top_type_id(&before, "Point"), "x"),
        member_id(&after, top_type_id(&after, "Point"), "x")
    );
    assert_eq!(
        enum_variant_id(&before, top_type_id(&before, "Color"), "Green"),
        enum_variant_id(&after, top_type_id(&after, "Color"), "Green")
    );
    assert_eq!(
        member_id(&before, top_type_id(&before, "Show"), "show"),
        member_id(&after, top_type_id(&after, "Show"), "show")
    );
    assert_eq!(
        extension_method_id(&before, "len"),
        extension_method_id(&after, "len")
    );
    assert_ne!(before.module_id, after.module_id);
}

#[test]
fn extension_definition_ids_ignore_type_formatting() {
    let before = collect_ok(
        r#"
struct Box[T] { value: T }
extend[T] &Box[T] {
fun get(self) T { self.value }
}
"#,
    );
    let after = collect_ok(
        r#"
struct Box[T] { value: T }
extend[T] & Box[ T ] {
fun get(self) T { self.value }
}
"#,
    );

    assert_eq!(
        extension_method_id(&before, "get"),
        extension_method_id(&after, "get")
    );
}

fn collect_ok(source: &str) -> DefCollection {
    let (module, errors) = parse_module(source);
    assert!(errors.is_empty(), "{errors:?}");
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let collection = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(
        collection.diagnostics.is_empty(),
        "{:?}",
        collection.diagnostics
    );
    collection
}

#[test]
fn stable_top_level_definition_id_matches_source_collection() {
    let defs = collect_ok("pub fun answer() i32 { 0 }\npub struct Point {}\n");
    let answer = top_value_id(&defs, "answer");
    let point = top_type_id(&defs, "Point");
    assert_eq!(
        answer,
        stable_top_level_def_id(DefKind::Function, sym("answer"))
            .expect("derive top-level definition ID")
    );
    assert_eq!(
        point,
        stable_top_level_def_id(DefKind::Struct, sym("Point"))
            .expect("derive top-level definition ID")
    );
}

#[test]
fn duplicate_definition_identity_is_a_structured_internal_error() {
    let mut collection = collect_ok("fun answer() i32 { 0 }\n");
    let entry = collection.defs.defs[0].clone();

    let error = collection
        .defs
        .push(entry.identity, entry.def)
        .expect_err("duplicate definition identity must fail");

    assert!(
        error
            .message
            .contains("duplicate stable definition identity")
    );
}

#[test]
fn rehydrated_definition_identity_rejects_structural_derivation() {
    let identity = DefIdentity::rehydrated(DefId(0x1234));

    let child_error = identity
        .child(DefKind::StructField, &sym("field"))
        .expect_err("rehydrated identity must not derive a child");
    assert!(
        child_error
            .message
            .contains("cannot derive a child from a rehydrated definition identity")
    );

    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let mut collector = Collector::new(module_id);
    collector
        .disambiguate_identity(identity.clone())
        .expect("first rehydrated identity remains unchanged");
    let duplicate_error = collector
        .disambiguate_identity(identity)
        .expect_err("duplicate rehydrated identity must not be disambiguated");
    assert!(
        duplicate_error
            .message
            .contains("cannot disambiguate a rehydrated definition identity")
    );
}

#[test]
fn member_kind_cannot_be_derived_as_a_top_level_definition() {
    let error = stable_top_level_def_id(DefKind::StructField, sym("field"))
        .expect_err("member kind must not have a top-level identity");

    assert!(error.message.contains("cannot be represented"));
}

fn top_type_id(defs: &DefCollection, name: &str) -> DefId {
    defs.module_scope
        .types
        .get(&sym(name))
        .unwrap_or_else(|| panic!("missing top-level type `{name}`"))
}

fn top_value_id(defs: &DefCollection, name: &str) -> DefId {
    defs.module_scope
        .values
        .get(&sym(name))
        .unwrap_or_else(|| panic!("missing top-level value `{name}`"))
}

fn member_id(defs: &DefCollection, owner: DefId, name: &str) -> DefId {
    let symbol = sym(name);
    defs.scopes
        .struct_members
        .get(&owner)
        .and_then(|members| {
            members
                .fields
                .get(&symbol)
                .or_else(|| members.methods.get(&symbol))
                .or_else(|| members.values.get(&symbol))
        })
        .unwrap_or_else(|| panic!("missing member `{name}`"))
}

fn enum_variant_id(defs: &DefCollection, owner: DefId, name: &str) -> DefId {
    let symbol = sym(name);
    defs.scopes
        .enum_members
        .get(&owner)
        .and_then(|members| members.variants.get(&symbol))
        .unwrap_or_else(|| panic!("missing enum variant `{name}`"))
}

fn extension_method_id(defs: &DefCollection, name: &str) -> DefId {
    let symbol = sym(name);
    defs.defs
        .iter()
        .find_map(|(def_id, def)| {
            (def.kind == DefKind::Method && def.parent.is_none() && def.name == symbol)
                .then_some(def_id)
        })
        .unwrap_or_else(|| panic!("missing extension method `{name}`"))
}

/// These tests pin the exact u64 produced by `stable_def_id` for a selection
/// of canonical identity shapes. Any change to `StableDefHasher`, the byte
/// labels for namespace/kind/segment, the FNV parameters, or how `SymbolId`
/// raw values are written will cause a failure here.
///
/// When a deliberate change to the hash algorithm is made, recalculate the
/// expected values and update them together with a `PROTOCOL_EPOCH` bump so
/// that cached objects from earlier builds are not silently reused.
#[test]
fn stable_def_id_golden_top_level_struct() {
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![DefIdentitySegment::Top {
                namespace: DefNamespace::Type,
                kind: DefKind::Struct,
                name: sym("Point"),
            }]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0xc547616ca5786dc6);
}

#[test]
fn stable_def_id_golden_top_level_function() {
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![DefIdentitySegment::Top {
                namespace: DefNamespace::Value,
                kind: DefKind::Function,
                name: sym("init"),
            }]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0x1c5528b64777c077);
}

#[test]
fn stable_def_id_golden_member_field() {
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![
                DefIdentitySegment::Top {
                    namespace: DefNamespace::Type,
                    kind: DefKind::Struct,
                    name: sym("Point"),
                },
                DefIdentitySegment::Member {
                    kind: DefKind::StructField,
                    name: sym("x"),
                },
            ]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0xa9715cf297e33bf6);
}

#[test]
fn stable_def_id_golden_duplicate_ordinal() {
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![
                DefIdentitySegment::Top {
                    namespace: DefNamespace::Value,
                    kind: DefKind::Function,
                    name: sym("init"),
                },
                DefIdentitySegment::Duplicate { ordinal: 1 },
            ]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0x9573dee383b53856);
}

#[test]
fn stable_def_id_golden_extension_simple() {
    // extend Foo — no trait, no generics, no where clause.
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![DefIdentitySegment::Extension {
                target: "Foo".into(),
                trait_ref: None,
                generics: vec![],
                where_clause: vec![],
            }]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0x25b60959f28e0c22);
}

#[test]
fn stable_def_id_golden_extension_with_trait_and_generics() {
    // extend Foo: Bar[T] where T: Clone
    let identity = DefIdentity {
        repr: DefIdentityRepr::Structural(
            vec![DefIdentitySegment::Extension {
                target: "Foo".into(),
                trait_ref: Some("Bar".into()),
                generics: vec!["T".into()],
                where_clause: vec![("T".into(), vec!["Clone".into()])],
            }]
            .into_boxed_slice(),
        ),
    };
    assert_eq!(stable_def_id(&identity), 0xc3c2dae4699d891b);
}
