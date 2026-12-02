use super::*;

#[test]
fn isolated_loader_reuses_syntax_only_for_matching_text() {
    let path = SourcePath::new("main.nia");
    let original = "fun main() i32 { value. }";
    let warm = LoaderDatabase::new_for_test(test_request(path.as_str()));
    let file = warm.set_source(path.as_str(), original).unwrap();
    let parsed = warm.source_syntax(file.version()).unwrap();
    assert!(!parsed.errors.is_empty());

    for (text, shares_structure) in [(original, true), ("fun main() i32 { 1 }", false)] {
        let probe = LoaderDatabase::new_for_test(
            test_request(path.as_str())
                .with_frontend_snapshot(warm.source_frontend_snapshot().unwrap()),
        );
        let source = probe.set_source(path.as_str(), text).unwrap();
        assert_ne!(file.version(), source.version());
        let result = probe.source_syntax(source.version()).unwrap();
        assert_eq!(
            *result,
            nia_syntax::parse(text, Some(source.version())).unwrap()
        );
        assert_eq!(
            result
                .tree
                .green_root()
                .shares_structure(parsed.tree.green_root()),
            shares_structure,
        );
    }
}

#[test]
fn isolated_loader_reuses_discovery_facts_for_matching_inputs() {
    let path = SourcePath::new("main.nia");
    let original = concat!(
        "pub module child;\n",
        "pub using dep::Widget;\n",
        "@[release] pub module release_only;\n",
        "pub trait Visible { fun display(&self) (); }\n",
        "@[release] extend i32 { fun optimized(&self) () {} }\n",
    );
    let warm = LoaderDatabase::new_for_test(test_request(path.as_str()));
    warm.set_source_path(path.clone(), original).unwrap();
    let original_declarations = warm
        .db
        .expect_get(module_declarations_query(&warm.db, &path));
    warm.db.expect_get(provider_summary_query(&warm.db, &path));
    let original_facade = warm
        .db
        .expect_get(module_facade_facts_query(&warm.db, &path));

    let snapshot = warm.source_frontend_snapshot().unwrap();
    let mut different_map = ModuleMap::new();
    different_map
        .insert("dep", SourcePath::new("dependency/root.nia"))
        .unwrap();
    for (text, request, expected_name, reuses_parsed, reuses_module_map_facts, map_changes_facts) in [
        (
            original,
            test_request(path.as_str()),
            "child",
            true,
            true,
            false,
        ),
        (
            "pub module replacement;",
            test_request(path.as_str()),
            "replacement",
            false,
            false,
            false,
        ),
        (
            original,
            test_request(path.as_str()).with_profile(BuildProfile::Release),
            "release_only",
            false,
            false,
            false,
        ),
        (
            original,
            test_request(path.as_str()).with_module_map(different_map),
            "child",
            true,
            false,
            true,
        ),
    ] {
        let probe = LoaderDatabase::new_for_test(request.with_frontend_snapshot(snapshot.clone()));
        probe.set_source_path(path.clone(), text).unwrap();
        let declarations = probe
            .db
            .expect_get(module_declarations_query(&probe.db, &path));
        probe
            .db
            .expect_get(provider_summary_query(&probe.db, &path));
        let facade = probe
            .db
            .expect_get(module_facade_facts_query(&probe.db, &path));
        let source_id = probe.sources.id_for_path(&path).unwrap();
        let method_names = queries::extension_function_names(&probe.db, source_id).unwrap();
        let method_names = method_names
            .into_iter()
            .map(|name| probe.db.context().symbols.resolve(name).unwrap())
            .collect::<Vec<_>>();
        let expected_methods: &[&str] = match expected_name {
            "release_only" => &["display", "optimized"],
            "replacement" => &[],
            _ => &["display"],
        };
        assert!(
            method_names
                .iter()
                .map(AsRef::as_ref)
                .eq(expected_methods.iter().copied())
        );
        assert!(
            declarations
                .semantic
                .declarations
                .iter()
                .any(|declaration| {
                    probe
                        .db
                        .context()
                        .symbols
                        .resolve(declaration.name)
                        .as_deref()
                        == Some(expected_name)
                })
        );
        if reuses_module_map_facts {
            assert_eq!(*declarations, *original_declarations);
            assert_eq!(
                facade.provider_source_paths(),
                original_facade.provider_source_paths()
            );
        } else if map_changes_facts {
            assert_ne!(*declarations, *original_declarations);
            assert_ne!(
                facade.provider_source_paths(),
                original_facade.provider_source_paths()
            );
        }
        assert_eq!(
            query_executions(&probe.query_trace().unwrap(), "parsed_module"),
            usize::from(!reuses_parsed),
        );
    }
}

