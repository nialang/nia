// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn compiler_query_registry_covers_all_declared_query_contracts() {
    let descriptors = compiler_query_registry()
        .expect("create compiler query registry")
        .descriptors();

    assert_eq!(descriptors.len(), 162);
    assert!(
        !descriptors
            .iter()
            .any(|descriptor| descriptor.name == "module_graph_node")
    );
    for name in [
        "body_activation_worklist",
        "body_local_item_signatures",
        "compiler_cpu_features",
        "concrete_type_layout",
        "const_declaration_check",
        "constructor_check",
        "compiler_build_profile",
        "current_module_id",
        "executable_fact_epoch",
        "executable_reachability_plan",
        "full_body_resolution_inputs",
        "inferred_module_value_types",
        "module_graph_entry",
        "module_graph_path",
        "module_graph_parent",
        "module_graph_child",
        "module_graph_provider_dependencies",
        "module_package_identity",
        "module_lexical_using_scopes",
        "module_named_root",
        "module_package_root",
        "provider_fact_revision",
        "provider_fact_worklist",
        "signature_const_using_scopes",
    ] {
        assert!(
            descriptors.iter().any(|descriptor| descriptor.name == name),
            "missing precise graph fact query `{name}`"
        );
    }
    assert!(
        descriptors
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    assert!(descriptors.iter().all(|descriptor| {
        let expected_storage = if matches!(
            descriptor.name,
            "backend_item_plan" | "backend_module_item_plan" | "backend_module_finalization"
        ) {
            nia_query::QueryStoragePolicy::SingleConsumerOwned
        } else {
            nia_query::QueryStoragePolicy::CacheOwnedArc
        };
        let expected_provider = if matches!(descriptor.name, "backend_module_item_plan") {
            nia_query::QueryProviderPolicy::ExternallyPublished
        } else {
            nia_query::QueryProviderPolicy::KeyExecute
        };
        descriptor.context_type == std::any::type_name::<CompilerContext>()
            && descriptor.provider == expected_provider
            && descriptor.storage == expected_storage
    }));
    for descriptor in descriptors {
        let expected = match descriptor.name {
            "extension_provider_module_ids"
            | "extension_provider_module_eligibility"
            | "extension_provider_summary"
            | "loaded_modules"
            | "module_graph_child"
            | "module_graph_entry"
            | "module_graph_parent"
            | "module_graph_path"
            | "module_graph_provider_dependencies"
            | "module_named_root"
            | "module_package_root"
            | "module_path"
            | "module_source_version"
            | "analyzable_module_ids"
            | "program_signature_module_eligibility"
            | "program_signature_module_ids"
            | "provider_fact_revision"
            | "provider_fact_worklist"
            | "public_surface_module"
            | "semantic_module_ids"
            | "using_scope_module" => nia_query::QueryFingerprintPolicy::StableValue,
            "active_module_item_tree"
            | "abi_check"
            | "compiler_cpu_features"
            | "compiler_target"
            | "module_graph"
            | "type_resolution"
            | "type_lowering"
            | "signature_const_type_resolution"
            | "signature_const_type_lowering"
            | "signature_const_item_signatures"
            | "signature_const_type_normalization"
            | "signature_const_module"
            | "type_normalization"
            | "layout_type_normalization"
            | "layouts"
            | "executable_checked_module_facts"
            | "executable_final_body"
            | "executable_final_layout"
            | "executable_final_selection"
            | "executable_prechecked_module"
            | "executable_reachability_plan"
            | "final_const_module"
            | "final_const_values"
            | "final_trait_method_index"
            | "final_visible_trait_impls"
            | "active_module_item_tree_input"
            | "backend_module_function_instance_plan"
            | "backend_module_source_item_plan"
            | "body_activation_worklist"
            | "body_local_item_signatures"
            | "constructor_check"
            | "const_declaration_check"
            | "const_array_lengths"
            | "const_enum_values"
            | "const_module"
            | "const_values"
            | "current_module_id"
            | "declaration_active_module_item_tree"
            | "declaration_active_module_item_tree_input"
            | "declaration_module_item_tree"
            | "declaration_module_item_tree_input"
            | "declaration_type_lowering"
            | "declaration_type_resolution"
            | "executable_check_roots"
            | "executable_function_body"
            | "executable_static_init"
            | "executable_value_ref_item"
            | "executable_value_ref_item_index"
            | "extension_method_by_id"
            | "extension_provider_discovery_index"
            | "extension_provider_module_facts"
            | "extension_signature_module_input"
            | "extension_trait_impls_for_trait"
            | "extension_trait_signature_index"
            | "extension_trait_solving_module_facts"
            | "full_active_module_item_tree_input"
            | "full_active_module_item_tree"
            | "full_body_resolution_inputs"
            | "executable_fact_epoch"
            | "full_module_defs"
            | "full_module_item_tree"
            | "full_module_item_tree_input"
            | "lowered_function_body"
            | "local_resolution"
            | "module_public_surface"
            | "module_closure_functions"
            | "module_defs"
            | "module_item_tree"
            | "module_item_tree_input"
            | "module_origins"
            | "module_parse_errors"
            | "module_using_imports"
            | "module_using_scope"
            | "module_lexical_using_scopes"
            | "item_signatures"
            | "public_surface_module_facts"
            | "public_surface_scope"
            | "public_surface_type"
            | "public_surface_value"
            | "public_surfaces"
            | "public_using_scopes"
            | "program_trait_method_index"
            | "signature_const_item_tree"
            | "signature_const_using_scopes"
            | "signature_item_signatures"
            | "signature_item_signatures_semantic"
            | "signature_item_tree"
            | "signature_type_lowering"
            | "signature_type_lowering_semantic"
            | "signature_type_normalization"
            | "signature_type_resolution"
            | "signature_type_resolution_semantic"
            | "semantic_use_table"
            | "using_scope_type"
            | "using_scope_unresolved"
            | "using_scope_value"
            | "value_resolution"
            | "visible_extensions"
            | "visible_extension_scopes"
            | "visible_trait_impl_modules"
            | "visible_trait_impls"
            | "module_package_identity" => nia_query::QueryFingerprintPolicy::SemanticValue,
            _ => nia_query::QueryFingerprintPolicy::None,
        };
        assert_eq!(descriptor.fingerprint, expected, "{}", descriptor.name);
    }
}

