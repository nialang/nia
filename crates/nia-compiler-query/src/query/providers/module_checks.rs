// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub(super) fn provide_layouts(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleLayouts> {
    time_module_provider(db, "layouts", module_id, || {
        let type_lowering = type_lowering_semantic(db, module_id)?;
        let item_signatures = item_signatures_semantic(db, module_id)?;
        let mut root_types = item_signatures.type_roots();
        root_types.extend(type_lowering.explicit_type_roots());
        root_types.sort_unstable();
        root_types.dedup();
        let layouts = with_module_layout_input(db, module_id, &root_types, |input| {
            nia_layout::compute_layouts_with_program_context(input)
        })?;
        store_module_layouts(db.context(), layouts)
    })
}

/// Lays out one concrete type in `module_id`'s context, for a type that no
/// layout product roots: one created while checking, such as `W[u8]` from
/// `where W[T]: Sized` at a call with `T = u8`.
pub(super) fn provide_concrete_type_layout(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    ty: InternedTyId,
) -> QueryResult<bool> {
    with_module_layout_input(db, module_id, &[], |input| {
        let normalized = input.normalized.get(&ty).copied().unwrap_or(ty);
        let layouts = nia_layout::compute_layouts_for_roots_with_program_context(
            input,
            nia_layout::LayoutRoots {
                types: &[ty],
                structs: &[],
                unions: &[],
            },
        )?;
        Ok(layouts.types.contains_key(&normalized))
    })
}

/// Runs `compute` on the layout input of `module_id`: its definitions,
/// signatures, normalized types and array lengths, with every other module's
/// layout facts reachable through the program context. Every module layout
/// computation shares this one wiring.
fn with_module_layout_input<T>(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
    root_types: &[InternedTyId],
    compute: impl FnOnce(nia_layout::LayoutComputationInput<'_>) -> nia_ice::IceResult<T>,
) -> QueryResult<T> {
    let defs = full_module_defs_semantic(db, module_id)?;
    let type_normalization = db.get(LayoutTypeNormalizationQuery(module_id))?;
    let item_signatures = item_signatures_semantic(db, module_id)?;
    let array_lengths = db.get(ConstArrayLengthsQuery(module_id))?;
    let type_normalization = type_normalization.resolve_array_lengths(
        module_id,
        &db.context().type_store,
        root_types,
        &|id| array_lengths.symbolic.get(id).map(|arg| arg.value.clone()),
    )?;
    let target = compiler_target_data_layout(db)?;
    let symbols = db.context().symbols();
    let query_failure = RefCell::new(None);
    let layout_query = |module_id| {
        capture_query_failure(&query_failure, db.get(SignatureLayoutsQuery(module_id)))
            .map(|layouts| Arc::clone(&layouts.semantic))
    };
    let local_array_lengths = |id| array_lengths.length(&id);
    let program_array_lengths = |id: nia_ids::GlobalConstExprId| {
        capture_query_failure(&query_failure, db.get(ConstArrayLengthsQuery(id.module_id)))
            .and_then(|array_lengths| array_lengths.length(&id))
    };
    let type_signatures = |def_id: GlobalDefId| {
        capture_query_failure(
            &query_failure,
            db.get(SignatureItemSignaturesQuery(
                def_id.module_id,
                nia_item_tree::SignatureItemSet::Types,
            )),
        )
    };
    let program_struct = |def_id: GlobalDefId| {
        type_signatures(def_id).and_then(|signatures| {
            signatures
                .semantic
                .structs
                .get(&def_id.def_id)
                .cloned()
                .map(|signature| ProgramStructSignature { signature })
        })
    };
    let program_union = |def_id: GlobalDefId| {
        type_signatures(def_id).and_then(|signatures| {
            signatures
                .semantic
                .unions
                .get(&def_id.def_id)
                .cloned()
                .map(|signature| ProgramUnionSignature { signature })
        })
    };
    let program_enum = |def_id: GlobalDefId| {
        type_signatures(def_id).and_then(|signatures| {
            signatures
                .semantic
                .enums
                .get(&def_id.def_id)
                .cloned()
                .map(|signature| ProgramEnumSignature { signature })
        })
    };
    let program_type_alias = |def_id: GlobalDefId| {
        type_signatures(def_id).and_then(|signatures| {
            signatures
                .semantic
                .type_aliases
                .get(&def_id.def_id)
                .cloned()
                .map(|signature| ProgramTypeAliasSignature { signature })
        })
    };
    let result = compute(nia_layout::LayoutComputationInput {
        type_store: &db.context().type_store,
        defs: &defs,
        signatures: &item_signatures,
        root_types,
        normalized: &type_normalization.normalized,
        array_lengths: &local_array_lengths,
        target,
        program: nia_layout::ProgramLayoutContext {
            const_argument: Some(&|arg| {
                const_eval::evaluate_const_argument_capturing_failure(
                    db,
                    &query_failure,
                    arg,
                    ConstWitnessScope::Requester(module_id),
                )
            }),
            symbols: Some(&symbols),
            layouts: Some(&layout_query),
            array_lengths: Some(&program_array_lengths),
            struct_: Some(&program_struct),
            union: Some(&program_union),
            enum_: Some(&program_enum),
            type_alias: Some(&program_type_alias),
            resolve_const_sites: Some(&|ty| {
                const_eval::resolve_declaration_const_sites(
                    db,
                    &query_failure,
                    module_id,
                    ty,
                    &|other| {
                        capture_query_failure(&query_failure, db.get(ConstArrayLengthsQuery(other)))
                    },
                )
            }),
            ..Default::default()
        },
    })?;
    match query_failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(result),
    }
}

