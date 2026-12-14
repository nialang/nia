// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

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
    let generated =
        nia_package_metadata::library::template::bindings(&interface.templates, &interface.traits)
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