#[test]
fn stable_type_graph_publication_remaps_session_handles() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub fun greet() Unit {}");
    let database = fixture.database();
    let append = database
        .db
        .context()
        .type_store
        .append_for_module(fixture.entry_id());
    let int_ty = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let pointer_ty = append.test_intern(nia_ty::TyKind::Pointer {
        is_readonly: true,
        elem: int_ty,
    });
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "demo".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[pointer_ty],
        )
        .unwrap();
    assert_eq!(graph.roots, vec![1]);
    assert_eq!(
        graph.nodes[0],
        nia_package_metadata::StableTypeNode::Primitive(3)
    );
    assert_eq!(
        graph.nodes[1],
        nia_package_metadata::StableTypeNode::Pointer {
            target: 0,
            readonly: true,
        }
    );
}

#[test]
fn stable_type_graph_order_is_independent_of_session_allocation_order() {
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let first = LoadedProgramFixture::new("src/main.nia", "pub fun greet() Unit {}");
    let first_db = first.database();
    let append = first_db
        .db
        .context()
        .type_store
        .append_for_module(first.entry_id());
    let i32_a = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let ptr_a = append.test_intern(nia_ty::TyKind::Pointer {
        is_readonly: true,
        elem: i32_a,
    });
    let tuple_a = append.test_intern(nia_ty::TyKind::Tuple(vec![i32_a]));
    let graph_a = first_db
        .stable_type_graph_for_roots(package.clone(), &[ptr_a, tuple_a])
        .unwrap();

    let second = LoadedProgramFixture::new("src/main.nia", "pub fun greet() Unit {}");
    let second_db = second.database();
    let append = second_db
        .db
        .context()
        .type_store
        .append_for_module(second.entry_id());
    let i32_b = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let tuple_b = append.test_intern(nia_ty::TyKind::Tuple(vec![i32_b]));
    let ptr_b = append.test_intern(nia_ty::TyKind::Pointer {
        is_readonly: true,
        elem: i32_b,
    });
    let graph_b = second_db
        .stable_type_graph_for_roots(package, &[ptr_b, tuple_b])
        .unwrap();

    assert_eq!(graph_a, graph_b);
    assert_eq!(
        nia_package_metadata::encode_type_graph(&graph_a).unwrap(),
        nia_package_metadata::encode_type_graph(&graph_b).unwrap()
    );
}

