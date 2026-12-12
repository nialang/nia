// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

/// A trait argument a demand names, from a package the test does not name.
fn argument(name: Option<SymbolId>) -> crate::ProviderTypeArgument {
    crate::ProviderTypeArgument {
        name,
        package: None,
    }
}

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
fn provider_graph_growth_recomputes_query_derived_executable_roots() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let entry_id = fixture.entry_id();
    let provider_id = fixture.add_shallow_child(
        entry_id,
        "provider",
        "main/provider.nia",
        "pub fun value() i32 { 1 }",
    );
    let loaded = fixture.program();
    let database = CompilerDatabase::new(CompileRequest::new(loaded.clone()));
    assert_eq!(
        database.db.expect_get(ExecutableRootModulesQuery).as_ref(),
        &(entry_id, Vec::new())
    );
    let _ = database.db.expect_get(TypeResolutionQuery(entry_id));

    let mut grown = loaded;
    let mut graph = (*grown.graph).clone();
    assert!(graph.mark_semantic_selected(provider_id));
    grown.graph = graph.into();
    let before_update = database.query_trace().expect("query trace");
    database.update(CompileRequest::new(grown));
    assert_eq!(
        database.db.expect_get(ExecutableRootModulesQuery).as_ref(),
        &(entry_id, Vec::new())
    );
    let after_update = database.query_trace().expect("query trace");
    assert_query_executions_unchanged(&before_update, &after_update, "type_resolution");
    assert!(
        query_executions(&before_update, "executable_root_modules")
            < query_executions(&after_update, "executable_root_modules")
    );
}

#[test]
fn activating_a_body_clears_scans_from_the_previous_reachability() {
    let fixture = LoadedProgramFixture::new(
        "main.nia",
        "static VALUE: i32 = 42; fun read() i32 { VALUE } fun main() i32 { read() }",
    );
    let database = fixture.database();
    database.executable_provider_demands().unwrap();
    let id = fixture.entry_id();
    let key = fixture.graph.stable_key(id).unwrap().clone();
    let worklist = BodyActivationWorklist {
        modules: Arc::new(HashMap::from([(key.clone(), id)])),
    };
    let mut session = database.db.context().executable_fact_session.lock();
    assert!(!session.value_ref_scanned_functions.is_empty());
    assert!(!session.value_ref_scanned_globals.is_empty());
    session.applied_body_activations.remove(&key);
    session.apply_body_activation_worklist(&worklist);
    assert!(!session.modules.contains_key(&id));
    assert!(session.reachability.reachability().functions().is_empty());
    assert!(session.value_ref_scanned_functions.is_empty());
    assert!(session.value_ref_scanned_globals.is_empty());
}

#[test]
fn additive_provider_graph_growth_reuses_existing_executable_facts() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let entry_id = fixture.entry_id();
    let database = CompilerDatabase::new(CompileRequest::new(fixture.program()));

    let _ = database.executable_provider_demands();
    {
        let session = database.db.context().executable_fact_session.lock();
        assert!(session.modules.contains_key(&entry_id));
        assert!(session.caches.fact_layouts.lock().contains_key(&entry_id));
    }

    fixture.add_child(
        entry_id,
        "provider",
        "main/provider.nia",
        "pub fun value() i32 { 1 }",
    );
    database.update(CompileRequest::new(fixture.program()));
    let session = database.db.context().executable_fact_session.lock();
    assert!(session.modules.contains_key(&entry_id));
    assert!(session.caches.fact_layouts.lock().contains_key(&entry_id));
}

