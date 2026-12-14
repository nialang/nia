// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
fn library_exports_preserve_callback_calling_convention_and_error_result() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun invoke_nia(callback: &fun(i32) i32) i32 {
    callback(1i32)
}

pub fun invoke_c(
    callback: &extern fun(i32, &mut opaque) i32,
    context: &mut opaque,
) i32 {
    callback(1i32, context)
}

pub fun invoke_fallible(callback: &fun(i32) u8!i32) u8!i32 {
    callback(1i32)
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "callbacks".into(),
        series: "1".into(),
        exports: vec![
            "invoke_nia".into(),
            "invoke_c".into(),
            "invoke_fallible".into(),
        ],
        templates: Vec::new(),
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query callback library interface")
        .expect("publish callback library interface");

    let export = |name: &str| {
        interface
            .exports
            .iter()
            .find(|export| export.name == name)
            .unwrap_or_else(|| panic!("missing library export {name}"))
    };
    assert_eq!(
        export("invoke_nia").parameters[0].spelling(),
        "&fun(i32) i32"
    );
    assert_eq!(
        export("invoke_c").parameters[0].spelling(),
        "&extern fun(i32, &mut opaque) i32"
    );
    assert_eq!(
        export("invoke_fallible").parameters[0].spelling(),
        "&fun(i32) u8!i32"
    );
    assert_eq!(export("invoke_fallible").result.spelling(), "u8!i32");
}

#[test]
fn generated_trait_template_compiles_without_provider_source() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub trait Source {
    type Item;
    fun get(self) [Self as Source]::Item;
    fun copy(self) [Self as Source]::Item {
        self.get()
    }
}

pub trait Child: Source {}

pub fun read[T](value: T) [T as Source]::Item
where T: Child
{
    value.copy()
}

pub fun readUsize[T](value: T) usize
where T: Child + Source[Item = usize]
{
    value.copy()
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "provider".into(),
        series: "1".into(),
        exports: Vec::new(),
        templates: vec!["read".into(), "readUsize".into()],
        linkage: nia_package_metadata::library::Linkage::Interface,
    };
    let provider_database = provider.database();
    let interface = provider_database
        .library_interface(&selection)
        .expect("query library interface")
        .expect("publish trait template");
    let generated = nia_package_metadata::library::template::bindings(
        &interface.templates,
        &interface.traits,
        nia_target::TargetConfig::host().unwrap(),
    )
    .expect("validate and render source-free template");

    let client = fixture::LoadedProgramFixture::new(
        "client.nia",
        &format!(
            r#"{generated}
struct Number {{}}
extend Number : Source {{
    type Item = usize;
    fun get(self) usize {{ 42usize }}
}}
extend Number : Child {{}}

pub fun main() usize {{ read[Number](Number {{}}) + readUsize[Number](Number {{}}) }}
"#
        ),
    );
    let checked = client.database().check_program();
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "generated interface and client implementation should check without provider source: {:?}",
        checked.diagnostics
    );
    let generated = client.database().codegen_program();
    assert!(
        generated
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "generated interface and client implementation should lower without provider source: {:?}",
        generated.diagnostics
    );
}

#[test]
fn trait_method_where_predicates_survive_source_free_import() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub trait Extra {}
extend[T] T : Extra {}
pub trait Source {
    fun get(self) i32 where Self: Extra;
    fun fallback(self) i32 where Self: Extra { 1i32 }
}
extend[T] T : Source where T: Extra {
    fun get(self) i32 where Self: Extra { 42i32 }
}
pub fun read[T](value: T) i32 where T: Source + Extra {
    value.get()
}
pub fun fallback[T](value: T) i32 where T: Source + Extra {
    value.fallback()
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "method-where".into(),
        series: "1".into(),
        exports: Vec::new(),
        templates: vec!["fallback".into(), "read".into()],
        linkage: nia_package_metadata::library::Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query method-where interface")
        .expect("publish method-where template");
    let source = interface
        .traits
        .iter()
        .find(|trait_decl| trait_decl.name == "Source")
        .expect("published Source trait");
    assert_eq!(
        source.methods[0].predicates,
        source.implementations[0].bodies[0].predicates
    );
    let generated = nia_package_metadata::library::template::bindings(
        &interface.templates,
        &interface.traits,
        nia_target::TargetConfig::host().unwrap(),
    )
    .expect("validate method-where template");
    assert_eq!(source.methods[1].predicates, source.defaults[0].predicates);
    let client = fixture::LoadedProgramFixture::new(
        "client.nia",
        &format!(
            r#"{generated}
struct Number {{}}
extend Number : Extra {{}}
pub fun main() i32 {{ read[Number](Number {{}}) + fallback[Number](Number {{}}) }}
"#
        ),
    );
    let checked = client.database().check_program();
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "method where predicate should remain a checked bound: {:?}",
        checked.diagnostics
    );
}

#[test]
fn imported_library_roots_include_function_references_but_exclude_unused_exports() {
    let mut client = fixture::LoadedProgramFixture::new(
        "client.nia",
        "using native; pub fun main() () { let function: &fun() i32 = &native::used; _ = function; }",
    );
    client.add_child(
        client.entry_id(),
        "native",
        "@nialib/acme.native.stable.4/bindings.nia",
        "pub extern fun used() i32; pub extern fun unused() i32;",
    );
    let roots = client
        .database()
        .imported_library_call_roots()
        .expect("collect referenced library export");
    assert_eq!(
        roots.get("acme.native.stable.4"),
        Some(&vec!["used".into()])
    );
}

