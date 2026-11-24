// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn recursive_source_identities_are_stable_across_physical_relocation() {
    fn load_manifest(root: &Path, child_source: &str) -> SourceInputManifest {
        let source_dir = root.join("src");
        fs::create_dir_all(&source_dir).expect("create relocated source directory");
        fs::write(source_dir.join("main.nia"), "module child;")
            .expect("write relocated entry source");
        fs::write(source_dir.join("child.nia"), child_source)
            .expect("write relocated child source");
        let entry = SourcePath::with_identity(
            source_dir.join("main.nia").to_string_lossy(),
            "build-package:root:/src/main.nia",
        );
        let database = LoaderDatabase::new_for_test(
            LoadRequest::from_source_path(entry)
                .with_target(TargetConfig::parse("x86_64-unknown-linux").unwrap()),
        );

        assert_no_error_diagnostics(&database.load_program().expect("load relocated program"));
        database
            .source_input_manifest()
            .expect("collect relocated source manifest")
    }

    let first_root = temp_dir("recursive_source_identity_first");
    let second_root = temp_dir("recursive_source_identity_second");
    let changed_root = temp_dir("recursive_source_identity_changed");
    let first = load_manifest(&first_root, "fun value() i32 { 1 }");
    let second = load_manifest(&second_root, "fun value() i32 { 1 }");
    let changed = load_manifest(&changed_root, "fun value() i32 { 2 }");

    assert_eq!(
        first
            .sources()
            .iter()
            .map(|source| source.path.identity())
            .map(|identity| identity.normalized_path().to_string())
            .collect::<Vec<_>>(),
        [
            "build-package:root:/src/child.nia".to_string(),
            "build-package:root:/src/main.nia".to_string(),
        ]
    );
    assert_eq!(first, second);
    assert_eq!(first.fingerprint(), second.fingerprint());
    assert_ne!(first.fingerprint(), changed.fingerprint());
    assert!(
        first
            .sources()
            .iter()
            .zip(second.sources())
            .all(|(first, second)| first.path.as_str() != second.path.as_str())
    );
}

#[test]
fn source_input_manifest_represents_missing_recursive_sources() {
    let root = temp_dir("source_input_manifest_missing");
    let main = root.join("main.nia");
    fs::write(&main, "module child;").expect("write entry with missing child");
    let database = LoaderDatabase::new_for_test(test_request(main.to_string_lossy()));

    let program = database.load_program().expect("load missing-child program");
    assert!(has_error_diagnostics(&program.diagnostics));
    let manifest = database
        .source_input_manifest()
        .expect("collect missing-child source manifest");

    assert_eq!(manifest.sources().len(), 2);
    assert!(matches!(
        manifest.sources()[0].content,
        SourceInputContent::Missing
    ));
    assert!(matches!(
        manifest.sources()[1].content,
        SourceInputContent::Present { .. }
    ));
    assert_eq!(manifest.fingerprint(), None);
    let child = SourcePath::new(root.join("child.nia").to_string_lossy());
    assert!(
        database
            .consulted_sources()
            .unwrap()
            .contains(child.as_str())
    );
}