#[test]
fn stable_type_graph_publication_encodes_generic_parameter_identity() {
    let fixture =
        LoadedProgramFixture::new("src/main.nia", "pub fun identity[T](value: T) T { value }");
    let database = fixture.database();
    let append = database
        .db
        .context()
        .type_store
        .append_for_module(fixture.entry_id());
    let generic = append.test_intern(nia_ty::TyKind::GenericParam(sym("T")));
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "demo".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[generic],
        )
        .unwrap();
    assert_eq!(
        graph.nodes,
        vec![nia_package_metadata::StableTypeNode::GenericParam(
            sym("T").raw()
        )]
    );
}

#[test]
fn stable_type_graph_rehydrates_into_current_type_store() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct User {}");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let graph = nia_package_metadata::StableTypeGraph {
        nodes: vec![
            nia_package_metadata::StableTypeNode::Primitive(3),
            nia_package_metadata::StableTypeNode::Pointer {
                target: 0,
                readonly: true,
            },
        ],
        roots: vec![1],
    };
    let roots = database
        .rehydrate_stable_type_graph(
            &graph,
            &|definition: &nia_package_metadata::DefinitionId| {
                assert_eq!(definition.module.package, package);
                Ok(nia_ids::GlobalDefId {
                    module_id: fixture.entry_id(),
                    def_id: nia_ids::DefId(0),
                })
            },
        )
        .unwrap();
    assert_eq!(roots.len(), 1);
    assert!(matches!(
        database.db.context().type_store.get(roots[0]),
        Some(nia_ty::TyKind::Pointer {
            is_readonly: true,
            ..
        })
    ));
}

#[test]
fn stable_type_graph_publication_carries_trait_objects_and_projections() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub fun greet() Unit {}");
    let database = fixture.database();
    let append = database
        .db
        .context()
        .type_store
        .append_for_module(fixture.entry_id());
    let value = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let object = append.test_intern(nia_ty::TyKind::TraitObject {
        is_readonly: false,
        trait_id: nia_ty::TraitId::Builtin(nia_ids::BuiltinTrait::Iterator),
        trait_args: vec![value],
        trait_const_args: vec![],
        associated_type_bindings: vec![nia_ty::AssociatedTypeBindingTy {
            trait_id: None,
            trait_args: vec![],
            trait_const_args: vec![],
            name: sym("Item"),
            ty: value,
        }],
    });
    let projection = append.test_intern(nia_ty::TyKind::Projection {
        self_ty: value,
        trait_id: nia_ty::TraitId::Builtin(nia_ids::BuiltinTrait::Iterator),
        trait_args: vec![],
        trait_const_args: vec![],
        name: sym("Item"),
    });
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "traits".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[object, projection],
        )
        .unwrap();
    assert!(graph.nodes.iter().any(|node| matches!(
        node,
        nia_package_metadata::StableTypeNode::TraitObject { .. }
    )));
    assert!(graph.nodes.iter().any(|node| matches!(
        node,
        nia_package_metadata::StableTypeNode::Projection { .. }
    )));
    let bytes = nia_package_metadata::encode_type_graph(&graph).unwrap();
    assert_eq!(
        nia_package_metadata::decode_type_graph(&bytes).unwrap(),
        graph
    );
}

#[test]
fn stable_type_graph_publication_remaps_nominal_definition_identity() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct User {}");
    let database = fixture.database();
    let module = fixture.entry_id();
    let defs = database.db.get(FullModuleDefsQuery(module)).unwrap();
    let (def_id, _) = defs.semantic.defs.iter().next().unwrap();
    let append = database.db.context().type_store.append_for_module(module);
    let nominal = append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nia_ids::GlobalDefId {
            module_id: module,
            def_id,
        },
        args: Vec::new(),
        const_args: Vec::new(),
    });
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "demo".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[nominal],
        )
        .unwrap();
    let nia_package_metadata::StableTypeNode::Named(definition) = &graph.nodes[0] else {
        panic!("nominal type must publish as a stable definition identity");
    };
    assert_eq!(definition.module.path, "src/main.nia");
    assert_eq!(definition.name, "User");
}