#[test]
fn imported_library_roots_include_calls_and_templates() {
    let mut client = fixture::LoadedProgramFixture::new(
        "client.nia",
        "using data; pub fun main() i32 { data::answer() + data::choose[i32](4i32) }",
    );
    client.add_child(
        client.entry_id(),
        "data",
        "@nialib/acme.data.stable.4/bindings.nia",
        "pub extern fun answer() i32; pub fun choose[T](value:T) T { value }",
    );
    let roots = client
        .database()
        .imported_library_call_roots()
        .expect("collect imported library roots");
    assert_eq!(
        roots.get("acme.data.stable.4"),
        Some(&vec!["answer".into(), "choose".into()])
    );
}

#[test]
fn associated_const_projection_survives_source_free_template_import() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub trait Measure { const Value: usize; }

extend[T] [T; 1] : Measure where T: Sized {
    const Value: usize = std::builtin::size[T]();
}

pub fun measured[T](value: T) usize
where T: Measure
{
    [T as Measure]::Value
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "measure".into(),
        series: "1".into(),
        exports: Vec::new(),
        templates: vec!["measured".into()],
        linkage: nia_package_metadata::library::Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query library interface")
        .expect("publish associated const template");
    let generated = nia_package_metadata::library::template::bindings(
        &interface.templates,
        &interface.traits,
        nia_target::TargetConfig::host().unwrap(),
    )
    .expect("validate and render associated const template");
    assert!(generated.contains("const Value: usize ="));

    let mut client = fixture::LoadedProgramFixture::new(
        "client.nia",
        &format!(
            r#"{generated}
struct Counter {{}}
extend Counter : Measure {{ const Value: usize = 42usize; }}
pub fun main() usize {{ measured[Counter](Counter {{}}) + measured[[u8; 1]]([42u8]) }}
"#
        ),
    );
    client.add_std_builtin(
        r#"
@[builtin("Sized")] pub trait Sized {}
@[builtin("size")] pub const fun size[T]() usize where T: Sized;
"#,
    );
    let checked = client.database().check_program();
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "source-free associated const template should check: {:?}",
        checked.diagnostics
    );
    let generated = client.database().codegen_program();
    assert!(
        generated
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "source-free associated const template should lower: {:?}",
        generated.diagnostics
    );
}

#[test]
fn associated_const_projection_survives_template_array_types() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub trait Measure { const Value: usize; }

extend[T] [T; 1] : Measure {
    const Value: usize = 3usize;
}

pub fun echo[T](value: [u8; [T as Measure]::Value]) [u8; [T as Measure]::Value]
where T: Measure
{
    value
}
"#,
    );
    let provider_check = provider.database().check_program();
    assert!(
        provider_check
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "generic associated const array signature should be valid Nia: {:?}",
        provider_check.diagnostics
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "measure".into(),
        series: "1".into(),
        exports: Vec::new(),
        templates: vec!["echo".into()],
        linkage: nia_package_metadata::library::Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query library interface")
        .expect("publish type-level associated const template");
    let generated = nia_package_metadata::library::template::bindings(
        &interface.templates,
        &interface.traits,
        nia_target::TargetConfig::host().unwrap(),
    )
    .expect("validate and render type-level associated const template");

    let mut client = fixture::LoadedProgramFixture::new(
        "client.nia",
        r#"
using data;
struct Counter {}
extend Counter : data::Measure { const Value: usize = 3usize; }
pub fun main() usize { _ = data::echo[Counter]([1u8, 2u8, 3u8]); 0usize }
"#,
    );
    let data = client.add_child(client.entry_id(), "data", "data.nia", &generated);
    // Only the consuming module sees both implementations. The generic
    // declaration has no dependency on the application that instantiates it.
    client.add_trait_impl_provider(client.entry_id(), data);
    let checked = client.database().check_program();
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "source-free array type with associated const should check: {:?}",
        checked.diagnostics
    );
    let generated = client.database().codegen_program();
    assert!(
        generated
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "source-free array type with associated const should lower: {:?}",
        generated.diagnostics
    );
}

#[test]
fn associated_const_templates_reject_unrepresentable_initializers_at_publication() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub trait Measure { const Value: usize; }

extend[T] [T; 1] : Measure where T: Sized {
    const Value: usize = std::builtin::size[T]() & 1usize;
}

pub fun measured[T](value: T) usize
where T: Measure
{
    [T as Measure]::Value
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "measure".into(),
        series: "1".into(),
        exports: Vec::new(),
        templates: vec!["measured".into()],
        linkage: nia_package_metadata::library::Linkage::Interface,
    };

    let error = provider
        .database()
        .library_interface(&selection)
        .expect("query library interface")
        .expect_err("unsupported const initializer must not be published");
    assert!(
        error.contains("Measure")
            && error.contains("Value")
            && error.contains("unsupported generic associated constant operator"),
        "unexpected publication error: {error}"
    );
}