#[test]
fn loader_query_registry_covers_all_declared_query_contracts() {
    let descriptors = crate::loader_query_registry()
        .expect("create loader query registry")
        .descriptors();

    assert_eq!(descriptors.len(), 25);
    assert!(
        descriptors
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    assert!(descriptors.iter().all(|descriptor| {
        let expected_fingerprint = match descriptor.name {
            "source_status" => nia_query::QueryFingerprintPolicy::StableValue,
            "module_source_id"
            | "source_module_id"
            | "loader_public_surface_module_facts"
            | "provider_demands"
            | "module_graph"
            | "module_graph_revision"
            | "initial_module_graph"
            | "graph_module_declarations"
            | "trait_provider_modules"
            | "module_declarations"
            | "module_facade_facts"
            | "provider_summary"
            | "loader_active_module_item_tree_fact"
            | "loader_module_item_tree_fact"
            | "loader_module_origins_fact"
            | "loader_module_parse_errors_fact"
            | "loader_module_using_imports_fact" => {
                nia_query::QueryFingerprintPolicy::SemanticValue
            }
            _ => nia_query::QueryFingerprintPolicy::None,
        };
        let expected_provider = if descriptor.name == "syntax_module" {
            nia_query::QueryProviderPolicy::KeyExecuteOrPublished
        } else {
            nia_query::QueryProviderPolicy::KeyExecute
        };
        descriptor.context_type == std::any::type_name::<LoaderContext>()
            && descriptor.provider == expected_provider
            && descriptor.fingerprint == expected_fingerprint
            && descriptor.storage == nia_query::QueryStoragePolicy::CacheOwnedArc
    }));
}

#[test]
fn source_status_tracks_missing_and_present_revisions() {
    let sources = SourceDatabase::new();
    let main = SourcePath::new("main.nia");
    let source_id = sources.id_for_path(&main).expect("allocate source id");
    let db = registered_query_db(test_loader_context(
        main.clone(),
        ModuleMap::default(),
        sources.clone(),
    ));

    let missing = db.expect_get(SourceStatusQuery(source_id));
    assert_eq!(*missing, SourceStatus::Missing);
    let file = sources
        .set_source(main, "fun main() i32 { 0 }")
        .expect("store source");
    db.invalidate(SourceTextQuery(source_id))
        .expect("invalidate source text");
    let present = db.expect_get(SourceStatusQuery(source_id));

    assert!(!Arc::ptr_eq(&missing, &present));
    assert_eq!(*present, SourceStatus::Present(file.version()));
}

#[test]
fn source_products_propagate_unknown_source_query_failures() {
    let sources = SourceDatabase::new();
    let main = SourcePath::new("main.nia");
    let db = registered_query_db(test_loader_context(main, ModuleMap::default(), sources));
    let unknown = SourceId::isolated();

    for error in [
        db.get(SourceStatusQuery(unknown))
            .expect_err("unknown source status must fail"),
        db.get(LoadedModuleQuery(unknown))
            .expect_err("unknown loaded module must propagate its source failure"),
    ] {
        assert!(matches!(error, nia_query::QueryError::InvalidInput { .. }));
    }
}

#[test]
fn source_updates_remove_old_revision_owners_and_detach_external_snapshot() {
    let sources = SourceDatabase::new();
    let main = SourcePath::new("main.nia");
    let first_file = sources
        .set_source(main.clone(), "fun main() i32 { 0 }")
        .expect("store first source");
    let database = LoaderDatabase::new_for_test(test_request(main.as_str()).with_sources(sources));
    assert_no_error_diagnostics(&database.load_program().expect("initial program load"));
    let first_version = first_file.version();
    let old_parsed = database
        .db
        .expect_get(parsed_module_query(&database.db, &main));
    let old_item_span = old_parsed.semantic.item_tree.items[0].span;
    let old_item_id = old_parsed
        .semantic
        .origins
        .node_id(nia_node_id::SyntaxKind::Item, old_item_span)
        .expect("first revision item node id");
    let old_item_locator = old_parsed
        .semantic
        .origins
        .locator(nia_node_id::SyntaxKind::Item, old_item_span)
        .expect("first revision item locator");
    database
        .db
        .expect_get(module_declarations_query(&database.db, &main));
    database
        .db
        .expect_get(provider_summary_query(&database.db, &main));
    database
        .db
        .expect_get(module_facade_facts_query(&database.db, &main));
    let initial_query_count = database.query_trace().expect("query trace").queries.len();
    let initial_node_count = database.db.context().node_store.len();
    assert_eq!(database.db.context().node_store.active_revision_count(), 1);

    let mut latest_version = first_version;
    for revision in 1..=100 {
        let file = database
            .set_source(main.as_str(), format!("fun main() i32 {{ {revision} }}"))
            .expect("replace source");
        latest_version = file.version();
        assert_no_error_diagnostics(&database.load_program().expect("updated program load"));
        database
            .db
            .expect_get(parsed_module_query(&database.db, &main));
        database
            .db
            .expect_get(module_declarations_query(&database.db, &main));
        database
            .db
            .expect_get(provider_summary_query(&database.db, &main));
        database
            .db
            .expect_get(module_facade_facts_query(&database.db, &main));
        assert_eq!(database.db.context().node_store.active_revision_count(), 1);
        assert_eq!(database.db.context().node_store.len(), initial_node_count);
    }

    let trace = database.query_trace().expect("query trace");
    assert_eq!(trace.queries.len(), initial_query_count);
    for name in [
        "parsed_module",
        "syntax_module",
        "module_declarations",
        "provider_summary",
        "module_facade_facts",
    ] {
        let queries = trace
            .queries
            .iter()
            .filter(|query| query.frame.name == name)
            .collect::<Vec<_>>();
        assert_eq!(queries.len(), 1, "{name}: {queries:?}");
        if matches!(name, "parsed_module" | "syntax_module") {
            assert!(
                queries[0]
                    .frame
                    .key
                    .contains(&format!("revision: {:?}", latest_version.revision)),
                "{}",
                queries[0].frame.key
            );
        }
    }
    assert_eq!(old_parsed.semantic.source_version, first_version);
    assert_eq!(old_parsed.semantic.item_tree.items.len(), 1);
    assert_eq!(database.db.context().node_store.locator(old_item_id), None);
    assert_eq!(
        old_parsed
            .semantic
            .origins
            .locator(nia_node_id::SyntaxKind::Item, old_item_span),
        Some(old_item_locator)
    );
}

#[test]
fn provider_add_and_reset_keep_graph_revision_storage_bounded() {
    let sources = SourceDatabase::new();
    let main = SourcePath::new("main.nia");
    sources
        .set_source(main.clone(), "fun main() i32 { 0 }")
        .expect("store source");
    let database = LoaderDatabase::new_for_test(test_request(main.as_str()).with_sources(sources));
    let initial_graph = database.db.expect_get(crate::graph::ModuleGraphQuery);
    let initial_entry = initial_graph.semantic.entry();

    for revision in 1..=100 {
        assert_eq!(
            database
                .update_provider_demands([ProviderDemand {
                    source_path: main.clone(),
                    request: nia_compiler_query::ProviderRequest::Method {
                        target_type_name: None,
                        target_package: nia_symbol::known::STD,
                        target_module_segments: Vec::new(),
                        method_name: Some(sym(&format!("missing_{revision}"))),
                    },
                }])
                .expect("provider graph update"),
            ProviderGraphUpdate::Stable
        );
        assert_eq!(
            database
                .db
                .context()
                .provider_facts
                .retained_transition_count(),
            0
        );
        assert_eq!(
            database
                .query_trace()
                .expect("query trace")
                .queries
                .iter()
                .filter(|query| query.frame.name == "module_graph_revision")
                .count(),
            1
        );

        database
            .set_source(main.as_str(), format!("fun main() i32 {{ {revision} }}"))
            .expect("replace source");
        let graph = database.db.expect_get(crate::graph::ModuleGraphQuery);
        assert_eq!(
            graph
                .semantic
                .get(graph.semantic.entry())
                .map(|node| &node.path),
            Some(&main)
        );
        assert_eq!(
            database
                .query_trace()
                .expect("query trace")
                .queries
                .iter()
                .filter(|query| query.frame.name == "module_graph_revision")
                .count(),
            1
        );
    }

    assert_eq!(initial_graph.semantic.entry(), initial_entry);
    assert_eq!(
        initial_graph
            .semantic
            .get(initial_graph.semantic.entry())
            .map(|node| &node.path),
        Some(&main)
    );
    assert_eq!(initial_graph.semantic.modules().count(), 1);
}

#[test]
fn compiler_loader_roots_record_cross_database_dependencies() {
    let sources = SourceDatabase::new();
    sources
        .set_source(SourcePath::new("main.nia"), "fun main() i32 { 0 }")
        .expect("store source");
    let loader = LoaderDatabase::new_for_test(test_request("main.nia").with_sources(sources));
    let compiler = CompilerDatabase::new(CompileRequest::new(loader.clone()))
        .expect("create compiler database");
    assert!(compiler.query_session().ptr_eq(&loader.query_session()));

    let checked = compiler.check_program().expect("compiler check");
    compiler.analyze_entry_program().expect("entry analysis");
    let _ = compiler.provider_fact_revision();

    assert!(!has_error_diagnostics(&checked.diagnostics));
    let trace = compiler.query_trace().expect("query trace");
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "loaded_modules" && dependency.to.name == "module_graph"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "program_load_diagnostics"
            && dependency.to.name == "load_diagnostics"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "module_path" && dependency.to.name == "module_graph"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "module_source_version" && dependency.to.name == "source_status"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "extension_provider_summary"
            && dependency.to.name == "provider_summary"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "module_item_tree_input"
            && dependency.to.name == "loader_module_item_tree_fact"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "signature_item_tree"
            && dependency.to.name == "loader_active_module_item_tree_fact"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "signature_item_tree" && dependency.to.name == "module_source_id"
    }));
    assert!(!trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "signature_item_tree" && dependency.to.name == "module_graph"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "module_origins"
            && dependency.to.name == "loader_module_origins_fact"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "module_parse_errors"
            && dependency.to.name == "loader_module_parse_errors_fact"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "public_surface_module_facts"
            && dependency.to.name == "loader_public_surface_module_facts"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "provider_fact_worklist" && dependency.to.name == "provider_demands"
    }));
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "executable_fact_epoch"
            && dependency.to.name == "source_grammar_revision"
    }));
}