#[test]
fn additive_module_growth_discards_diagnostic_executable_facts() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { missing() }");
    let entry_id = fixture.entry_id();
    let database = CompilerDatabase::new(CompileRequest::new(fixture.program()));

    let _ = database.executable_provider_demands();
    let mut session = database.db.context().executable_fact_session.lock();
    assert!(
        !session
            .modules
            .get(&entry_id)
            .expect("entry executable facts")
            .diagnostics
            .is_empty()
    );
    let mut grown_versions = session.module_versions.clone();
    let module_ids = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
    grown_versions.insert(
        module_ids.allocate().expect("allocate module ID"),
        SourceVersion {
            id: SourceId::isolated(),
            revision: SourceRevision::INITIAL,
        },
    );

    let discarded_functions = session
        .modules
        .get(&entry_id)
        .expect("entry executable facts")
        .checked_functions
        .len();
    let stats = session.synchronize_module_versions(&grown_versions, false, HashMap::new());

    assert_eq!(stats.added_modules, 1);
    assert_eq!(stats.removed_or_changed_modules, 0);
    assert_eq!(stats.discarded_diagnostic_modules, 1);
    assert_eq!(stats.discarded_functions, discarded_functions);
    assert!(stats.reset_reachability);
    assert!(!session.modules.contains_key(&entry_id));
    assert!(!session.caches.fact_layouts.lock().contains_key(&entry_id));
}

#[test]
fn semantic_provider_growth_preserves_reachability_state() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let database = fixture.database();
    let revision = new_revision();
    let retained_function = nia_ids::GlobalDefId {
        module_id: fixture.entry_id(),
        def_id: nia_ids::DefId(0),
    };
    let mut session = ExecutableFactSession::default();
    session
        .reachability
        .reachability_mut()
        .insert_function(retained_function);

    let semantic_demand = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::ModuleSemantic {
            module_path: SourcePath::new("main/provider.nia"),
        },
    };
    let stats = session.apply_provider_fact_worklist(
        &provider_fact_snapshot(next_revision(revision), revision, [semantic_demand]),
        &database.db.context().type_store,
    );

    assert_eq!(stats.changes, 1);
    assert_eq!(stats.invalidating_changes, 0);
    assert_eq!(stats.discarded_modules, 0);
    assert_eq!(stats.invalidated_functions, 0);
    assert!(!stats.reset_reachability);
    assert!(
        session
            .reachability
            .reachability()
            .functions()
            .contains(&retained_function)
    );
}

#[test]
fn provider_changes_discard_affected_executable_fact_caches() {
    let mut fixture = LoadedProgramFixture::new(
        "main.nia",
        "struct Value {} static START: i32 = (Value {}).missing(); fun main(value: Value) i32 { START + value.missing() }",
    );
    let entry_id = fixture.entry_id();
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let method = database
        .executable_provider_demands()
        .unwrap()
        .into_iter()
        .find(|demand| matches!(&demand.request, crate::ProviderRequest::Method { method_name, .. } if *method_name == Some(sym("missing"))))
        .expect("method provider requested by both the function and the initializer");
    {
        let session = database.db.context().executable_fact_session.lock();
        let state = session
            .modules
            .get(&entry_id)
            .expect("entry executable facts");
        assert!(state.unowned_provider_demands.contains(&method));
        assert!(
            state
                .provider_demands_by_function
                .values()
                .any(|demands| demands.contains(&method))
        );
    }

    fixture.add_child(
        entry_id,
        "provider",
        "main/provider.nia",
        "pub fun value() i32 { 1 }",
    );
    database.update(CompileRequest::new(fixture.program()));
    database.replace_provider_facts(provider_fact_snapshot(
        next_revision(revision),
        revision,
        [method],
    ));

    {
        let session = database.db.context().executable_fact_session.lock();
        assert!(session.modules.contains_key(&entry_id));
        assert_eq!(session.applied_provider_fact_revision, Some(revision));
    }
    let worklist = database.db.expect_get(ProviderFactWorklistQuery);
    let mut session = database.db.context().executable_fact_session.lock();
    let checked_functions = session
        .modules
        .get(&entry_id)
        .expect("entry executable facts")
        .checked_functions
        .len();
    let stats = session.apply_provider_fact_worklist(&worklist, &database.db.context().type_store);
    assert_eq!(stats.changes, 1);
    assert_eq!(stats.invalidating_changes, 1);
    assert_eq!(stats.discarded_modules, 1);
    assert_eq!(stats.invalidated_functions, checked_functions);
    assert!(stats.reset_reachability);
    assert!(!session.modules.contains_key(&entry_id));
    assert!(!session.caches.fact_layouts.lock().contains_key(&entry_id));
    assert_eq!(
        session.applied_provider_fact_revision,
        Some(next_revision(revision))
    );
}

