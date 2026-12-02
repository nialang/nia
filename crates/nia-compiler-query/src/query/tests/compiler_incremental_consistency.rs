// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn new_revision() -> crate::ProviderFactRevision {
    crate::ProviderFactRevision::new_store().expect("test provider revision")
}

fn next_revision(revision: crate::ProviderFactRevision) -> crate::ProviderFactRevision {
    revision.next().expect("test provider revision advance")
}

fn provider_fact_snapshot(
    revision: crate::ProviderFactRevision,
    reset_revision: crate::ProviderFactRevision,
    demands: impl IntoIterator<Item = crate::ProviderDemand>,
) -> crate::ProviderFactSnapshot {
    crate::ProviderFactSnapshot::new(revision, reset_revision, demands)
        .expect("build provider fact snapshot")
}

#[test]
fn const_declaration_check_is_shared_and_invalidated_on_edit() {
    let invalid = "const fun value() i32 { true } fun main() i32 { 0 }";
    let valid = "const fun value() i32 { 1 } fun main() i32 { 0 }";
    let mut fixture = LoadedProgramFixture::new("main.nia", invalid);
    let module_id = fixture.entry_id();
    let database = CompilerDatabase::new(CompileRequest::new(fixture.program()));

    database
        .analyze_entry_program()
        .expect("check entry and settle providers");
    let before = database.db.expect_get(ConstQuery(module_id));
    assert!(!before.rejected_const_functions.is_empty());
    let trace = database
        .db
        .query_trace()
        .expect("trace const declaration check");
    let check = trace
        .queries
        .iter()
        .find(|query| query.frame.name == ConstDeclarationCheckQuery::name())
        .expect("const declaration check query");
    assert_eq!(check.stats.executions, 1);
    assert!(check.stats.cache_hits > 0);

    fixture.update_module_source(module_id, valid, SourceRevision(1));
    database.update(CompileRequest::new(fixture.program()));
    database
        .analyze_entry_program()
        .expect("recheck entry and settle providers");
    let after = database.db.expect_get(ConstQuery(module_id));
    assert!(after.rejected_const_functions.is_empty());
}

#[test]
fn semantic_provider_activation_preserves_resolved_caller_facts() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let entry_id = fixture.entry_id();
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let _ = database.executable_provider_demands();
    fixture.add_child(
        entry_id,
        "provider",
        "main/provider.nia",
        "pub fun value() i32 { 1 }",
    );
    let provider_change = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::ModuleSemantic {
            module_path: SourcePath::new("main/provider.nia"),
        },
    };
    let checked_function = {
        let mut session = database.db.context().executable_fact_session.lock();
        let state = session
            .modules
            .get_mut(&entry_id)
            .expect("entry executable facts");
        let checked_function = *state
            .checked_functions
            .iter()
            .next()
            .expect("checked entry function");
        state
            .provider_demands_by_function
            .entry(checked_function)
            .or_default()
            .insert(provider_change.clone());
        state.provider_demands.insert(provider_change.clone());
        checked_function
    };

    database.update(CompileRequest::new(fixture.program()));
    database.replace_provider_facts(provider_fact_snapshot(
        next_revision(revision),
        revision,
        [provider_change],
    ));
    let _ = database.executable_provider_demands();

    let session = database.db.context().executable_fact_session.lock();
    let state = session
        .modules
        .get(&entry_id)
        .expect("preserved entry executable facts");
    assert!(state.checked_functions.contains(&checked_function));
    assert_eq!(
        session.applied_provider_fact_revision,
        Some(next_revision(revision))
    );
}

