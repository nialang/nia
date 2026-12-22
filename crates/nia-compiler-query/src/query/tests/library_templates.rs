// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
fn library_hooks_require_separate_closed_public_definitions() {
    use nia_package_metadata::library::{Lifecycle, Linkage, Selection};
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun answer() i32 { 42 }
pub fun start() bool { true }
pub fun stop() () {}
pub fun takes(n: bool) bool { n }
pub fun generic[T]() bool { true }
fun hidden() bool { true }
"#,
    );
    for (init, shutdown) in [
        ("start", "stop"),
        ("hidden", "stop"),
        ("start", "missing"),
        ("takes", "stop"),
        ("generic", "stop"),
        ("stop", "start"),
        ("answer", "stop"),
        ("start", "start"),
    ] {
        let selection = Selection {
            publisher: "acme".into(),
            name: "hooks".into(),
            series: "stable".into(),
            linkage: Linkage::Shared,
            exports: vec!["answer".into()],
            templates: vec![],
            lifecycle: Some(Lifecycle {
                init: init.into(),
                shutdown: shutdown.into(),
            }),
        };
        let result = provider.database().library_interface(&selection).unwrap();
        if (init, shutdown) == ("start", "stop") {
            assert_eq!(result.unwrap().exports.len(), 1);
        } else {
            assert!(
                result.unwrap_err().contains("lifecycle"),
                "{init} {shutdown}"
            );
        }
    }
}

#[test]
fn library_exports_preserve_callback_calling_convention_and_error_result() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun invoke_nia(callback: &fun(i32) i32) i32 {
    callback(1i32)
}

pub fun return_nia(callback: &fun(i32) i32) &fun(i32) i32 {
    callback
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
            "return_nia".into(),
            "invoke_c".into(),
            "invoke_fallible".into(),
        ],
        templates: Vec::new(),
        lifecycle: None,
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
    assert!(
        export("invoke_nia")
            .effects
            .returned_value_parameters
            .is_empty()
    );
    assert!(export("invoke_nia").effects.retained_parameters.is_empty());
    assert_eq!(
        export("return_nia").effects.returned_value_parameters,
        vec![0]
    );
    assert!(export("return_nia").effects.retained_parameters.is_empty());
    assert_eq!(
        export("invoke_c").parameters[0].spelling(),
        "&extern fun(i32, &mut opaque) i32"
    );
    assert_eq!(export("invoke_c").effects.retained_parameters, vec![1]);
    assert_eq!(
        export("invoke_fallible").parameters[0].spelling(),
        "&fun(i32) u8!i32"
    );
    assert_eq!(export("invoke_fallible").result.spelling(), "u8!i32");
}

#[test]
fn library_exports_reject_tracked_caller_entries_before_publication() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        "@[trackCaller]\npub fun tracked() i32 { 1 }",
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "tracked".into(),
        series: "1".into(),
        exports: vec!["tracked".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let error = provider
        .database()
        .library_interface(&selection)
        .expect("query tracked-caller library interface")
        .expect_err("tracked caller must remain outside the closed export ABI");
    assert!(error.contains("requires a closed, untracked Nia definition"));
}

#[test]
fn library_exports_reject_trait_object_entries_before_publication() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
trait Measure { fun measure(&self) i32; }
pub fun measure(value: &Measure) i32 { value.measure() }
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "trait_object".into(),
        series: "1".into(),
        exports: vec!["measure".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let error = provider
        .database()
        .library_interface(&selection)
        .expect("query trait-object library interface")
        .expect_err("trait objects must remain outside the closed export ABI");
    assert!(error.contains(
        "library export `measure` parameter 1 contains a trait object, which has no stable native table contract"
    ));
}

#[test]
fn library_exports_identify_nested_trait_object_entries_before_publication() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
trait Measure { fun measure(&self) i32; }
pub struct Holder { value: &Measure }
pub fun measure(value: Holder) i32 { value.value.measure() }
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "nested_trait_object".into(),
        series: "1".into(),
        exports: vec!["measure".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let error = provider
        .database()
        .library_interface(&selection)
        .expect("query nested trait-object library interface")
        .expect_err("nested trait objects must remain outside the closed export ABI");
    assert!(error.contains(
        "library export `measure` parameter 1 contains a trait object, which has no stable native table contract"
    ));
}