#[test]
fn provider_fact_snapshot_deduplicates_demands() {
    let revision = new_revision();
    let demand = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::Method {
            target_type_name: None,
            target_package: nia_symbol::known::STD,
            target_module_segments: Vec::new(),
            method_name: Some(SymbolId::default()),
        },
    };
    let facts = provider_fact_snapshot(revision, revision, [demand.clone(), demand]);
    assert_eq!(facts.demands().len(), 1);
}

#[test]
fn check_certificate_input_covers_stable_graph_and_provider_demands() {
    let mut public_graph = LoadedProgramFixture::new("main.nia", "module child;");
    let public_entry = public_graph.entry_id();
    public_graph.add_child_with_visibility(
        public_entry,
        "child",
        nia_ids::Visibility::Public,
        "child.nia",
        "pub fun value() i32 { 1 }",
    );
    let mut private_graph = LoadedProgramFixture::new("main.nia", "module child;");
    let private_entry = private_graph.entry_id();
    private_graph.add_child_with_visibility(
        private_entry,
        "child",
        nia_ids::Visibility::Private,
        "child.nia",
        "pub fun value() i32 { 1 }",
    );
    let program_sources =
        crate::frontend_program_source_fingerprint(public_graph.graph.modules().map(|module| {
            (
                &module.stable_key,
                crate::source_content_fingerprint("same exact source"),
                17,
            )
        }));
    let revision = new_revision();
    let empty = crate::ProviderFactSnapshot::empty(revision);
    let public = check_certificate_input_fingerprint(
        program_sources,
        &public_graph.graph.clone().into(),
        &empty,
    )
    .expect("fingerprint public graph");
    let private = check_certificate_input_fingerprint(
        program_sources,
        &private_graph.graph.clone().into(),
        &empty,
    )
    .expect("fingerprint private graph");
    assert_ne!(public, private);

    let demanded = provider_fact_snapshot(
        revision,
        revision,
        [crate::ProviderDemand {
            source_path: SourcePath::new("child.nia"),
            request: crate::ProviderRequest::ModuleBody {
                module_path: SourcePath::new("child.nia"),
            },
        }],
    );
    assert_ne!(
        public,
        check_certificate_input_fingerprint(program_sources, &public_graph.graph.into(), &demanded,)
            .expect("fingerprint graph with demand")
    );
}

#[test]
fn compiler_inputs_preserve_provider_fact_revision() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let mut program = fixture.program();
    let revision = next_revision(new_revision());
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));

    assert_eq!(
        database.provider_fact_revision().expect("revision"),
        revision
    );
}

#[test]
fn executable_products_depend_on_incremental_worklists() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    assert_eq!(std::mem::size_of::<ProviderFactWorklistQuery>(), 0);
    assert_eq!(std::mem::size_of::<BodyActivationWorklistQuery>(), 0);
    assert_eq!(std::mem::size_of::<ExecutableFactEpochQuery>(), 0);

    let _ = database.executable_provider_demands();
    let modules = database.db.expect_get(ExecutableCheckedModulesQuery);
    assert!(!modules.is_empty());
    assert_eq!(
        database.provider_fact_revision().expect("revision"),
        revision
    );
    assert_eq!(
        database
            .db
            .context()
            .executable_fact_session
            .lock()
            .applied_provider_fact_revision,
        Some(revision)
    );

    let dependencies = &database.query_trace().expect("query trace").dependencies;
    for product in [
        "executable_reachability_plan",
        "executable_checked_module_facts",
    ] {
        for worklist in ["body_activation_worklist", "provider_fact_worklist"] {
            assert!(dependencies.iter().any(|dependency| {
                dependency.from.name == product && dependency.to.name == worklist
            }));
        }
        assert!(dependencies.iter().any(|dependency| {
            dependency.from.name == product && dependency.to.name == "executable_fact_epoch"
        }));
    }
    for product in [
        "executable_provider_demands",
        "executable_checked_module_facts",
    ] {
        assert!(
            dependencies.iter().any(
                |dep| dep.from.name == product && dep.to.name == "executable_reachability_plan"
            )
        );
    }
    assert!(dependencies.iter().any(|dependency| {
        dependency.from.name == "executable_checked_modules"
            && dependency.to.name == "executable_checked_module_facts"
    }));
    assert!(dependencies.iter().any(|dependency| {
        dependency.from.name == "provider_fact_revision"
            && dependency.to.name == "provider_fact_worklist"
    }));
}

