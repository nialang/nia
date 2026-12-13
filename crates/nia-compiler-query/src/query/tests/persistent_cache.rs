// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
fn provider_settlement_publishes_final_signature_products() {
    static CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let cache_id = CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "nia-settled-signature-products-{}-{cache_id}",
        std::process::id()
    ));
    let source = "fun main() i32 { 1 }";
    let source_fingerprint = crate::source_content_fingerprint(source);
    let database = || {
        let fixture = LoadedProgramFixture::new("main.nia", source);
        let module_id = fixture.entry_id();
        let db = query_db_with_frontend_cache(
            fixture.program(),
            HashMap::from([(module_id, (source_fingerprint, source.len()))]),
            root.clone(),
            false,
        );
        (module_id, db)
    };

    let (_, cold) = database();
    let inputs = Arc::clone(&cold.context().inputs);
    let compiler = super::super::CompilerDatabase {
        db: cold.clone(),
        inputs,
    };
    compiler.analyze_program().expect("cold program analysis");
    assert!(
        cold.context().frontend_cache_publications.lock().is_none(),
        "provider settlement must close its publication session"
    );

    let (warm_module, warm) = database();
    warm.expect_get(SignatureItemSignaturesQuery(
        warm_module,
        nia_item_tree::SignatureItemSet::Functions,
    ));
    let trace = warm.query_trace().expect("warm signature trace");
    assert_eq!(
        query_executions(&trace, "signature_item_signatures_semantic"),
        0,
        "the final settled product should be reusable in a new query database"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn deferred_signatures_use_their_own_graph_after_provider_growth() {
    static CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let cache_id = CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "nia-signature-publication-graph-growth-{}-{cache_id}",
        std::process::id(),
    ));
    let revision = crate::ProviderFactRevision::default();
    let mut fixture = LoadedProgramFixture::new("main.nia", "pub fun value() i32 { 42 }");
    let module = fixture.entry_id();
    let initial = fixture.program();
    let loader = || {
        TestLoaderFacts::new(
            initial.clone(),
            crate::ProviderFactSnapshot::empty(revision),
            false,
        )
    };
    let build = |facts| {
        super::super::CompilerDatabase::new(
            CompileRequest::new(facts).with_frontend_cache_dir(Some(root.clone())),
        )
        .unwrap()
    };
    let cold_facts = loader();
    let cold = build(cold_facts.clone());
    cold.db
        .context()
        .begin_frontend_cache_publications()
        .unwrap();
    cold.refresh_frontend_program_sources_snapshot().unwrap();
    let query = SignatureItemSignaturesQuery(module, nia_item_tree::SignatureItemSet::Functions);
    cold.db.expect_get(query);

    fixture.add_child(module, "later", "later.nia", "pub struct Added {}");
    cold_facts.replace_program(fixture.program());
    cold.refresh_frontend_program_sources_snapshot().unwrap();
    let pending = cold.db.context().finish_frontend_cache_publications();
    cold.flush_frontend_cache_publications(pending).unwrap();

    let warm = build(loader());
    warm.db.expect_get(query);
    assert_eq!(
        query_executions(
            &warm.query_trace().unwrap(),
            "signature_item_signatures_semantic"
        ),
        0,
    );
    let grown_facts = loader();
    grown_facts.replace_program(fixture.program());
    let grown = build(grown_facts);
    grown.db.expect_get(query);
    assert_eq!(
        query_executions(
            &grown.query_trace().unwrap(),
            "signature_item_signatures_semantic"
        ),
        1,
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn persistent_check_certificate_reuses_diagnostics_and_verifies_fresh() {
    static CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let cache_id = CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "nia-clean-check-certificate-{}-{cache_id}",
        std::process::id()
    ));
    let compile = |source: &str, verify: bool| {
        let fixture = LoadedProgramFixture::new("main.nia", source);
        let module_id = fixture.entry_id();
        let db = query_db_with_frontend_cache(
            fixture.program(),
            HashMap::from([(
                module_id,
                (crate::source_content_fingerprint(source), source.len()),
            )]),
            root.clone(),
            verify,
        );
        let inputs = Arc::clone(&db.context().inputs);
        let database = super::super::CompilerDatabase { db, inputs };
        let report = database
            .entry_check_program()
            .expect("test entry check report");
        (report, database.query_trace().expect("query trace"))
    };

    let source = "fun main() i32 { 1 }";
    let (cold, cold_trace) = compile(source, false);
    assert!(cold.diagnostics.is_empty(), "{:?}", cold.diagnostics);
    assert_eq!(query_executions(&cold_trace, "entry_checked_program"), 1);
    assert!(query_executions(&cold_trace, "executable_checked_module_facts") > 0);

    let (warm, warm_trace) = compile(source, false);
    assert_eq!(warm.optimization, cold.optimization);
    assert_eq!(warm.diagnostics, cold.diagnostics);
    assert_eq!(warm.checked_body_count(), cold.checked_body_count());
    assert_eq!(warm.reachable_body_count(), cold.reachable_body_count());
    assert_eq!(
        warm.graph
            .stable_key(warm.graph.entry())
            .expect("warm entry stable key"),
        cold.graph
            .stable_key(cold.graph.entry())
            .expect("cold entry stable key")
    );
    assert!(!warm.graph.ptr_eq(&cold.graph));
    assert_eq!(query_executions(&warm_trace, "entry_checked_program"), 0);
    assert_eq!(
        query_executions(&warm_trace, "executable_checked_module_facts"),
        0
    );
    assert_eq!(query_executions(&warm_trace, "body_check"), 0);

    let (verified, verified_trace) = compile(source, true);
    assert_eq!(verified.optimization, cold.optimization);
    assert_eq!(verified.diagnostics, cold.diagnostics);
    assert_eq!(verified.checked_body_count(), cold.checked_body_count());
    assert_eq!(
        query_executions(&verified_trace, "entry_checked_program"),
        1
    );

    let invalid_source = "fun main() i32 { true }";
    let (edited, edited_trace) = compile(invalid_source, false);
    assert!(!edited.diagnostics.is_empty());
    assert_eq!(query_executions(&edited_trace, "entry_checked_program"), 1);
    let (warm_invalid, warm_invalid_trace) = compile(invalid_source, false);
    assert_eq!(warm_invalid.diagnostics, edited.diagnostics);
    assert_eq!(
        query_executions(&warm_invalid_trace, "entry_checked_program"),
        0
    );

    let invalid_fixture = LoadedProgramFixture::new("main.nia", invalid_source);
    let invalid_module = invalid_fixture.entry_id();
    let invalid_db = query_db_with_frontend_cache(
        invalid_fixture.program(),
        HashMap::from([(
            invalid_module,
            (
                crate::source_content_fingerprint(invalid_source),
                invalid_source.len(),
            ),
        )]),
        root.clone(),
        false,
    );
    let invalid_inputs = Arc::clone(&invalid_db.context().inputs);
    let invalid_database = super::super::CompilerDatabase {
        db: invalid_db,
        inputs: invalid_inputs,
    };
    let invalid_context = invalid_database
        .check_certificate_context(FrontendCheckScope::Entry)
        .expect("certificate context query")
        .expect("invalid-source certificate context");
    invalid_database
        .db
        .context()
        .signature_cache
        .as_ref()
        .expect("signature cache")
        .publish_check_certificate(
            invalid_context.identity(),
            crate::signature_cache::CachedCheckCertificate {
                checked_body_count: 1,
                reachable_body_count: 1,
                suppressed_downstream: 0,
                diagnostics: Vec::new(),
            },
            true,
        )
        .expect("inject semantically wrong clean certificate");
    let (trusted_invalid, trusted_invalid_trace) = compile(invalid_source, false);
    assert!(trusted_invalid.diagnostics.is_empty());
    assert_eq!(
        query_executions(&trusted_invalid_trace, "entry_checked_program"),
        0
    );
    let (verified_invalid, verified_invalid_trace) = compile(invalid_source, true);
    assert_eq!(verified_invalid.diagnostics, edited.diagnostics);
    assert_eq!(
        query_executions(&verified_invalid_trace, "entry_checked_program"),
        1
    );
    let (retired_invalid, retired_invalid_trace) = compile(invalid_source, false);
    assert_eq!(retired_invalid.diagnostics, verified_invalid.diagnostics);
    assert_eq!(
        query_executions(&retired_invalid_trace, "entry_checked_program"),
        0
    );
    let (_, warm_after_verification) = compile(source, false);
    assert_eq!(
        query_executions(&warm_after_verification, "entry_checked_program"),
        0
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn verification_repairs_well_formed_incorrect_function_facts() {
    use crate::signature_cache::function_facts;
    let root =
        std::env::temp_dir().join(format!("nia-verify-function-facts-{}", std::process::id()));
    let source = "fun main() i32 { 42 }";
    let compile = |verify, inject: Option<bool>| {
        let fixture = LoadedProgramFixture::new("main.nia", source);
        let module = fixture.entry_id();
        let db = query_db_with_frontend_cache(
            fixture.program(),
            HashMap::from([(
                module,
                (crate::source_content_fingerprint(source), source.len()),
            )]),
            root.clone(),
            verify,
        );
        let ctx = db.context();
        let sources = db.expect_get(FrontendProgramSourcesQuery);
        let sources = sources.as_ref().as_ref().unwrap();
        let src = &sources.by_module[&module];
        let defs = db.expect_get(ModuleDefsQuery(module));
        let def = defs.semantic.module_scope.values.get(&sym("main")).unwrap();
        let environment = super::super::function_facts_inputs(
            ctx.frontend_cache_namespace(),
            &ctx.provider_fact_worklist().unwrap(),
        );
        let key = function_facts::key(environment, &src.module, src.signature_fingerprint, def);
        let lowered = db.expect_get(TypeLoweringQuery(module));
        let context = function_facts::Context {
            lowering: &lowered.semantic,
            module,
            version: src.version,
            len: src.len,
            paths: &sources.path_by_module,
            modules: &sources.module_by_path,
            types: ctx.type_store(),
            symbols: ctx.symbols(),
            nodes: &ctx.node_store,
            locals: &nia_node_id::NodeMap::with_store(&ctx.node_store),
            local_sites: HashMap::new(),
        };
        let cache = ctx.signature_cache.as_ref().unwrap();
        if let Some(diagnostics_only) = inject {
            let facts = if diagnostics_only {
                cache
                    .load_function_facts(key, &context)
                    .unwrap()
                    .unwrap()
                    .facts
            } else {
                nia_sema_ir::FunctionSemanticFacts::default()
            };
            let invalid = nia_diagnostic::Diagnostic::user_error(
                nia_diagnostic::codes::TYPE_CHECK,
                "stale error",
            )
            .primary(nia_span::Span::new(0, 3), "stale location")
            .finish();
            let mut external = invalid.clone();
            external.source_path = Some("other.nia".into());
            assert!(context.encode(key, &facts, &[], &[external]).is_err());
            let diagnostics = if diagnostics_only {
                vec![invalid]
            } else {
                Vec::new()
            };
            let bytes = context.encode(key, &facts, &[], &diagnostics).unwrap();
            cache
                .publish_function_facts(key, Some(&bytes), true)
                .unwrap();
            let injected = cache.load_function_facts(key, &context).unwrap().unwrap();
            assert_eq!(injected.diagnostics, diagnostics);
            assert_eq!(injected.facts.node_expr_types.is_empty(), !diagnostics_only);
        }
        db.expect_get(ExecutableCheckedModuleFactsQuery);
        let record = cache.load_function_facts(key, &context).unwrap().unwrap();
        assert!(record.diagnostics.is_empty());
        let facts = record.facts;
        assert!(!facts.node_expr_types.is_empty());
        assert_eq!(facts.store_id(), ctx.node_store.id());
    };
    compile(true, Some(false));
    compile(true, Some(true));
    compile(false, None);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn persistent_executable_value_ref_edges_skip_resolution_and_verify_replacement() {
    static CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let cache_id = CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "nia-executable-value-ref-edges-{}-{cache_id}",
        std::process::id()
    ));
    let source = "fun helper() i32 { 1 } fun main() i32 { helper() }";
    let source_fingerprint = crate::source_content_fingerprint(source);
    let compile = |verify| {
        let fixture = LoadedProgramFixture::new("main.nia", source);
        let module_id = fixture.entry_id();
        let db = query_db_with_frontend_cache(
            fixture.program(),
            HashMap::from([(module_id, (source_fingerprint, source.len()))]),
            root.clone(),
            verify,
        );
        let defs = db.expect_get(ModuleDefsQuery(module_id));
        let owner = GlobalDefId {
            module_id,
            def_id: defs.semantic.module_scope.values.get(&sym("main")).unwrap(),
        };
        let helper = GlobalDefId {
            module_id,
            def_id: defs
                .semantic
                .module_scope
                .values
                .get(&sym("helper"))
                .unwrap(),
        };
        let edges = db.expect_get(ExecutableValueRefEdgesQuery(owner));
        (
            owner,
            edges.functions.contains(&helper),
            db.query_trace().expect("query trace"),
        )
    };

    let (cold_owner, cold_contains_helper, cold) = compile(false);
    assert!(cold_contains_helper);
    assert!(trace_has_dependency(
        &cold,
        "executable_value_ref_edges",
        "executable_value_ref_item"
    ));

    let (_, warm_contains_helper, warm) = compile(false);
    assert!(warm_contains_helper);
    assert!(trace_has_dependency(
        &warm,
        "executable_value_ref_edges",
        "frontend_program_sources"
    ));
    assert!(!trace_has_dependency(
        &warm,
        "executable_value_ref_edges",
        "executable_value_ref_item"
    ));
    assert!(!trace_has_dependency(
        &warm,
        "executable_value_ref_edges",
        "full_active_module_item_tree"
    ));

    let module = StableModuleKey::from_source_identity(SourceIdentity::new("main.nia"));
    let program_sources =
        crate::frontend_program_source_fingerprint([(&module, source_fingerprint, source.len())]);
    let namespace = crate::FrontendCacheNamespace::at_baseline_cpu(
        &TargetConfig::host().expect("tests run on a maintained host"),
        RuntimeSpec::Bare,
    );
    let key = crate::FrontendExecutableValueRefEdgesCacheKey::new(
        namespace,
        &module,
        cold_owner.def_id,
        program_sources,
    );
    let cache = crate::signature_cache::PersistentSignatureCache::new(root.clone());
    cache.remove_executable_value_ref_edges(key);
    cache
        .publish_executable_value_ref_edges(
            crate::signature_cache::ExecutableValueRefEdgesIdentity {
                key,
                namespace,
                module: &module,
                owner: cold_owner.def_id,
                program_sources,
            },
            &crate::signature_cache::CachedExecutableValueRefEdges::default(),
            &HashMap::from([(cold_owner.module_id, "main.nia".to_string())]),
            false,
        )
        .expect("publish semantically wrong value-ref edges");

    let (_, verified_contains_helper, verified) = compile(true);
    assert!(verified_contains_helper);
    assert!(trace_has_dependency(
        &verified,
        "executable_value_ref_edges",
        "executable_value_ref_item"
    ));

    let (_, replaced_contains_helper, replaced) = compile(false);
    assert!(replaced_contains_helper);
    assert!(!trace_has_dependency(
        &replaced,
        "executable_value_ref_edges",
        "executable_value_ref_item"
    ));
    let _ = std::fs::remove_dir_all(root);
}