#[test]
fn stable_type_graph_publication_preserves_nominal_type_arguments() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct Box[T] {}");
    let database = fixture.database();
    let module = fixture.entry_id();
    let defs = database.db.get(FullModuleDefsQuery(module)).unwrap();
    let (def_id, _) = defs.semantic.defs.iter().next().unwrap();
    let append = database.db.context().type_store.append_for_module(module);
    let argument = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let nominal = append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nia_ids::GlobalDefId {
            module_id: module,
            def_id,
        },
        args: vec![argument],
        const_args: Vec::new(),
    });
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "demo".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[nominal],
        )
        .unwrap();
    assert!(matches!(
        &graph.nodes[1],
        nia_package_metadata::StableTypeNode::NamedApplied { arguments, .. } if arguments == &vec![0]
    ));
}

#[test]
fn stable_const_arguments_preserve_declared_type_identity() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct Box {}");
    let database = fixture.database();
    let module = fixture.entry_id();
    let defs = database.db.get(FullModuleDefsQuery(module)).unwrap();
    let (def_id, _) = defs.semantic.defs.iter().next().unwrap();
    let append = database.db.context().type_store.append_for_module(module);
    let make = |ty| {
        append.test_intern(nia_ty::TyKind::Nominal {
            def_id: nia_ids::GlobalDefId {
                module_id: module,
                def_id,
            },
            args: vec![],
            const_args: vec![nia_ty::ConstGenericArg {
                ty,
                value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(4)),
            }],
        })
    };
    let u8_ty = append.test_primitive(nia_ty::PrimitiveTy::U8);
    let usize_ty = append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let graph = database
        .stable_type_graph_for_roots(
            nia_package_metadata::PackageId {
                namespace: "example".into(),
                name: "const-types".into(),
                version: "1.0.0".parse().unwrap(),
            },
            &[make(u8_ty), make(usize_ty)],
        )
        .unwrap();
    assert_eq!(graph.roots.len(), 2);
    let argument_types = graph
        .nodes
        .iter()
        .filter_map(|node| match node {
            nia_package_metadata::StableTypeNode::NamedApplied {
                const_arguments, ..
            } => Some(const_arguments[0].ty),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(argument_types.len(), 2);
}

#[test]
fn stable_type_graph_publication_uses_explicit_definition_package_resolver() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct User {}");
    let database = fixture.database();
    let module = fixture.entry_id();
    let dependency = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "dependency".into(),
        version: "2.0.0".parse().unwrap(),
    };
    let defs = database.db.get(FullModuleDefsQuery(module)).unwrap();
    let (def_id, _) = defs.semantic.defs.iter().next().unwrap();
    let append = database.db.context().type_store.append_for_module(module);
    let nominal = append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nia_ids::GlobalDefId {
            module_id: module,
            def_id,
        },
        args: Vec::new(),
        const_args: Vec::new(),
    });
    let graph = database
        .stable_type_graph_for_roots_with_resolver(&[nominal], &|resolved: nia_ids::GlobalDefId| {
            assert_eq!(resolved.module_id, module);
            Ok(dependency.clone())
        })
        .unwrap();
    let nia_package_metadata::StableTypeNode::Named(definition) = &graph.nodes[0] else {
        panic!("nominal type must publish as a stable definition identity");
    };
    assert_eq!(definition.module.package, dependency);
}

#[test]
fn stable_type_graph_round_trips_closure_owner_instance() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub fun greet() Unit {}");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let defs = database
        .db
        .get(FullModuleDefsQuery(fixture.entry_id()))
        .unwrap();
    let (def_id, _) = defs.semantic.defs.iter().next().unwrap();
    let append = database
        .db
        .context()
        .type_store
        .append_for_module(fixture.entry_id());
    let value = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let closure = append.test_intern(nia_ty::TyKind::ClosureState {
        closure_id: nia_ids::ClosureId {
            owner: nia_ids::GlobalDefId {
                module_id: fixture.entry_id(),
                def_id,
            },
            ordinal: 3,
        },
        owner_instance: Some(nia_ty::ClosureOwnerInstance {
            arg_module_id: fixture.entry_id(),
            self_arg: None,
            args: vec![value],
            const_args: vec![nia_ty::ConstGenericArg {
                ty: value,
                value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(7)),
            }],
        }),
        captures: vec![value],
        params: vec![],
        return_type: value,
    });

    let graph = database
        .stable_type_graph_for_roots(package.clone(), &[closure])
        .unwrap();
    let nia_package_metadata::StableTypeNode::ClosureState {
        owner_instance: Some(owner_instance),
        ..
    } = &graph.nodes[1]
    else {
        panic!("closure owner instance was not published");
    };
    assert_eq!(owner_instance.arg_module.package, package);
    assert_eq!(owner_instance.args, vec![0]);
    assert_eq!(owner_instance.const_args.len(), 1);

    let index = database
        .stable_definition_index(&|_| Ok(package.clone()))
        .unwrap();
    let roots = database
        .rehydrate_stable_type_graph(&graph, &index)
        .unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(
        database.db.context().type_store.get(roots[0]),
        database.db.context().type_store.get(closure)
    );
}