#[test]
fn executable_products_serialize_the_shared_fact_session() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let program = fixture.freestanding_program();
    let revision = program.provider_fact_revision;
    let db = query_db(program);

    let (_demands, modules) = std::thread::scope(|scope| {
        let demands = scope.spawn(|| db.expect_get(ExecutableProviderDemandsQuery));
        let modules = scope.spawn(|| db.expect_get(ExecutableCheckedModulesQuery));
        (
            demands.join().expect("provider demand query thread"),
            modules.join().expect("checked modules query thread"),
        )
    });

    assert!(!modules.is_empty());
    assert_eq!(
        db.context()
            .executable_fact_session
            .lock()
            .applied_provider_fact_revision,
        Some(revision)
    );
}

#[test]
fn provider_worklist_fingerprint_is_deterministic_and_order_independent() {
    let revision = next_revision(new_revision());
    let method = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::Method {
            target_type_name: Some(sym("Thing")),
            target_package: nia_symbol::known::STD,
            target_module_segments: Vec::new(),
            method_name: Some(sym("run")),
        },
    };
    let trait_impl = crate::ProviderDemand {
        source_path: SourcePath::new("provider.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: Some(sym("types")),
            trait_package: Some(sym("traits")),
            target_type_name: Some(sym("Thing")),
            target_module_segments: Vec::new(),
            trait_name: sym("Display"),
            trait_type_arguments: vec![argument(Some(sym("Context"))), argument(None)],
        },
    };
    let first_provider =
        provider_fact_snapshot(revision, revision, [method.clone(), trait_impl.clone()]);
    let mut reversed_changes = HashSet::new();
    reversed_changes.insert(trait_impl);
    reversed_changes.insert(method);
    let second_provider = provider_fact_snapshot(revision, revision, reversed_changes);
    assert_eq!(
        provider_fact_worklist_fingerprint(&first_provider),
        provider_fact_worklist_fingerprint(&second_provider)
    );

    let original_argument = provider_fact_snapshot(
        revision,
        revision,
        [crate::ProviderDemand {
            source_path: SourcePath::new("provider.nia"),
            request: crate::ProviderRequest::TraitImpl {
                target_package: Some(sym("types")),
                trait_package: Some(sym("traits")),
                target_type_name: Some(sym("Thing")),
                target_module_segments: Vec::new(),
                trait_name: sym("Display"),
                trait_type_arguments: vec![argument(Some(sym("Context"))), argument(None)],
            },
        }],
    );
    let changed_argument = provider_fact_snapshot(
        revision,
        revision,
        [crate::ProviderDemand {
            source_path: SourcePath::new("provider.nia"),
            request: crate::ProviderRequest::TraitImpl {
                target_package: Some(sym("types")),
                trait_package: Some(sym("traits")),
                target_type_name: Some(sym("Thing")),
                target_module_segments: Vec::new(),
                trait_name: sym("Display"),
                trait_type_arguments: vec![argument(Some(sym("OtherContext"))), argument(None)],
            },
        }],
    );
    assert_ne!(
        provider_fact_worklist_fingerprint(&original_argument),
        provider_fact_worklist_fingerprint(&changed_argument)
    );
}

#[test]
fn provider_demand_fingerprint_includes_type_and_trait_owner_packages() {
    let demand = |target_package, trait_package| crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package,
            trait_package,
            target_type_name: Some(sym("Thing")),
            target_module_segments: Vec::new(),
            trait_name: sym("Display"),
            trait_type_arguments: Vec::new(),
        },
    };
    let original = provider_demand_fingerprint(&demand(Some(sym("types")), Some(sym("traits"))));
    for (target_package, trait_package) in [
        (Some(sym("other_types")), Some(sym("traits"))),
        (Some(sym("types")), Some(sym("other_traits"))),
        (None, Some(sym("traits"))),
        (Some(sym("types")), None),
    ] {
        assert_ne!(
            original,
            provider_demand_fingerprint(&demand(target_package, trait_package))
        );
    }
}