#[test]
fn dependency_signature_edit_invalidates_checked_callers() {
    let root = temp_dir("dependency_signature_edit_invalidates_checked_callers");
    let main = root.join("main.nia");
    let dependency = root.join("dep.nia");
    write(&main, "using dep;\nfun main() i32 { dep::value() }\n");
    let original = "pub fun value() i32 { 42 }\n";
    write(&dependency, original);
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dependency.to_string_lossy()))
        .unwrap();
    let loader = LoaderDatabase::new_for_test(
        test_request(main.to_string_lossy()).with_module_map(module_map),
    );
    let compiler = CompilerDatabase::new(CompileRequest::new(loader.clone())).unwrap();
    let analyzed = compiler.analyze_entry_program().unwrap();
    assert!(!has_error_diagnostics(&analyzed.diagnostics));
    let graph = loader.module_graph().unwrap();
    let grammar = loader.source_grammar_revision().unwrap();

    loader
        .set_source(
            dependency.to_string_lossy(),
            format!("// comment\n{original}"),
        )
        .unwrap();
    assert_eq!(loader.source_grammar_revision().unwrap(), grammar);
    assert!(loader.module_graph().unwrap().ptr_eq(&graph));
    assert!(!has_error_diagnostics(
        &compiler.analyze_entry_program().unwrap().diagnostics
    ));

    loader
        .set_source(
            dependency.to_string_lossy(),
            "pub fun value() bool { true }\n",
        )
        .unwrap();
    assert_ne!(loader.source_grammar_revision().unwrap(), grammar);
    let cancel = nia_query::CancellationToken::default();
    cancel.cancel();
    assert!(matches!(
        compiler.analyze_entry_program_with_cancellation(Some(&cancel)),
        Err(nia_query::QueryError::Canceled),
    ));
    let edited = compiler.analyze_entry_program().unwrap();
    assert!(has_error_diagnostics(&edited.diagnostics));

    loader
        .set_source(dependency.to_string_lossy(), original)
        .unwrap();
    assert!(!has_error_diagnostics(
        &compiler.analyze_entry_program().unwrap().diagnostics
    ));
}