#[test]
fn rejected_syntax_publication_does_not_commit_source_text() {
    let sources = SourceDatabase::new();
    let path = SourcePath::new("main.nia");
    let file = sources
        .set_source(path.clone(), "fun main() { 0 }")
        .unwrap();
    let loader = LoaderDatabase::new_for_test(test_request(path.as_str()).with_sources(sources));
    let original = loader.db.expect_get(SyntaxModuleQuery(file.version()));
    let next = SourceVersion {
        revision: file.revision.next().unwrap(),
        ..file.version()
    };
    // Occupy the target slot to exercise the publication failure before commit.
    let other = loader
        .sources
        .id_for_path(&SourcePath::new("other.nia"))
        .unwrap();
    loader
        .db
        .publish_shared(
            SyntaxModuleQuery(next),
            nia_syntax::parse("", Some(next)).unwrap(),
            &SourceTextQuery(other),
        )
        .unwrap();
    assert!(
        loader
            .set_source(path.as_str(), "fun main() { 1 }")
            .is_err()
    );
    let retained = loader.sources.source_for_path(&path).unwrap();
    assert_eq!(retained.version(), file.version());
    assert_eq!(retained.text, file.text);
    assert_eq!(
        *loader.db.expect_get(SyntaxModuleQuery(file.version())),
        *original
    );
    loader.db.retire(&SyntaxModuleQuery(next)).unwrap();
    let updated = loader
        .set_source(path.as_str(), "fun main() { 1 }")
        .unwrap();
    assert_eq!(updated.version(), next);
    assert_eq!(
        *loader.db.expect_get(SyntaxModuleQuery(next)),
        nia_syntax::parse(&updated.text, Some(next)).unwrap()
    );
}

#[test]
fn loader_edits_reuse_syntax_and_match_clean_lowering_through_recovery() {
    let sources = SourceDatabase::new();
    let path = SourcePath::new("main.nia");
    let text = "fun main() { before(); if flag { value[index]; } after(); } fun last() {}";
    let mut file = sources.set_source(path.clone(), text).unwrap();
    let loader = LoaderDatabase::new_for_test(test_request(path.as_str()).with_sources(sources));
    let original = loader.db.expect_get(SyntaxModuleQuery(file.version()));
    let old_last = original
        .tree
        .green_root()
        .children()
        .iter()
        .rev()
        .find_map(|child| match child {
            nia_syntax::GreenElement::Node(node) => Some(node),
            _ => None,
        })
        .unwrap();
    let mut previous = "value[index]";
    for (index, replacement) in [
        "longer[Box[N]]",
        "",
        "value[index]",
        "a + b",
        "value[index]",
    ]
    .into_iter()
    .enumerate()
    {
        let start = if previous.is_empty() {
            file.text.find("{ ;").unwrap() + 2
        } else {
            file.text.find(previous).unwrap()
        };
        let edit = nia_syntax::TextEdit::replace(
            nia_span::Span::new(start, start + previous.len()),
            replacement,
        );
        file = if index % 2 == 0 {
            loader.edit_source(file.version(), &edit).unwrap()
        } else {
            loader
                .set_source(path.as_str(), edit.apply(&file.text).unwrap())
                .unwrap()
        };
        let incremental = loader.db.expect_get(SyntaxModuleQuery(file.version()));
        let clean = nia_syntax::parse(&file.text, Some(file.version())).unwrap();
        assert_eq!(*incremental, clean);
        let new_last = incremental
            .tree
            .green_root()
            .children()
            .iter()
            .rev()
            .find_map(|child| match child {
                nia_syntax::GreenElement::Node(node) => Some(node),
                _ => None,
            })
            .unwrap();
        assert!(old_last.shares_structure(new_last));
        let parsed = loader.db.expect_get(parsed_module_query(&loader.db, &path));
        let lowered = nia_parser::lower_module(
            &clean,
            &loader.db.context().node_store,
            loader.db.context().symbols.clone(),
        );
        assert_eq!(
            parsed.semantic.item_tree,
            ModuleItemTree::from_owned_module(lowered.module)
        );
        assert_eq!(parsed.semantic.parse_errors, lowered.errors);
        assert_eq!(parsed.semantic.origins, lowered.origins);
        let trace = loader.query_trace().unwrap();
        assert_eq!(
            trace
                .queries
                .iter()
                .filter(|query| query.frame.name == "syntax_module")
                .count(),
            1
        );
        assert!(
            trace
                .dependencies
                .iter()
                .any(|edge| edge.from.name == "syntax_module" && edge.to.name == "source_text")
        );
        previous = replacement;
    }
    assert_eq!(original.tree.full_text(), text);
    loader.invalidate_source(path.as_str()).unwrap();
    let rebuilt = loader.db.expect_get(SyntaxModuleQuery(file.version()));
    assert_eq!(
        *rebuilt,
        nia_syntax::parse(&file.text, Some(file.version())).unwrap()
    );
}