#[test]
fn method_provider_change_removes_only_affected_function_diagnostics() {
    let mut fixture = LoadedProgramFixture::new(
        "main.nia",
        "struct Value {} fun helper() i32 { 1 } fun main(value: Value) i32 { value.missing() }",
    );
    let entry_id = fixture.entry_id();
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let provider_changes = database
        .executable_provider_demands()
        .expect("test executable provider demands")
        .into_iter()
        .filter(|demand| matches!(demand.request, crate::ProviderRequest::Method { .. }))
        .collect::<Vec<_>>();
    assert!(!provider_changes.is_empty());
    let (affected_function, unaffected_function) = {
        let session = database.db.context().executable_fact_session.lock();
        let state = session.modules.get(&entry_id).expect("entry facts");
        assert!(session.caches.fact_layouts.lock().contains_key(&entry_id));
        assert!(!state.diagnostics.is_empty());
        let affected = *state
            .provider_demands_by_function
            .iter()
            .find(|(_, demands)| {
                demands
                    .iter()
                    .any(|demand| provider_changes.contains(demand))
            })
            .map(|(function, _)| function)
            .expect("function-owned method demand");
        let unaffected = *state
            .checked_functions
            .iter()
            .find(|function| **function != affected)
            .expect("unaffected helper function");
        (affected, unaffected)
    };

    fixture.add_child(
        entry_id,
        "provider",
        "main/provider.nia",
        "pub fun value() i32 { 1 }",
    );
    database.update(CompileRequest::new(fixture.program()));
    let provider_change_count = provider_changes.len();
    database.replace_provider_facts(provider_fact_snapshot(
        next_revision(revision),
        revision,
        provider_changes,
    ));
    let worklist = database.db.expect_get(ProviderFactWorklistQuery);
    let module_versions = fixture
        .modules
        .iter()
        .map(|module| (module.id, module.source_version))
        .collect::<HashMap<_, _>>();

    let mut session = database.db.context().executable_fact_session.lock();
    assert!(session.can_preserve_diagnostic_facts_for_provider_growth(&worklist, &module_versions));
    let invalidation =
        session.apply_provider_fact_worklist(&worklist, &database.db.context().type_store);
    assert_eq!(invalidation.invalidating_changes, provider_change_count);
    assert_eq!(invalidation.invalidated_functions, 1);
    let module_sync = session.synchronize_module_versions(&module_versions, true, HashMap::new());
    assert_eq!(module_sync.added_modules, 1);
    assert_eq!(module_sync.discarded_diagnostic_modules, 0);
    assert_eq!(module_sync.discarded_functions, 0);
    assert!(!module_sync.reset_reachability);
    let state = session
        .modules
        .get(&entry_id)
        .expect("partially retained entry facts");
    assert!(!state.checked_functions.contains(&affected_function));
    assert!(state.checked_functions.contains(&unaffected_function));
    assert!(state.diagnostics.is_empty(), "{:?}", state.diagnostics);
    assert_eq!(state.diagnostic_owners.len(), state.diagnostics.len());
    assert!(!session.caches.fact_layouts.lock().contains_key(&entry_id));
}

#[test]
fn unchanged_function_bodies_before_and_after_an_edit_are_reused_safely() {
    let before = concat!(
        "@[trackCaller] pub fun first(value: i32) i32 { value + 1 }\n",
        "pub fun edited(value: i32) i32 { value + 2 }\n",
        "pub fun last(value: i32) i32 { let next = first(value); next + 3 }\n",
        "pub fun broken() i32 { true }\n",
    );
    let after = concat!(
        "@[trackCaller] pub fun first(value: i32) i32 { value + 1 }\n",
        "pub fun edited(value: i32) i32 {\n let amount = 20; value + amount\n }\n",
        "pub fun last(value: i32) i32 { let next = first(value); next + 3 }\n",
        "pub fun broken() i32 { true }\n",
    );
    let mut fixture = LoadedProgramFixture::new("main.nia", before);
    let module_id = fixture.entry_id();
    let database = CompilerDatabase::with_source_grammar_tracking(
        CompileRequest::new(fixture.program()),
        true,
    );
    let _ = database
        .executable_provider_demands()
        .expect("initial executable body analysis");

    fixture.update_module_source(module_id, after, SourceRevision(1));
    database.update(CompileRequest::new(fixture.program()));
    let module_versions = fixture
        .modules
        .iter()
        .map(|module| (module.id, module.source_version))
        .collect::<HashMap<_, _>>();
    let retention = {
        let session = database.db.context().executable_fact_session.lock();
        let provider_facts = database.db.expect_get(ProviderFactWorklistQuery);
        let body_activations = database.db.expect_get(BodyActivationWorklistQuery);
        super::super::providers::executable_reachability::prepare_unchanged_body_retention(
            &database.db,
            &session,
            &module_versions,
            true,
            &provider_facts,
            &body_activations,
        )
        .expect("prepare unchanged function retention")
    };
    assert_eq!(retention.len(), 1);
    assert_eq!(retention[&module_id].functions.len(), 2);

    let locals = &retention[&module_id].locals.locals;
    let last_param = after.find("last(value").expect("last parameter") + "last(".len();
    let (last_param, _) = locals
        .iter()
        .find(|(_, local)| local.span.start == last_param)
        .expect("local resolution for last parameter");
    assert_eq!(
        last_param,
        nia_ids::LocalId(3),
        "edit inserts a preceding local"
    );
    assert!(
        retention[&module_id]
            .functions
            .values()
            .any(|facts| facts.local_types.contains_key(&last_param)),
        "retained facts must use the new local identity"
    );

    let incremental = database
        .analyze_entry_program()
        .expect("incremental analysis");
    let clean_fixture = LoadedProgramFixture::new("main.nia", after);
    let clean = clean_fixture
        .database()
        .analyze_entry_program()
        .expect("clean analysis");
    assert!(!clean.diagnostics.is_empty());
    assert_eq!(incremental.diagnostics, clean.diagnostics);
    let products = database.db.expect_get(ExecutableCheckedModuleFactsQuery);
    let (_, last) = products
        .function_bodies
        .iter()
        .find(|(_, body)| {
            body.span.start > after.find("pub fun last").unwrap()
                && body.span.end < after.find("pub fun broken").unwrap()
        })
        .expect("lowered suffix function");
    assert_eq!(last.locals[0].id, last_param);
    let nia_body_ir::TypedStmtKind::Binding(binding) = &last.stmts[0].kind else {
        panic!("expected initializer binding");
    };
    let nia_body_ir::TypedExprKind::Call { callee, .. } = &binding.value.as_ref().unwrap().kind
    else {
        panic!("expected call initializer");
    };
    let nia_body_ir::TypedCallee::Tracked { location, .. } = callee else {
        panic!("expected tracked caller");
    };
    assert_eq!((location.line, location.column), (5, 43));
}