#[test]
fn library_exports_record_pointer_effects_without_callback_parameters() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
extern fun retain(context: &mut opaque) ();
pub fun forward(context: &mut opaque) () {
    retain(context)
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "pointer_effects".into(),
        series: "1".into(),
        exports: vec!["forward".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query pointer-effect library interface")
        .expect("publish pointer-effect library interface");

    assert_eq!(interface.exports[0].effects.retained_parameters, vec![0]);
}

#[test]
fn library_exports_record_target_layout_and_field_offsets() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub struct Pair { first: i8, second: i32 }
pub fun pair(value: Pair) Pair { value }
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "layout".into(),
        series: "1".into(),
        exports: vec!["pair".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query layout library interface")
        .expect("publish layout library interface");
    let layout = interface.exports[0].parameters[0].layout();
    assert_eq!((layout.size, layout.align), (8, 4));
    assert_eq!(
        layout
            .fields
            .iter()
            .map(|field| (field.name.as_str(), field.offset))
            .collect::<Vec<_>>(),
        vec![("second", 0), ("first", 4)]
    );
}

#[test]
fn closed_payload_enum_exports_preserve_tags_layout_and_source_free_types() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub enum Event: i16 {
    Empty = -4,
    Pair(u8, i32),
    Named { flag: bool, count: u32 } = 12,
    Last,
}

pub fun keep_event(value: Event) Event { value }
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "events".into(),
        series: "1".into(),
        exports: vec!["keep_event".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query closed enum library interface")
        .expect("publish closed enum export");
    let value = &interface.exports[0].parameters[0];
    assert_eq!(value.spelling(), "Event");
    let layout = value.layout();
    assert_eq!((layout.size, layout.align), (12, 4));
    assert_eq!(
        layout.tag.as_ref().map(|tag| (tag.size, tag.align)),
        Some((2, 2))
    );
    assert_eq!(layout.payload_offset, Some(4));
    assert_eq!(
        layout
            .variants
            .iter()
            .map(|variant| (
                variant.name.as_str(),
                variant.tag.negative,
                variant.tag.low,
                variant.payload.size,
                variant.payload.align,
                variant
                    .fields
                    .iter()
                    .map(|field| (field.name.as_str(), field.offset))
                    .collect::<Vec<_>>(),
            ))
            .collect::<Vec<_>>(),
        vec![
            ("Empty", true, 4, 0, 1, vec![]),
            ("Pair", true, 3, 8, 4, vec![("0", 0), ("1", 4)]),
            ("Named", false, 12, 8, 4, vec![("flag", 0), ("count", 4)]),
            ("Last", false, 13, 0, 1, vec![]),
        ]
    );

    let declarations = interface
        .records()
        .expect("collect closed nominal declarations")
        .values()
        .map(|declaration| format!("pub {declaration}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(declarations.contains("pub enum Event: i16"));
    assert!(declarations.contains("Pair(u8, i32) = -3"));
    assert!(declarations.contains("Named { flag: bool, count: u32 } = 12"));

    let client = fixture::LoadedProgramFixture::new(
        "client.nia",
        &format!("{declarations}\npub fun keep(value: Event) Event {{ value }}"),
    );
    let checked = client.database().check_program();
    assert!(
        checked
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.is_error()),
        "source-free enum declaration should compile: {:?}",
        checked.diagnostics
    );
}

#[test]
fn closed_enum_exports_reject_open_enums() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        "pub enum Open: u8 { Ready, _ }\npub fun ready(value: Open) Open { value }",
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "open_enum".into(),
        series: "1".into(),
        exports: vec!["ready".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let error = provider
        .database()
        .library_interface(&selection)
        .expect("query open enum library interface")
        .expect_err("open enums cannot have a closed variant contract");
    assert!(error.contains("unsupported library type"));
}

#[test]
fn address_free_nominal_parameters_do_not_acquire_effects_from_escape_analysis() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub struct Point { value: bool }
pub fun select_point(context: &mut opaque, point: Point) Point {
    point
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "plain_nominal_effects".into(),
        series: "1".into(),
        exports: vec!["select_point".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query plain-nominal library interface")
        .expect("publish plain-nominal library interface");

    let effects = &interface.exports[0].effects;
    assert!(effects.returned_value_parameters.is_empty());
    assert!(effects.returned_error_parameters.is_empty());
    assert!(effects.retained_parameters.is_empty());
    assert!(
        effects
            .returned_value_captured_address_parameters
            .is_empty()
    );
    assert!(
        effects
            .returned_error_captured_address_parameters
            .is_empty()
    );
    assert!(effects.retained_captured_address_parameters.is_empty());
}

#[test]
fn library_exports_record_integer_parameters_converted_to_pointers() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun from_address(address: usize) &mut opaque {
    address as &mut opaque
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "integer_pointer_effects".into(),
        series: "1".into(),
        exports: vec!["from_address".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query integer-to-pointer library interface")
        .expect("publish integer-to-pointer library interface");

    assert_eq!(
        interface.exports[0].effects.returned_value_parameters,
        vec![0]
    );
}

#[test]
fn ordinary_integer_results_do_not_acquire_native_address_effects() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun identity(value: usize) usize { value }
pub fun compare(value: usize) bool { value == 0 }
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "plain_integer_effects".into(),
        series: "1".into(),
        exports: vec!["identity".into(), "compare".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query plain-integer library interface")
        .expect("publish plain-integer library interface");

    for export in interface.exports {
        assert_eq!(
            export.effects,
            nia_package_metadata::library::ExportEffects::default()
        );
    }
}

#[test]
fn library_exports_record_integer_parameters_crossing_unknown_calls() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
extern fun retain_and_reify_address(value: usize) &mut opaque;
pub fun forward_address_bits(value: usize) &mut opaque {
    retain_and_reify_address(value)
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "integer_retention_effects".into(),
        series: "1".into(),
        exports: vec!["forward_address_bits".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query integer-retention library interface")
        .expect("publish integer-retention library interface");

    assert_eq!(
        interface.exports[0].effects.returned_value_parameters,
        vec![0]
    );
    assert_eq!(interface.exports[0].effects.retained_parameters, vec![0]);
}

#[test]
fn native_effects_converge_across_integer_callback_loops_and_recursion() {
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
fun walk(step: &fun(usize) usize, value: usize, remaining: usize) usize {
    if remaining == 0 { return value; }
    walk(step, step(value), remaining - 1)
}
pub fun repeat(step: &fun(usize) usize, address: &mut opaque, count: usize) &mut opaque {
    let mut bits = address as usize;
    let mut i: usize = 0;
    while i < count {
        bits = step(bits);
        i += 1;
    }
    walk(step, bits, count) as &mut opaque
}
"#,
    );
    let selection = nia_package_metadata::library::Selection {
        publisher: "acme".into(),
        name: "callback_loops".into(),
        series: "1".into(),
        exports: vec!["repeat".into()],
        templates: Vec::new(),
        lifecycle: None,
        linkage: nia_package_metadata::library::Linkage::Shared,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .expect("query recursive effects")
        .expect("publish recursive effects");
    let effects = &interface.exports[0].effects;
    assert_eq!(effects.returned_value_parameters, [1]);
    assert_eq!(effects.retained_parameters, [1]);
    assert!(effects.returned_error_parameters.is_empty());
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
        lifecycle: None,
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
        &interface.nominals,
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
        lifecycle: None,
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
        &interface.nominals,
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
        lifecycle: None,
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
        &interface.nominals,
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
        lifecycle: None,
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
        &interface.nominals,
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
        lifecycle: None,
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

#[test]
fn template_nominal_slots_follow_declarations_and_canonicalize_aliases() {
    use nia_package_metadata::library::{
        Linkage, Selection,
        template::{Binder, Op},
    };
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub struct Pair[N:usize,T] { items:[T;N], tag:i32 }
type Alias[T] = Pair[2,T];
pub struct Unused { a:bool }
pub fun make[T](values:[T;2], key:i32) Alias[T] { Pair[2,T] { tag:key, items:values } }
pub fun read[T](value:Pair[2,T]) i32 { value.tag }
"#,
    );
    let mut selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["read".into(), "make".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let db = provider.database();
    let interface = db.library_interface(&selection).unwrap().unwrap();
    selection.templates.reverse();
    let reversed = db.library_interface(&selection).unwrap().unwrap();
    assert_eq!(interface, reversed);
    assert_eq!(interface.nominals.len(), 1);
    let decl = &interface.nominals[0];
    assert_eq!(decl.name, "Pair");
    assert_eq!(decl.binders, [Binder::Usize, Binder::Type]);
    let nia_package_metadata::library::template::NominalKind::Struct { fields } = &decl.kind else {
        panic!()
    };
    assert_eq!(fields[0].name, "items");
    assert_eq!(
        fields[0].ty,
        [Op::Param { index: 1 }, Op::Constant { index: 0 }, Op::Array]
    );
    let make = &interface.templates[0];
    let read = &interface.templates[1];
    assert_eq!(
        make.result,
        [
            Op::Literal { value: 2 },
            Op::Param { index: 0 },
            Op::NominalType { slot: 0 }
        ]
    );
    assert_eq!(read.parameters[0], make.result);
    assert_eq!(&make.body[..3], make.result);
    assert_eq!(
        &make.body[3..],
        [
            Op::Argument { index: 1 },
            Op::Argument { index: 0 },
            Op::StructLiteral {
                slot: 0,
                fields: vec![1, 0]
            }
        ]
    );
    assert_eq!(
        read.body,
        [
            Op::Argument { index: 0 },
            Op::StructField { slot: 0, index: 1 }
        ]
    );
}

#[test]
fn enum_template_records_preserve_variant_and_binding_identity() {
    use nia_package_metadata::library::{
        EnumPayload, EnumTag, Linkage, Scalar, Selection,
        template::{NominalKind, Op, Pattern},
    };
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub enum Pick[T]:i16 { Skip = -7, Use { key:i32, value:T } = 300 }
pub fun make[T](x:T,k:i32) Pick[T] { .Use { value:x, key:k } }
pub fun read[T](x:Pick[T],y:T) T { match x { .Use { value:v, key:_ } => v, _ => y, } }
"#,
    );
    let selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["make".into(), "read".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .unwrap()
        .unwrap();
    assert_eq!(interface.nominals.len(), 1);
    let NominalKind::Enum { backing, variants } = &interface.nominals[0].kind else {
        panic!()
    };
    assert_eq!(*backing, Scalar::I16);
    assert_eq!(
        variants[0].declaration.tag,
        EnumTag {
            negative: true,
            high: 0,
            low: 7
        }
    );
    assert_eq!(
        variants[1].declaration.tag,
        EnumTag {
            negative: false,
            high: 0,
            low: 300
        }
    );
    assert_eq!(
        variants[1].declaration.payload,
        EnumPayload::Named {
            fields: vec!["key".into(), "value".into()]
        }
    );
    assert_eq!(
        variants[1].types,
        [
            vec![Op::Primitive { ty: Scalar::I32 }],
            vec![Op::Param { index: 0 }]
        ]
    );
    assert_eq!(
        interface.templates[0].body,
        [
            Op::Param { index: 0 },
            Op::NominalType { slot: 0 },
            Op::Argument { index: 1 },
            Op::Argument { index: 0 },
            Op::EnumVariant {
                slot: 0,
                variant: 1
            }
        ]
    );
    assert_eq!(
        interface.templates[1].body,
        [
            Op::Argument { index: 0 },
            Op::Match { slot: 0 },
            Op::Arm {
                pattern: Pattern::Variant {
                    index: 1,
                    bindings: vec![false, true]
                }
            },
            Op::Argument { index: 2 },
            Op::Arm {
                pattern: Pattern::Wildcard {}
            },
            Op::Argument { index: 1 },
            Op::EndMatch
        ]
    );
}

#[test]
fn block_bindings_extend_only_their_lexical_prefix() {
    use nia_package_metadata::library::{Linkage, Selection, template::Op};
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun choose[T](flag:bool,x:T,y:T) T {
    let first = x;
    if flag { let result = first; result } else { let result = y; result }
}
"#,
    );
    let selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["choose".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .unwrap()
        .unwrap();
    let ty = Op::Param { index: 0 };
    let arg = |index| Op::Argument { index };
    assert_eq!(
        interface.templates[0].body,
        [
            Op::Block,
            ty.clone(),
            arg(1),
            Op::Let { mutable: false },
            arg(0),
            Op::Block,
            ty.clone(),
            arg(3),
            Op::Let { mutable: false },
            arg(4),
            Op::EndBlock,
            Op::Block,
            ty,
            arg(2),
            Op::Let { mutable: false },
            arg(4),
            Op::EndBlock,
            Op::IfElse,
            Op::EndBlock
        ]
    );
}

#[test]
fn assignment_preserves_the_order_of_place_indices_and_rhs() {
    use nia_package_metadata::library::{Linkage, Selection, template::Op};
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun choose[T](xs:[T;2],i:usize,y:T) T where T:Sized {
    let mut copy=xs;
    copy[i]=y;
    copy[i]
}
"#,
    );
    let selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["choose".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .unwrap()
        .unwrap();
    let ty = Op::Param { index: 0 };
    let arg = |index| Op::Argument { index };
    assert_eq!(
        interface.templates[0].body,
        [
            Op::Block,
            ty,
            Op::Literal { value: 2 },
            Op::Array,
            arg(0),
            Op::Let { mutable: true },
            arg(3),
            arg(1),
            Op::Index,
            arg(2),
            Op::Assign,
            arg(3),
            arg(1),
            Op::Index,
            Op::EndBlock
        ]
    );
}

#[test]
fn loop_body_owns_its_lexical_prefix_and_exit() {
    use nia_package_metadata::library::{Linkage, Selection, template::Op};
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun choose[T](flag:bool,x:T) T {
    while flag {
        let copy=x;
        if flag { return copy; }
        break;
    }
    x
}
"#,
    );
    let selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["choose".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .unwrap()
        .unwrap();
    let arg = |index| Op::Argument { index };
    assert_eq!(
        interface.templates[0].body,
        [
            Op::Block,
            arg(0),
            Op::While,
            Op::Param { index: 0 },
            arg(1),
            Op::Let { mutable: false },
            arg(0),
            Op::Block,
            arg(2),
            Op::Return,
            Op::EndBlock,
            Op::Tuple { fields: 0 },
            Op::IfElse,
            Op::Statement,
            Op::Break,
            Op::EndLoop,
            arg(1),
            Op::EndBlock
        ]
    );
}

#[test]
fn defer_captures_the_prefix_at_registration_before_shadowing() {
    use nia_package_metadata::library::{Linkage, Selection, template::Op};
    let provider = fixture::LoadedProgramFixture::new(
        "provider.nia",
        r#"
pub fun choose[T](x:T,y:T) T {
    let mut v=x;
    {
        let amount=y;
        defer v=amount;
        let amount=x;
        v=amount;
    }
    v
}
"#,
    );
    let selection = Selection {
        publisher: "example".into(),
        name: "data".into(),
        series: "stable".into(),
        exports: vec![],
        templates: vec!["choose".into()],
        lifecycle: None,
        linkage: Linkage::Interface,
    };
    let interface = provider
        .database()
        .library_interface(&selection)
        .unwrap()
        .unwrap();
    let arg = |index| Op::Argument { index };
    let ty = Op::Param { index: 0 };
    assert_eq!(
        interface.templates[0].body,
        [
            Op::Block,
            ty.clone(),
            arg(0),
            Op::Let { mutable: true },
            Op::Block,
            ty.clone(),
            arg(1),
            Op::Let { mutable: false },
            Op::Block,
            arg(2),
            arg(3),
            Op::Assign,
            Op::Tuple { fields: 0 },
            Op::EndBlock,
            Op::Defer,
            ty,
            arg(0),
            Op::Let { mutable: false },
            arg(2),
            arg(4),
            Op::Assign,
            Op::Tuple { fields: 0 },
            Op::EndBlock,
            Op::Statement,
            arg(2),
            Op::EndBlock
        ]
    );
}