#[test]
fn stable_definition_index_remaps_current_session_identities() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub fun greet() () {}");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let index = database
        .stable_definition_index(&|_| Ok(package.clone()))
        .unwrap();
    let identity = nia_package_metadata::DefinitionId {
        module: nia_package_metadata::ModuleId {
            package,
            path: "src/main.nia".into(),
        },
        name: "greet".into(),
        kind: 2,
        disambiguator: 0,
        owner: None,
    };
    let resolved = index.definition_for_identity(&identity).unwrap();
    assert_eq!(resolved.module_id, fixture.entry_id());
    assert_eq!(index.len(), 1);
    let module = identity.module.clone();
    assert_eq!(module.package, identity.module.package);
    assert_eq!(module.path, "src/main.nia");
    assert_eq!(index.module(&module), Some(fixture.entry_id()));
    assert_eq!(index.module_len(), 1);
}

#[test]
fn stable_module_index_keeps_package_identity_in_the_lookup_key() {
    let first = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "first".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let second = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "second".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let mut index = StableModuleIndex::new();
    let allocator = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
    let first_module = allocator.allocate().expect("allocate module ID");
    let second_module = allocator.allocate().expect("allocate module ID");
    index.insert(
        nia_package_metadata::ModuleId {
            package: first.clone(),
            path: "src/root.nia".into(),
        },
        first_module,
    );
    index.insert(
        nia_package_metadata::ModuleId {
            package: second.clone(),
            path: "src/root.nia".into(),
        },
        second_module,
    );
    assert_eq!(index.len(), 2);
    assert_eq!(
        index.module(&nia_package_metadata::ModuleId {
            package: first,
            path: "src/root.nia".into(),
        }),
        Some(first_module)
    );
    assert_eq!(
        index.module(&nia_package_metadata::ModuleId {
            package: second,
            path: "src/root.nia".into(),
        }),
        Some(second_module)
    );
}

#[test]
fn stable_module_index_uses_explicit_module_package_resolution() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "fun main() () {}");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let entry = fixture.entry_id();
    let index = database
        .stable_module_index(&|module| {
            assert_eq!(module, entry);
            Ok(package.clone())
        })
        .unwrap();
    assert_eq!(index.len(), 1);
    assert_eq!(
        index.module(&nia_package_metadata::ModuleId {
            package,
            path: "src/main.nia".into(),
        }),
        Some(entry)
    );
}

#[test]
fn loaded_definition_resolver_validates_stable_identity() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub struct User {}");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let index = database
        .stable_definition_index(&|_| Ok(package.clone()))
        .unwrap();
    let definition = index
        .iter()
        .find_map(|(identity, _)| (identity.name == "User").then_some(identity))
        .expect("stable User identity");
    let resolved = database
        .resolve_loaded_definition(definition, &package)
        .unwrap();
    assert_eq!(resolved.module_id, fixture.entry_id());
    assert!(
        database
            .resolve_loaded_definition(
                definition,
                &nia_package_metadata::PackageId {
                    namespace: "other".into(),
                    name: "demo".into(),
                    version: "1.0.0".parse().unwrap(),
                }
            )
            .is_err()
    );
}

