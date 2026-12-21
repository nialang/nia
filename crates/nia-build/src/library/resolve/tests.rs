// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_package_metadata::library::{
    ArtifactPaths, Export, Interface, NativeDependency, Scalar, Value, ValuePart, query,
};
use nia_test_support::test_dir;
use std::fs;

fn package(root: &Path, name: &str, children: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    let selection = root.join("exports.toml");
    fs::write(&selection, format!("publisher='example'\nname='{name}'\nseries='stable'\nlinkage='static'\nexports=['answer']\n")).unwrap();
    let (library, _) = Library::declaration(
        &selection,
        TargetConfig::host().unwrap(),
        false,
        |selection| {
            Ok(Interface {
                publisher: selection.publisher.clone(),
                name: selection.name.clone(),
                series: selection.series.clone(),
                exports: vec![Export {
                    name: "answer".into(),
                    parameters: vec![],
                    result: Value::for_target(
                        TargetConfig::host().unwrap(),
                        vec![ValuePart::Scalar { ty: Scalar::I32 }],
                    )?,
                    effects: Default::default(),
                }],
                templates: vec![],
                traits: vec![],
                nominals: vec![],
            })
        },
    )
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
    let output = root.join("client");
    let roots = BTreeMap::from([(identity("child"), vec!["answer".into()])]);
    imports
        .persist_client_requirements(&output, &roots)
        .unwrap();
    let left = super::super::requirements_path(&output, "left");
    let right = super::super::requirements_path(&output, "right");
    assert_eq!(fs::read(left).unwrap(), fs::read(&right).unwrap());
    fs::write(&right, b"truncated").unwrap();
    assert!(imports.validate_client_requirements(&output).is_err());
    fs::remove_file(&right).unwrap();
    assert!(imports.validate_client_requirements(&output).is_ok());
    fs::create_dir(&right).unwrap();
    let error = imports.validate_client_requirements(&output).unwrap_err();
    assert!(
        error.contains("regular file") && error.contains("right"),
        "{error}"
    );
    #[cfg(unix)]
    {
        fs::remove_dir(&right).unwrap();
        std::os::unix::fs::symlink(root.join("missing"), &right).unwrap();
        assert!(imports.validate_client_requirements(&output).is_err());
    }
}

#[test]
fn matching_child_bytes_still_require_each_incoming_contract() {
    let root = test_dir("library-contract-routes");
    let index = package(&root, "parent", &[("left", "child"), ("right", "child")]);
    let child = package(&child_root(&root, "child"), "child", &[]);
    let target = TargetConfig::host().unwrap();
    let parent = Library::open(&index, target).unwrap();
    let mut edges = parent.dependencies().to_vec();
    let mut prior = Library::open(&child, target).unwrap().library;
    prior.interface.exports[0].name = "previous".into();
    edges[1].requirements = Some(prior.requirements(&["previous"]).unwrap());
    parent.library.seal_with_dependencies(&root, edges).unwrap();
    let error = Imports::resolve(&mut mapping(&index), vec![], target)
        .err()
        .unwrap();
    assert!(
        error.contains("parent -> right") && error.contains("missing required export `previous`"),
        "{error}"
    );
}

// Construct the logical DAG directly. Missing native files make the first
// attempted copy observable without materializing an exponential tree.
fn planned_graph(root: &Path, levels: usize, fanout: usize) -> Imports {
    let mut resolver = Resolver::default();
    for level in 0..levels {
        let name = format!("level{level:02}");
        let child = format!("level{:02}", level + 1);
        let second = format!("other{level:02}");
        let mut edges = Vec::new();
        if fanout > 0 && level + 1 < levels {
            edges.push((child.as_str(), child.as_str()));
            if fanout == 2 {
                edges.push((second.as_str(), child.as_str()));
            }
        }
        let dir = root.join(&name);
        let index = package(&dir, &name, &edges);
        let import = open(&index, TargetConfig::host().unwrap()).unwrap();
        let ArtifactPaths::Static { archive } = import.library.artifact_paths(&dir) else {
            unreachable!()
        };
        fs::remove_file(archive).unwrap();
        resolver
            .register(
                &name,
                &index,
                &name,
                &import,
                Binding::Linked,
                level == 0 || fanout == 0,
            )
            .unwrap();
    }
    Resolver::link_order(resolver.nodes).unwrap()
}

fn staging_error(root: &Path, imports: &Imports, promoted: &[&str]) -> String {
    let output = root.join("output");
    let roots = promoted
        .iter()
        .map(|name| (identity(name), vec!["answer".into()]))
        .collect();
    let error = imports
        .bundle_dependencies(&output, &roots, &imports.0[0].import.library)
        .err()
        .unwrap();
    assert!(!output.exists());
    error
}

#[test]
fn publication_counts_the_new_edge_before_copying_any_packages() {
    let root = test_dir("library-depth");
    let imports = planned_graph(&root, query::MAX_DEPENDENCY_DEPTH + 1, 1);
    let error = staging_error(&root, &imports, &[]);
    assert!(
        error.contains("nesting limit")
            && error.contains("level00 -> level01")
            && error.contains("level32"),
        "{error}"
    );
    let mut allowed = imports;
    allowed.0.remove(0);
    allowed.0[0].declared = true;
    let error = staging_error(&root, &allowed, &[]);
    assert!(error.contains("cannot package dependency"), "{error}");
}

#[test]
fn publication_counts_promoted_roots_and_repeated_descendants_before_copying() {
    let root = test_dir("library-visits");
    // Sixteen levels with two routes to every child consume 65,535
    // visits. A promoted leaf fits exactly, its parent does not.
    let imports = planned_graph(&root, 16, 2);
    let error = staging_error(&root, &imports, &["level15"]);
    assert!(error.contains("cannot package dependency"), "{error}");
    let error = staging_error(&root, &imports, &["level14"]);
    assert!(
        error.contains("visit limit") && error.contains("level14 -> level15"),
        "{error}"
    );
}

#[test]
fn publication_rejects_excess_direct_edges_before_copying() {
    let root = test_dir("library-width");
    let mut imports = planned_graph(&root, 257, 0);
    let error = staging_error(&root, &imports, &[]);
    assert!(error.contains("direct dependency limit"), "{error}");
    imports.0.pop();
    let error = staging_error(&root, &imports, &[]);
    assert!(error.contains("cannot package dependency"), "{error}");
}

#[test]
fn publication_reads_the_exact_mapped_index_and_rejects_a_late_replacement() {
    let root = test_dir("library-mapped-index");
    let index = package(&root, "source", &[]);
    let mapped = root.join("renamed.nialib");
    fs::copy(&index, &mapped).unwrap();
    let imports =
        Imports::resolve(&mut mapping(&mapped), vec![], TargetConfig::host().unwrap()).unwrap();
    let library = &imports.0[0].import.library;
    let output = root.join("output");
    fs::write(&mapped, b"changed after resolution").unwrap();
    let error = imports
        .bundle_dependencies(&output, &BTreeMap::new(), library)
        .err()
        .expect("must not silently use the unchanged sibling index");
    assert!(error.contains("library index changed"), "{error}");
    assert!(!output.exists());
    fs::rename(&index, &mapped).unwrap();
    let bundle = imports
        .bundle_dependencies(&output, &BTreeMap::new(), library)
        .unwrap();
    assert_eq!(
        fs::read(output.join(&bundle.edges[0].index_path)).unwrap(),
        fs::read(mapped).unwrap()
    );
}