#[test]
fn executable_fact_epoch_defers_full_reset_to_query_boundary() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let database = fixture.database();
    let first_epoch = database.db.expect_get(ExecutableFactEpochQuery);
    let _ = database.db.expect_get(ExecutableCheckedModulesQuery);
    let _ = database.executable_provider_demands();
    let sentinel = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::Method {
            target_type_name: None,
            target_package: nia_symbol::known::STD,
            target_module_segments: Vec::new(),
            method_name: Some(SymbolId::default()),
        },
    };
    {
        let mut session = database.db.context().executable_fact_session.lock();
        assert_eq!(session.epoch.as_ref(), Some(first_epoch.as_ref()));
        session.applied_provider_changes.insert(sentinel.clone());
    }

    let reset = fixture.freestanding_program();
    database.update(CompileRequest::new(reset));
    {
        let session = database.db.context().executable_fact_session.lock();
        assert_eq!(session.epoch.as_ref(), Some(first_epoch.as_ref()));
        assert!(session.applied_provider_changes.contains(&sentinel));
    }

    let _ = database.executable_provider_demands();
    let latest_epoch = database.db.expect_get(ExecutableFactEpochQuery);
    let session = database.db.context().executable_fact_session.lock();
    assert_ne!(first_epoch.as_ref(), latest_epoch.as_ref());
    assert_eq!(session.epoch.as_ref(), Some(latest_epoch.as_ref()));
    assert!(!session.applied_provider_changes.contains(&sentinel));
}

#[test]
fn provider_revision_update_invalidates_executable_products() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let _ = database.executable_provider_demands();
    let first_set = database.db.expect_get(ExecutableCheckedModulesQuery);
    assert_eq!(
        database.provider_fact_revision().expect("revision"),
        revision
    );

    let invalidation = database.replace_provider_facts(provider_fact_snapshot(
        next_revision(revision),
        revision,
        std::iter::empty(),
    ));
    let invalidated = invalidation
        .invalidated
        .iter()
        .map(|frame| frame.name)
        .collect::<Vec<_>>();

    for name in [
        "provider_fact_revision",
        "provider_fact_worklist",
        "executable_provider_demands",
        "executable_checked_modules",
    ] {
        assert!(invalidated.contains(&name), "{invalidated:?}");
    }
    assert!(
        !invalidated.contains(&"body_activation_worklist"),
        "{invalidated:?}"
    );
    assert_eq!(
        database.provider_fact_revision().expect("updated revision"),
        next_revision(revision)
    );
    let revision_query = database
        .query_trace()
        .expect("query trace")
        .queries
        .into_iter()
        .find(|query| query.frame.name == "provider_fact_revision")
        .expect("provider fact revision query trace");
    assert_eq!(revision_query.stats.validations, 1);
    assert_eq!(revision_query.stats.green_validations, 0);
    let second_set = database.db.expect_get(ExecutableCheckedModulesQuery);
    assert!(!Arc::ptr_eq(&first_set, &second_set));
    assert!(!second_set.is_empty());
}

#[test]
fn provider_worklist_accumulates_until_consumed() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let first_demand = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::Method {
            target_type_name: None,
            target_package: nia_symbol::known::STD,
            target_module_segments: Vec::new(),
            method_name: Some(SymbolId::default()),
        },
    };
    let second_demand = crate::ProviderDemand {
        source_path: SourcePath::new("main.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: None,
            trait_package: None,
            target_type_name: None,
            target_module_segments: Vec::new(),
            trait_name: SymbolId::default(),
            trait_type_arguments: Vec::new(),
        },
    };
    let first_revision = next_revision(revision);
    let second_revision = next_revision(first_revision);

    database.replace_provider_facts(provider_fact_snapshot(
        first_revision,
        revision,
        [first_demand.clone()],
    ));
    database.replace_provider_facts(provider_fact_snapshot(
        second_revision,
        revision,
        [first_demand.clone(), second_demand.clone()],
    ));

    let worklist = database.db.expect_get(ProviderFactWorklistQuery);
    let expected_changes = HashSet::from([first_demand, second_demand]);
    assert_eq!(worklist.revision(), second_revision);
    assert_eq!(worklist.demands(), &expected_changes);

    let mut session = ExecutableFactSession::default();
    session.apply_provider_fact_worklist(&worklist, &database.db.context().type_store);
    assert_eq!(
        session.applied_provider_fact_revision,
        Some(second_revision)
    );
    assert_eq!(session.applied_provider_changes, expected_changes);

    let reset_revision = next_revision(second_revision);
    database.replace_provider_facts(provider_fact_snapshot(
        reset_revision,
        reset_revision,
        std::iter::empty(),
    ));
    let reset = database.db.expect_get(ProviderFactWorklistQuery);
    assert_eq!(reset.revision(), reset_revision);
    assert!(reset.demands().is_empty());
}