#[test]
fn loaded_definition_resolver_handles_nested_identity() {
    let fixture = LoadedProgramFixture::new("src/main.nia", "pub enum User { Value }");
    let database = fixture.database();
    let package = nia_package_metadata::PackageId {
        namespace: "example".into(),
        name: "demo".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let index = database
        .stable_definition_index(&|_| Ok(package.clone()))
        .unwrap();
    let variant = index
        .iter()
        .find_map(|(identity, _)| (identity.name == "Value").then_some(identity))
        .expect("stable variant identity");
    let resolved = database
        .resolve_loaded_definition(variant, &package)
        .unwrap();
    assert_eq!(resolved.module_id, fixture.entry_id());
}

#[test]
fn public_options_flow_through_compiler_query_context() {
    for level in [
        NiaOptimizationLevel::O0,
        NiaOptimizationLevel::O1,
        NiaOptimizationLevel::O2,
        NiaOptimizationLevel::O3,
        NiaOptimizationLevel::Os,
        NiaOptimizationLevel::Oz,
    ] {
        let fixture = LoadedProgramFixture::new(
            "main.nia",
            r#"
static zeroes: [i32; 4] = [0; 4];

fun main() i32 {
zeroes[0]
}
"#,
        );
        let checked =
            CompilerDatabase::new(CompileRequest::new(fixture.program()).with_optimization(level))
                .codegen_program();
        let policy = level.policy();

        assert!(
            checked.diagnostics.is_empty(),
            "{level:?}: {:?}",
            checked.diagnostics
        );
        assert_eq!(checked.optimization, policy, "{level:?}");
        assert_eq!(checked.backend_lowering.optimization, policy, "{level:?}");
        assert_eq!(
            checked
                .backend_lowering
                .optimization_report
                .enabled_global_passes,
            if policy.prefer_size || policy.const_fold.at_least(nia_opt::OptimizationDepth::Full) {
                vec!["simplify-static-init"]
            } else {
                Vec::new()
            },
            "{level:?}"
        );
    }
}

#[test]
fn compiler_database_exposes_query_trace() {
    let fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let database = CompilerDatabase::new(CompileRequest::new(fixture.program()));

    let checked = database.check_program();
    let trace = database.query_trace().expect("query trace");

    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    assert!(trace.dependencies.iter().any(|dependency| {
        dependency.from.name == "checked_program" && dependency.to.name == "checked_module_ids"
    }));
}

#[test]
fn canceled_provider_settlement_can_retry_cached_queries() {
    let fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let database = CompilerDatabase::new(CompileRequest::new(fixture.program()));
    let cancel = nia_query::CancellationToken::default();
    let interrupted = crate::query::settlement::settle_provider_worklist(
        &database,
        None,
        crate::ProviderDemandSetKind::EntryCheck,
        |database| {
            let checked = database.entry_check_program_once()?;
            cancel.cancel();
            Ok(checked)
        },
        crate::query::settlement::checked_provider_demands,
        Some(&cancel),
    );
    assert!(matches!(interrupted, Err(QueryError::Canceled)));
    let retry = nia_query::CancellationToken::default();
    assert!(
        database
            .analyze_entry_program_with_cancellation(Some(&retry))
            .unwrap()
            .diagnostics
            .is_empty()
    );
}

#[test]
fn compiler_update_rejects_untracked_snapshot_provider() {
    let fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let database =
        crate::query::CompilerDatabase::new_for_test(CompileRequest::new(fixture.program()));

    let error = database
        .update(CompileRequest::new(fixture.program()))
        .expect_err("untracked snapshot provider must be rejected");

    let QueryError::Internal(ice) = error else {
        panic!("expected structured ICE");
    };
    assert!(ice.message.contains("tracked loader fact provider"));
}

#[test]
fn compiler_query_providers_can_override_query_execution() {
    fn no_analyzable_modules(_: &QueryDb<CompilerContext>) -> QueryResult<StableModuleSequence> {
        Ok(StableModuleSequence::default())
    }

    let providers = CompilerQueryProviders {
        analyzable_module_ids: no_analyzable_modules,
        ..CompilerQueryProviders::default()
    };
    let fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let checked =
        compiler_database_with_providers(CompileRequest::new(fixture.program()), providers)
            .expect("create compiler database")
            .codegen_program()
            .expect("overridden codegen program");

    assert!(checked.modules.is_empty());
}

#[test]
fn missing_loaded_module_id_propagates_query_failure() {
    fn unknown_module_id() -> ModuleId {
        let module_ids = nia_ids::ModuleIdAllocator::new().expect("create module ID allocator");
        module_ids.allocate().expect("allocate module ID");
        module_ids.allocate().expect("allocate module ID")
    }

    fn unknown_checked_module(_: &QueryDb<CompilerContext>) -> QueryResult<Vec<ModuleId>> {
        Ok(vec![unknown_module_id()])
    }

    let providers = CompilerQueryProviders {
        checked_module_ids: unknown_checked_module,
        ..CompilerQueryProviders::default()
    };
    let fixture = LoadedProgramFixture::new("main.nia", "fun main() i32 { 0 }");
    let database = compiler_database_with_providers(
        CompileRequest::new(fixture.program()).with_optimization(NiaOptimizationLevel::Oz),
        providers,
    )
    .expect("create compiler database");
    let missing_module = unknown_module_id();
    for error in [
        database
            .db
            .get(ModulePathQuery(missing_module))
            .expect_err("missing module path should be a query error"),
        database
            .db
            .get(ModuleItemTreeQuery(missing_module))
            .expect_err("missing module item tree should propagate its input query error"),
        database
            .db
            .get(ModuleDefsQuery(missing_module))
            .expect_err("module definitions should propagate a missing item tree error"),
        database
            .db
            .get(TypeResolutionQuery(missing_module))
            .expect_err("type resolution should propagate a missing module input"),
        database
            .db
            .get(TypeNormalizationQuery(missing_module))
            .expect_err("type normalization should propagate a missing module input"),
        database
            .db
            .get(SemanticUseTableQuery(missing_module))
            .expect_err("semantic uses should propagate a missing module input"),
        database
            .db
            .get(ConstModuleQuery(missing_module))
            .expect_err("const lowering should propagate a missing module input"),
        database
            .db
            .get(SignatureConstModuleQuery(missing_module))
            .expect_err("signature const lowering should propagate a missing module input"),
        database
            .db
            .get(ConstArrayLengthsQuery(missing_module))
            .expect_err("const array lengths should propagate a missing module input"),
        database
            .db
            .get(ConstEnumValuesQuery(missing_module))
            .expect_err("const enum values should propagate a missing module input"),
        database
            .db
            .get(ConstValuesQuery(missing_module))
            .expect_err("const values should propagate a missing module input"),
        database
            .db
            .get(ConstQuery(missing_module))
            .expect_err("const checking should propagate a missing module input"),
        database
            .db
            .get(SignatureLayoutsQuery(missing_module))
            .expect_err("signature layouts should propagate a missing module input"),
        database
            .db
            .get(LayoutsQuery(missing_module))
            .expect_err("layouts should propagate a missing module input"),
        database
            .db
            .get(StaticCheckQuery(missing_module))
            .expect_err("static checking should propagate a missing module input"),
        database
            .db
            .get(BodyCheckQuery(missing_module))
            .expect_err("body checking should propagate a missing module input"),
        database
            .db
            .get(InferredModuleValueTypesQuery(missing_module))
            .expect_err("module value type inference should propagate a missing module input"),
        database
            .db
            .get(FullBodyResolutionInputsQuery(missing_module))
            .err()
            .expect("body resolution inputs should propagate a missing module input"),
        database
            .db
            .get(CheckedModuleQuery(missing_module))
            .expect_err("checked modules should propagate a missing module input"),
        database
            .db
            .get(CheckedProgramQuery)
            .expect_err("checked program aggregation should propagate a missing module input"),
        database
            .db
            .get(FlowCheckQuery(missing_module))
            .expect_err("flow checking should propagate a missing module input"),
        database
            .db
            .get(ModuleAbiSignatureFactsQuery(missing_module))
            .expect_err("ABI signature facts should propagate a missing module input"),
        database
            .db
            .get(AbiCheckQuery(missing_module))
            .expect_err("ABI checking should propagate a missing module input"),
        database
            .db
            .get(ExtensionSignatureModuleInputQuery(missing_module))
            .expect_err("extension signature input should propagate a missing module input"),
        database
            .db
            .get(ExtensionTraitSolvingModuleFactsQuery(missing_module))
            .expect_err("extension trait facts should propagate a missing module input"),
        database
            .db
            .get(ExtensionProviderValidationFactsQuery(missing_module))
            .expect_err("extension validation should propagate a missing module input"),
        database
            .db
            .get(VisibleExtensionsQuery(missing_module))
            .expect_err("visible extensions should propagate a missing module input"),
        database
            .db
            .get(ExecutableValueRefEdgesQuery(GlobalDefId {
                module_id: missing_module,
                def_id: nia_ids::DefId(0),
            }))
            .expect_err("value-ref edges should propagate a missing module input"),
    ] {
        assert!(matches!(error, QueryError::InvalidInput { .. }));
        assert!(
            error
                .to_string()
                .contains(&format!("missing loaded module {missing_module:?}"))
        );
    }

    let error = database
        .analyze_program()
        .expect_err("public analysis must propagate a missing module query failure");
    assert!(matches!(error, QueryError::InvalidInput { .. }));
    assert!(
        error
            .to_string()
            .contains(&format!("missing loaded module {:?}", unknown_module_id()))
    );
}