pub(super) fn provide_signature_layouts(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleLayouts> {
    store_module_layouts(
        db.context(),
        signature_layouts_for_types(db, module_id, None)?,
    )
}

pub(super) fn provide_abi_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleAbiCheck> {
    let defs = full_module_defs_semantic(db, module_id)?;
    let function_signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Functions,
    ))?;
    let type_signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Types,
    ))?;
    let value_signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Values,
    ))?;
    let program = db.get(ProgramAbiSignaturesQuery)?;
    let mut abi_check = nia_abi_check::check_module_abi_families_with_program_signatures(
        &defs,
        db.context().type_store(),
        nia_abi_check::ModuleAbiSignatures {
            functions: &function_signatures.semantic.functions,
            structs: &type_signatures.semantic.structs,
            unions: &type_signatures.semantic.unions,
            enums: &type_signatures.semantic.enums,
            type_aliases: &type_signatures.semantic.type_aliases,
            globals: &value_signatures.semantic.globals,
        },
        nia_abi_check::ProgramAbiSignatures {
            structs: &program.structs,
            unions: &program.unions,
            enums: &program.enums,
            type_aliases: &program.type_aliases,
        },
        *db.get(CompilerTargetQuery)?,
    )?;
    let diagnostics = std::mem::take(&mut abi_check.diagnostics);
    Ok(ModuleAbiCheck {
        semantic: Arc::new(abi_check),
        diagnostics: db.context().diagnostic_store.bundle(diagnostics)?,
    })
}

pub(super) fn provide_static_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleStaticCheck> {
    let active_item_tree = db.get(FullActiveModuleItemTreeQuery(module_id))?;
    let defs = full_module_defs_semantic(db, module_id)?;
    let values = value_resolution_semantic(db, module_id)?;
    let locals = local_resolution_semantic(db, module_id)?;
    let semantic_uses = db.get(SemanticUseTableQuery(module_id))?;
    let symbols = db.context().symbols();
    let signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Values,
    ))?;
    let const_eval = db.get(ConstValuesQuery(module_id))?;
    let query_failure = RefCell::new(None);
    let program_defs =
        |module_id| capture_query_failure(&query_failure, full_module_defs_semantic(db, module_id));
    let program_const_values =
        |module_id| capture_query_failure(&query_failure, db.get(ConstValuesQuery(module_id)));
    let mut static_check = nia_static_check::check_module_static_initializers_with_signatures(
        nia_static_check::StaticCheckPreciseInput {
            active_item_tree: &active_item_tree,
            defs: &defs,
            values: &values,
            locals: &locals,
            semantic_uses: &semantic_uses,
            symbols: &symbols,
            signatures: nia_static_check::StaticCheckSignatures {
                globals: &signatures.semantic.globals,
            },
            const_eval: &const_eval,
            program_defs: &program_defs,
            program_const: &program_const_values,
            target: db.get(CompilerTargetQuery)?.as_ref(),
        },
    );
    match query_failure.into_inner() {
        Some(error) => Err(error),
        None => {
            let diagnostics = std::mem::take(&mut static_check.diagnostics);
            Ok(ModuleStaticCheck {
                semantic: Arc::new(static_check),
                diagnostics: db.context().diagnostic_store.bundle(diagnostics)?,
            })
        }
    }
}

pub(super) fn provide_flow_check(
    db: &QueryDb<CompilerContext>,
    module_id: ModuleId,
) -> QueryResult<ModuleFlowCheck> {
    let active_item_tree = db.get(FullActiveModuleItemTreeQuery(module_id))?;
    let signatures = db.get(SignatureItemSignaturesQuery(
        module_id,
        nia_item_tree::SignatureItemSet::Functions,
    ))?;
    let mut flow_check = nia_flow_check::check_active_module_flow_with_signatures(
        &active_item_tree,
        db.context().type_store(),
        nia_flow_check::FlowCheckSignatures {
            functions: &signatures.semantic.functions,
        },
    );
    let diagnostics = std::mem::take(&mut flow_check.diagnostics);
    Ok(ModuleFlowCheck {
        semantic: Arc::new(flow_check),
        diagnostics: db.context().diagnostic_store.bundle(diagnostics)?,
    })
}