#[test]
fn provider_worklist_reset_watermark_survives_skipped_revisions() {
    let initial_revision = new_revision();
    let reset_revision = next_revision(initial_revision);
    let current_revision = next_revision(reset_revision);
    let stale = crate::ProviderDemand {
        source_path: SourcePath::new("stale.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: None,
            trait_package: Some(sym("traits")),
            target_type_name: None,
            target_module_segments: Vec::new(),
            trait_name: sym("Stale"),
            trait_type_arguments: Vec::new(),
        },
    };
    let current = crate::ProviderDemand {
        source_path: SourcePath::new("current.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: None,
            trait_package: Some(sym("traits")),
            target_type_name: None,
            target_module_segments: Vec::new(),
            trait_name: sym("Current"),
            trait_type_arguments: Vec::new(),
        },
    };
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let database = fixture.database();
    let mut session = ExecutableFactSession {
        applied_provider_fact_revision: Some(initial_revision),
        applied_provider_changes: HashSet::from([stale.clone()]),
        ..ExecutableFactSession::default()
    };

    session.apply_provider_fact_worklist(
        &provider_fact_snapshot(current_revision, reset_revision, [current.clone()]),
        &database.db.context().type_store,
    );

    assert_eq!(
        session.applied_provider_fact_revision,
        Some(current_revision)
    );
    assert_eq!(session.applied_provider_changes, HashSet::from([current]));
    assert!(!session.applied_provider_changes.contains(&stale));
}

#[test]
fn provider_worklist_applies_removed_demands_without_resetting_its_lineage() {
    let reset_revision = new_revision();
    let first_revision = next_revision(reset_revision);
    let next_revision = next_revision(first_revision);
    let removed = crate::ProviderDemand {
        source_path: SourcePath::new("edited.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: None,
            trait_package: Some(sym("traits")),
            target_type_name: None,
            target_module_segments: Vec::new(),
            trait_name: sym("Removed"),
            trait_type_arguments: Vec::new(),
        },
    };
    let retained = crate::ProviderDemand {
        source_path: SourcePath::new("other.nia"),
        request: crate::ProviderRequest::TraitImpl {
            target_package: None,
            trait_package: Some(sym("traits")),
            target_type_name: None,
            target_module_segments: Vec::new(),
            trait_name: sym("Retained"),
            trait_type_arguments: Vec::new(),
        },
    };
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let database = fixture.database();
    let mut session = ExecutableFactSession::default();
    session.apply_provider_fact_worklist(
        &provider_fact_snapshot(
            first_revision,
            reset_revision,
            [removed.clone(), retained.clone()],
        ),
        &database.db.context().type_store,
    );

    let stats = session.apply_provider_fact_worklist(
        &provider_fact_snapshot(next_revision, reset_revision, [retained.clone()]),
        &database.db.context().type_store,
    );

    assert_eq!(stats.changes, 1);
    assert_eq!(stats.invalidating_changes, 1);
    assert_eq!(session.applied_provider_changes, HashSet::from([retained]));
    assert!(!session.applied_provider_changes.contains(&removed));
}