#[test]
fn body_edits_reuse_module_dependency_facts_with_current_spans() {
    let path = SourcePath::new("main.nia");
    let original = "fun main() i32 { 1 } module child; using dependency::{Widget};";
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dependency", SourcePath::new("dependency/root.nia"))
        .unwrap();
    let request = || test_request(path.as_str()).with_module_map(module_map.clone());
    let loader = LoaderDatabase::new_for_test(request());
    let file = loader.set_source(path.as_str(), original).unwrap();
    let before = loader
        .db
        .expect_get(module_declarations_query(&loader.db, &path));
    let start = file.text.rfind('1').unwrap();
    let edit = nia_syntax::TextEdit::replace(nia_span::Span::new(start, start + 1), "200");
    let edited = loader.edit_source(file.version(), &edit).unwrap();
    let incremental = loader
        .db
        .expect_get(module_declarations_query(&loader.db, &path));
    assert!(
        loader
            .query_trace()
            .unwrap()
            .queries
            .iter()
            .all(|query| { query.frame.name != "parsed_module" })
    );
    let clean = LoaderDatabase::new_for_test(request());
    clean
        .set_source_path(path.clone(), edited.text.clone())
        .unwrap();
    let clean_declarations = clean
        .db
        .expect_get(module_declarations_query(&clean.db, &path));
    assert_eq!(incremental.semantic, clean_declarations.semantic);
    assert_eq!(
        incremental.semantic.declarations[0].span.start,
        before.semantic.declarations[0].span.start + 2,
    );
    assert_eq!(
        incremental.semantic.explicit_imports[0].name_span.start,
        before.semantic.explicit_imports[0].name_span.start + 2,
    );
}

#[test]
fn rejected_and_lazy_loader_edits_preserve_revision_ownership() {
    let sources = SourceDatabase::new();
    let path = SourcePath::new("main.nia");
    let file = sources
        .set_source(path.clone(), "// \u{4e2d}\nfun main() {}")
        .unwrap();
    let loader = LoaderDatabase::new_for_test(test_request(path.as_str()).with_sources(sources));
    let same = loader.set_source(path.as_str(), file.text.clone()).unwrap();
    assert!(
        loader
            .query_trace()
            .unwrap()
            .queries
            .iter()
            .all(|query| query.frame.name != "syntax_module")
    );
    let original = loader.db.expect_get(SyntaxModuleQuery(same.version()));
    let count = loader.query_trace().unwrap().queries.len();
    for (version, edit) in [
        (
            file.version(),
            nia_syntax::TextEdit::insert(0, "// stale\n"),
        ),
        (
            same.version(),
            nia_syntax::TextEdit::delete(nia_span::Span::new(4, 5)),
        ),
        (
            same.version(),
            nia_syntax::TextEdit::delete(nia_span::Span::new(0, 999)),
        ),
    ] {
        assert!(matches!(
            loader.edit_source(version, &edit),
            Err(nia_query::QueryError::InvalidInput { .. })
        ));
        assert_eq!(
            loader.sources.source_for_path(&path).unwrap().version(),
            same.version()
        );
        assert!(Arc::ptr_eq(
            &original,
            &loader.db.expect_get(SyntaxModuleQuery(same.version()))
        ));
        assert_eq!(loader.query_trace().unwrap().queries.len(), count);
    }
    for text in [
        "// \u{4e2d}\nfun main() {}",
        "// \u{4e01}\nfun main() {}",
        "// \u{6587}\nfun main() { }",
    ] {
        let updated = loader.set_source(path.as_str(), text).unwrap();
        assert_eq!(
            *loader.db.expect_get(SyntaxModuleQuery(updated.version())),
            nia_syntax::parse(text, Some(updated.version())).unwrap()
        );
    }
}