#[test]
fn editor_reuses_only_lowerings_that_preserve_diagnostics() {
    let before = concat!(
        "pub fun stable() i32 { 1 }\n",
        "pub fun edited(ptr: &i32) &i32 { ptr }\n",
        "pub fun suffix() i32 { 2 }\n",
    );
    let broken = before.replace("{ ptr }", "{ let local: i32 = 3; &local }");
    let mut fixture = LoadedProgramFixture::new("main.nia", before);
    let module_id = fixture.entry_id();
    let database = CompilerDatabase::with_source_grammar_tracking(
        CompileRequest::new(fixture.program()),
        true,
    );

    let first = database.analyze_entry_program_for_editor(None).unwrap();
    assert!(first.diagnostics.is_empty());
    assert_eq!(first.modules[0].body_ir.function_bodies.len(), 3);

    for (revision, source) in [(1, broken.as_str()), (2, before)] {
        fixture.update_module_source(module_id, source, SourceRevision(revision));
        database.update(CompileRequest::new(fixture.program()));

        let incremental = database.analyze_entry_program_for_editor(None).unwrap();
        let fresh = LoadedProgramFixture::new("main.nia", source)
            .database()
            .analyze_entry_program()
            .unwrap();
        assert_eq!(incremental.diagnostics, fresh.diagnostics);
        assert_eq!(
            incremental.modules[0].semantic_facts.function_facts.len(),
            3
        );
        assert_eq!(incremental.modules[0].body_ir.function_bodies.len(), 1);
        if revision == 1 {
            assert!(incremental.diagnostics.iter().any(|reported| {
                reported.diagnostic.primary_span().is_some()
                    && reported
                        .diagnostic
                        .summary
                        .contains("does not outlive this call")
            }));
        } else {
            assert!(incremental.diagnostics.is_empty());
        }
    }
}

#[test]
fn randomized_incremental_checks_match_clean_recomputation() {
    #[derive(Debug, PartialEq)]
    struct ObservableCheck {
        diagnostics: Vec<ProgramDiagnostic>,
        modules: Vec<(String, usize, usize, usize, usize)>,
    }

    fn observable(program: CheckedProgramAnalysis) -> ObservableCheck {
        ObservableCheck {
            diagnostics: program.diagnostics,
            modules: program
                .modules
                .iter()
                .map(|module| {
                    (
                        module.path.as_str().to_owned(),
                        module.defs.defs.iter().count(),
                        module.body_ir.function_bodies.len(),
                        module.semantic_facts.function_facts.len(),
                        module.provider_demands.len(),
                    )
                })
                .collect(),
        }
    }

    let sources = [
        "fun main() i32 { 0 }",
        "fun main() i32 { 1 }",
        "fun helper() i32 { 2 } fun main() i32 { helper() }",
        "struct Value { field: i32 } fun main() i32 { let value = Value { field: 3 }; value.field }",
        "fun main() i32 { true }",
        "fun main() i32 { let value: i32 = 4; value }",
        "const answer: i32 = 5; fun main() i32 { answer }",
        "fun main() i32 { missing() }",
    ];
    let mut fixture = LoadedProgramFixture::new("main.nia", sources[0]);
    let module_id = fixture.entry_id();
    let incremental = fixture.database();
    let mut random = 0x9e37_79b9_u32;

    for revision in 1..=24_u64 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let source = sources[(random as usize) % sources.len()];
        fixture.update_module_source(module_id, source, SourceRevision(revision));
        incremental.update(CompileRequest::new(fixture.program()));
        let incremental_output = observable(incremental.analyze_program());

        let clean_fixture = LoadedProgramFixture::new("main.nia", source);
        let clean_output = observable(clean_fixture.database().analyze_program());

        assert_eq!(
            incremental_output, clean_output,
            "incremental/clean mismatch at revision {revision} for `{source}`"
        );
    }
}

#[test]
fn source_identity_change_invalidates_loaded_module_list() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let module_id = fixture.entry_id();
    let database = fixture.database();
    let _ = database.check_program();

    fixture.update_module_path(module_id, "other.nia");
    database.update(CompileRequest::new(fixture.program()));
    let loaded = database.db.expect_get(LoadedModulesQuery);
    assert_eq!(
        resolve_stable_module_sequence(&database.db, &loaded).expect("renamed module sequence"),
        vec![module_id]
    );
    assert_eq!(
        database.db.expect_get(ModulePathQuery(module_id)).as_str(),
        "other.nia"
    );
}
