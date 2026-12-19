// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_package_metadata::library::{
    ArtifactPaths, Export, Interface, NativeDependency, Scalar, Value, ValuePart,
};
use nia_test_support::test_dir;
use std::fs;

fn package(root: &Path, name: &str, children: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    let selection = root.join("exports.toml");
    fs::write(&selection, format!("publisher='example'\nname='{name}'\nseries='stable'\nlinkage='static'\nexports=['answer']\n")).unwrap();
    let library = Library::declaration(&selection, TargetConfig::host().unwrap(), |selection| {
        Ok(Interface {
            publisher: selection.publisher.clone(),
            name: selection.name.clone(),
            series: selection.series.clone(),
            exports: vec![Export {
                name: "answer".into(),
                parameters: vec![],
                result: Value::try_from(vec![ValuePart::Scalar { ty: Scalar::I32 }])?,
                effects: Default::default(),
            }],
            templates: vec![],
            traits: vec![],
        })
    })
    .unwrap();
    let ArtifactPaths::Static { archive } = library.artifact_paths(root) else {
        unreachable!()
    };
    fs::write(archive, name).unwrap();
    library
        .seal_with_dependencies(
            root,
            children
                .iter()
                .map(|(alias, child)| {
                    let identity = identity(child);
                    let bucket = blake3::hash(identity.as_bytes()).to_hex();
                    NativeDependency {
                        alias: alias.to_string(),
                        identity,
                        index_path: format!("dependencies/{bucket}/interface.nialib"),
                        requirements: None,
                    }
                })
                .collect(),
        )
        .unwrap();
    root.join("interface.nialib")
}

fn identity(name: &str) -> String {
    format!("example.{name}.stable.{}", nia_compat::PROTOCOL_EPOCH)
}

fn child_root(root: &Path, child: &str) -> PathBuf {
    root.join("dependencies")
        .join(blake3::hash(identity(child).as_bytes()).to_hex().as_str())
}

fn mapping(index: &Path) -> ModuleMap {
    let mut map = ModuleMap::new();
    map.try_insert("parent", SourcePath::new(index.to_string_lossy()))
        .unwrap();
    map
}

#[test]
fn cycle_fails_before_opening_the_back_edge_or_changing_bindings() {
    let root = test_dir("library-cycle");
    let index = package(&root, "parent", &[("child", "child")]);
    package(&child_root(&root, "child"), "child", &[("back", "parent")]);
    let mut map = mapping(&index);
    let before = map.clone();
    let error = Imports::resolve(&mut map, vec![], TargetConfig::host().unwrap())
        .err()
        .unwrap();
    assert!(
        error.contains("cyclic native library") && error.contains("parent -> child -> back"),
        "{error}"
    );
    assert_eq!(map, before);
}

#[test]
fn each_route_counts_toward_the_visit_limit_but_shares_one_owner() {
    let root = test_dir("library-routes");
    let index = package(&root, "parent", &[("left", "child"), ("right", "child")]);
    package(&child_root(&root, "child"), "child", &[]);
    let target = TargetConfig::host().unwrap();
    let parent = open(&index, target).unwrap();
    let mut resolver = Resolver {
        visits: query::MAX_DEPENDENCY_VISITS - 1,
        ..Resolver::default()
    };
    let error = resolver.walk(&parent, &index, "parent").unwrap_err();
    assert!(
        error.contains("visit limit") && error.contains("parent -> right"),
        "{error}"
    );
    let mut map = mapping(&index);
    let imports = Imports::resolve(&mut map, vec![], target).unwrap();
    assert_eq!(imports.0.len(), 2);
    assert_eq!(map.get("left"), map.get("right"));
    assert_eq!(imports.0[1].aliases.len(), 2);
    assert_eq!(imports.0[1].copies.len(), 1);
}