#[test]
fn compiler_loader_update_detaches_current_defs_from_old_source_revision() {
    let sources = SourceDatabase::new();
    sources
        .set_source(SourcePath::new("main.nia"), "fun main() i32 { 0 }")
        .expect("store source");
    let loader = LoaderDatabase::new_for_test(test_request("main.nia").with_sources(sources));
    let compiler = CompilerDatabase::new(CompileRequest::new(loader.clone()))
        .expect("create compiler database");

    let first = compiler.analyze_program().expect("initial analysis");
    assert!(!has_error_diagnostics(&first.diagnostics));
    let first_defs = Arc::clone(&first.modules[0].defs);
    assert!(
        first_defs
            .def_nodes
            .entries()
            .all(|(key, _)| key.revision == nia_source::SourceRevision::INITIAL)
    );

    let latest_source = loader
        .set_source("main.nia", "fun main() i32 { 1 }")
        .expect("replace source");
    compiler
        .update(CompileRequest::new(loader.clone()))
        .expect("compiler update");
    let latest = compiler.analyze_program().expect("updated analysis");

    assert!(!has_error_diagnostics(&latest.diagnostics));
    let latest_defs = &latest.modules[0].defs;
    assert!(!Arc::ptr_eq(&first_defs, latest_defs));
    assert!(
        latest_defs
            .def_nodes
            .entries()
            .all(|(key, _)| key.source_version() == latest_source.version())
    );
    assert!(
        first_defs
            .def_nodes
            .entries()
            .all(|(key, _)| key.revision == nia_source::SourceRevision::INITIAL)
    );
}

#[test]
fn non_const_body_edit_retires_only_the_edited_source_provider_demands() {
    let main = SourcePath::new("main.nia");
    let child = SourcePath::new("child.nia");
    let loader = LoaderDatabase::new_for_test(test_request(main.as_str()));
    let main_file = loader
        .set_source_path(
            main.clone(),
            "pub module child;\npub fun main() i32 { 1 }\n",
        )
        .unwrap();
    let child_file = loader
        .set_source_path(child.clone(), "pub fun value() i32 { 1 }\n")
        .unwrap();
    loader.source_syntax(main_file.version()).unwrap();
    loader.source_syntax(child_file.version()).unwrap();
    loader.module_graph().unwrap();

    let demand = |source_path: SourcePath, module_path: SourcePath| ProviderDemand {
        source_path,
        request: nia_loader_contract::ProviderRequest::ModuleBody { module_path },
    };
    let main_demand = demand(main.clone(), main.clone());
    let child_demand = demand(child.clone(), child.clone());
    loader
        .update_provider_demands([main_demand.clone(), child_demand.clone()])
        .unwrap();
    let before = loader.provider_facts().unwrap();

    loader
        .set_source_path(
            main.clone(),
            "pub module child;\npub fun main() i32 { value() }\n",
        )
        .unwrap();
    let after = loader.provider_facts().unwrap();

    assert_eq!(after.reset_revision(), before.reset_revision());
    assert!(!after.demands().contains(&main_demand));
    assert!(after.demands().contains(&child_demand));
    loader.module_graph().unwrap();
}

#[test]
fn body_only_source_change_refreshes_revision_bearing_field_dependents() {
    let sources = SourceDatabase::new();
    let path = SourcePath::new("main.nia");
    let first_source = sources
        .set_source(path.clone(), "fun main() i32 { 1 }")
        .expect("store first source");
    let db = QueryDb::new(test_loader_context(
        path.clone(),
        ModuleMap::default(),
        sources.clone(),
    ))
    .expect("create loader query database");
    let declaration_key =
        SemanticFieldParent(first_source.id, SemanticFieldParentKind::Declaration);
    let signature_key =
        SemanticFieldParent(first_source.id, SemanticFieldParentKind::FunctionSignature);
    let first_declaration = db.expect_get(declaration_key);
    let first_signature = db.expect_get(signature_key);

    sources
        .set_source(path, "fun main() i32 { 2 }")
        .expect("store second source");
    db.invalidate(SourceTextQuery(first_source.id))
        .expect("invalidate source text");
    let latest_declaration = db.expect_get(declaration_key);
    let latest_signature = db.expect_get(signature_key);

    assert!(!Arc::ptr_eq(&first_declaration, &latest_declaration));
    assert!(!Arc::ptr_eq(&first_signature, &latest_signature));
    let trace = db.query_trace().expect("query trace");
    let declaration_fact = trace
        .queries
        .iter()
        .find(|query| query.frame.name == "loader_module_item_tree_fact")
        .expect("declaration field fact");
    assert_eq!(declaration_fact.stats.executions, 2);
    assert_eq!(declaration_fact.stats.green_validations, 0);
    let signature_fact = trace
        .queries
        .iter()
        .find(|query| {
            query.frame.name == "loader_active_module_item_tree_fact"
                && query.frame.description.contains("Signature(Functions)")
        })
        .expect("function signature field fact");
    assert_eq!(signature_fact.stats.executions, 2);
    assert_eq!(signature_fact.stats.green_validations, 0);
    let parents = trace
        .queries
        .iter()
        .filter(|query| query.frame.name == "semantic_field_parent")
        .collect::<Vec<_>>();
    assert_eq!(parents.len(), 2);
    assert!(parents.iter().all(|query| query.stats.executions == 2));
    assert!(
        parents
            .iter()
            .all(|query| query.stats.green_validations == 0)
    );
}