#[test]
fn body_activation_worklist_accumulates_until_consumed() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let entry_id = fixture.entry_id();
    let first_module = fixture.add_shallow_child(
        entry_id,
        "first",
        "main/first.nia",
        "pub fun first() i32 { 1 }",
    );
    let second_module = fixture.add_shallow_child(
        entry_id,
        "second",
        "main/second.nia",
        "pub fun second() i32 { 2 }",
    );
    assert!(fixture.graph.mark_semantic_selected(first_module));
    assert!(fixture.graph.mark_semantic_selected(second_module));
    let database = fixture.database();
    let _ = database.executable_provider_demands();

    assert!(fixture.graph.mark_process_used_paths(first_module));
    database.update(CompileRequest::new(fixture.program()));

    assert!(fixture.graph.mark_process_used_paths(second_module));
    database.update(CompileRequest::new(fixture.program()));

    let worklist = database.db.expect_get(BodyActivationWorklistQuery);
    let expected = HashMap::from([
        (
            fixture
                .graph
                .stable_key(entry_id)
                .expect("entry stable key")
                .clone(),
            entry_id,
        ),
        (
            fixture
                .graph
                .stable_key(first_module)
                .expect("first stable key")
                .clone(),
            first_module,
        ),
        (
            fixture
                .graph
                .stable_key(second_module)
                .expect("second stable key")
                .clone(),
            second_module,
        ),
    ]);
    assert_eq!(worklist.modules.as_ref(), &expected);

    let _ = database.executable_provider_demands();
    let session = database.db.context().executable_fact_session.lock();
    assert_eq!(
        session.applied_body_activations,
        expected.keys().cloned().collect()
    );
}

#[test]
fn content_identical_input_replacement_keeps_executable_facts_green() {
    let fixture = LoadedProgramFixture::new("main.nia", "pub fun main() i32 { 0 }");
    let revision = new_revision();
    let mut program = fixture.program();
    program.provider_fact_revision = revision;
    let database = CompilerDatabase::new(CompileRequest::new(program));
    let first_set = database.db.expect_get(ExecutableCheckedModulesQuery);
    let _ = database.executable_provider_demands();
    let before_update = database.query_trace().expect("query trace");

    let invalidation = database
        .update(CompileRequest::new(fixture.program()).with_timings(crate::TimingMode::Summary));

    assert!(
        invalidation.invalidated.is_empty(),
        "{:?}",
        invalidation.invalidated
    );
    let second_set = database.db.expect_get(ExecutableCheckedModulesQuery);
    let _ = database.executable_provider_demands();
    assert!(Arc::ptr_eq(&first_set, &second_set));
    assert!(!second_set.is_empty());
    let after_reuse = database.query_trace().expect("query trace");
    for name in [
        "body_activation_worklist",
        "executable_checked_modules",
        "executable_fact_epoch",
        "executable_provider_demands",
        "provider_fact_worklist",
    ] {
        assert_query_executions_unchanged(&before_update, &after_reuse, name);
    }
}

#[test]
fn persistent_module_resolution_observes_rebound_aliases() {
    let mut fixture = LoadedProgramFixture::new("main.nia", "");
    let entry = fixture.entry_id();
    let left = fixture.add_child(entry, "left", "left.nia", "");
    let right = fixture.add_child(entry, "right", "right.nia", "");
    let mut graph = fixture.graph;
    graph.bind_package_alias(entry, sym("dep"), left);
    let before = persistent_module_resolution_graph_fingerprint(&graph.clone().into()).unwrap();
    graph.bind_package_alias(entry, sym("dep"), right);
    let after = persistent_module_resolution_graph_fingerprint(&graph.into()).unwrap();
    assert_ne!(before, after);
}

#[test]
fn persistent_module_resolution_ignores_provider_allocation_order() {
    let fingerprint = |providers: [&str; 2]| {
        let mut fixture = LoadedProgramFixture::new("main.nia", "");
        let entry = fixture.entry_id();
        for name in providers {
            let provider = fixture.add_child(entry, name, &format!("{name}.nia"), "");
            fixture.graph.add_provider_dependency(entry, provider);
            fixture.graph.add_trait_impl_dependency(entry, provider);
            fixture
                .graph
                .add_import_provider_dependency(entry, sym("dep"), provider);
        }
        persistent_module_resolution_graph_fingerprint(&fixture.graph.into()).unwrap()
    };
    assert_eq!(
        fingerprint(["left", "right"]),
        fingerprint(["right", "left"])
    );
}
