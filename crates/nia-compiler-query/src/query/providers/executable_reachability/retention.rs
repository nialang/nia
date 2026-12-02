// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub(in crate::query) fn prepare_unchanged_body_retention(
    db: &QueryDb<CompilerContext>,
    session: &ExecutableFactSession,
    module_versions: &HashMap<ModuleId, nia_source::SourceVersion>,
    tracks_source_grammar: bool,
    provider_facts: &crate::ProviderFactSnapshot,
    body_activations: &BodyActivationWorklist,
) -> QueryResult<HashMap<ModuleId, UnchangedBodyRetention>> {
    if !tracks_source_grammar
        || session.module_versions.len() != module_versions.len()
        || provider_facts.demands() != &session.applied_provider_changes
        || session
            .applied_provider_fact_revision
            .is_some_and(|revision| provider_facts.reset_revision().is_newer_than(revision))
        || body_activations.modules.len() != session.applied_body_activations.len()
        || body_activations
            .modules
            .keys()
            .any(|key| !session.applied_body_activations.contains(key))
    {
        return Ok(HashMap::new());
    }
    let mut changed_modules = session
        .module_versions
        .iter()
        .filter(|(module, version)| module_versions.get(module) != Some(*version));
    let Some((&module_id, old_version)) = changed_modules.next() else {
        return Ok(HashMap::new());
    };
    let Some(&version) = module_versions.get(&module_id) else {
        return Ok(HashMap::new());
    };
    if changed_modules.next().is_some() || old_version.id != version.id {
        return Ok(HashMap::new());
    }
    let Some(previous) = session.modules.get(&module_id) else {
        return Ok(HashMap::new());
    };
    // The session holds facts used to plan reachability. Its final typed IR
    // is lowered separately, so source locations come from the current AST.
    if !previous.checked_globals.is_empty()
        || !previous.body_ir.function_bodies.is_empty()
        || !previous.body_ir.global_inits.is_empty()
        || !previous.unowned_provider_demands.is_empty()
        || !previous.global_type_issues.is_empty()
        || !previous.body_check_rejections.initializers.is_empty()
        || previous.diagnostic_owners.len() != previous.diagnostics.len()
        || previous.diagnostic_owners.iter().any(Option::is_none)
    {
        return Ok(HashMap::new());
    }

    let active_item_tree = Arc::clone(&db.get(FullActiveModuleItemTreeQuery(module_id))?);
    if !previous.active_item_tree.declaration_eq(&active_item_tree)
        || active_item_tree.items.iter().any(|item| {
            !matches!(
                item.kind,
                nia_item_tree::ItemTreeNodeKind::Function(_)
                    | nia_item_tree::ItemTreeNodeKind::Using(_)
            )
        })
    {
        return Ok(HashMap::new());
    }
    let Some(source_text) = db.context().loader_facts().module_source_text(module_id)? else {
        return Ok(HashMap::new());
    };
    let edit = nia_syntax::TextEdit::between(&previous.source_text, &source_text);
    let defs = full_module_defs_semantic(db, module_id)?;
    if [&previous.defs, &defs].iter().any(|defs| {
        defs.defs
            .iter()
            .any(|(_, def)| def.kind == nia_defs::DefKind::Global)
    }) {
        return Ok(HashMap::new());
    }
    let old_functions = function_items_by_global_id(&previous.active_item_tree, &previous.defs);
    let new_functions = function_items_by_global_id(&active_item_tree, &defs);
    if old_functions.len() != new_functions.len()
        || old_functions
            .keys()
            .any(|id| !new_functions.contains_key(id))
    {
        return Ok(HashMap::new());
    }
    // Restrict the edit to one runtime body in both trees. Text and item
    // position checks then prove that the other functions' child paths remain
    // valid, and that neither declarations nor const bodies were edited.
    let replacement_end = edit.span.start + edit.replacement.len();
    let edited_function = old_functions.iter().find_map(|(id, old)| {
        let old_body = old.body.as_ref()?;
        let new_body = new_functions[id].body.as_ref()?;
        (!old.is_const
            && old_body.span.start < edit.span.start
            && edit.span.end < old_body.span.end
            && new_body.span.start < edit.span.start
            && replacement_end < new_body.span.end)
            .then_some(*id)
    });
    let Some(edited_function) = edited_function else {
        return Ok(HashMap::new());
    };

    let resolution = db.get(FullBodyResolutionInputsQuery(module_id))?;
    // Const expression handles can be embedded in interned types. They carry
    // a source revision, so these products need fresh type facts.
    if !db
        .get(TypeLoweringQuery(module_id))?
        .semantic
        .const_exprs
        .is_empty()
    {
        return Ok(HashMap::new());
    }
    let map_node = |key: nia_node_id::VersionedNodeKey| {
        key.with_source_edit(version.revision, edit.span, edit.replacement.len())
    };
    // Local constants are evaluated by a separate module product, including
    // calls whose values can depend on source coordinates.
    if [&previous.locals, &resolution.locals]
        .iter()
        .any(|resolution| {
            resolution
                .locals
                .iter()
                .any(|(_, local)| local.kind == nia_local_resolve::LocalKind::ConstBinding)
        })
    {
        return Ok(HashMap::new());
    }
    let local_defs = &resolution.locals.node_local_defs;
    let mut local_ids = vec![None; previous.locals.locals.len()];
    for (key, &old_id) in previous.locals.node_local_defs.iter() {
        let Some(new_id) = local_defs.get(&map_node(key)) else {
            continue;
        };
        local_ids[old_id.0 as usize] = Some(*new_id);
    }
    let diagnosed = previous
        .diagnostic_owners
        .iter()
        .copied()
        .flatten()
        .collect::<HashSet<_>>();
    let functions = previous
        .semantic_facts
        .function_facts
        .iter()
        .filter_map(|(&id, facts)| {
            let old = old_functions.get(&id)?;
            let new = new_functions.get(&id)?;
            if id == edited_function
                || old.is_const
                || old.body.is_none()
                || !old.generics.is_empty()
                || diagnosed.contains(&id)
                || previous.body_check_rejections.functions.contains(&id)
                || !previous.checked_functions.contains(&id)
                || map_node(old.node_key.clone()) != new.node_key
                || old
                    .span
                    .shifted_after_edit(edit.span, edit.replacement.len())
                    != new.span
                || previous.source_text.get(old.span.start..old.span.end)?
                    != source_text.get(new.span.start..new.span.end)?
                || !function_facts_can_cross_source_edit(previous, id, facts)
            {
                return None;
            }
            let facts = facts.remap_source(map_node, |id| {
                local_ids.get(id.0 as usize).copied().flatten()
            })?;
            Some((id, facts))
        })
        .collect::<HashMap<_, _>>();
    if functions.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(HashMap::from([(
        module_id,
        UnchangedBodyRetention {
            functions,
            defs,
            active_item_tree,
            source_text,
            locals: Arc::clone(&resolution.locals),
        },
    )]))
}

fn function_facts_can_cross_source_edit(
    module: &ExecutableFactModuleState,
    function: GlobalDefId,
    facts: &nia_sema_ir::FunctionSemanticFacts,
) -> bool {
    facts.generic_instantiations.is_empty()
        && facts.node_array_repeat_counts.is_empty()
        && facts.node_associated_const_projections.is_empty()
        && module
            .provider_demands_by_function
            .get(&function)
            .is_none_or(HashSet::is_empty)
        && facts.global_value_uses.iter().all(|reference| {
            reference.module_id == module.module_id
                && module
                    .defs
                    .defs
                    .get(reference.def_id)
                    .is_some_and(|definition| definition.kind == nia_defs::DefKind::Function)
        })
        && facts
            .node_function_references
            .values()
            .all(|reference| reference.args.is_empty() && reference.const_args.is_empty())
        && facts.node_resolved_calls.values().all(|call| {
            matches!(
                call,
                nia_sema_ir::ResolvedCall::BuiltinFunction { .. }
                    | nia_sema_ir::ResolvedCall::Function(_)
                    | nia_sema_ir::ResolvedCall::BuiltinTraitMethod { .. }
                    | nia_sema_ir::ResolvedCall::BuiltinMethod { .. }
                    | nia_sema_ir::ResolvedCall::BuiltinTraitMethodCall { .. }
            )
        })
}

fn function_items_by_global_id<'a>(
    tree: &'a nia_item_tree::ActiveModuleItemTree,
    defs: &nia_defs::DefCollection,
) -> HashMap<GlobalDefId, &'a nia_ast::FunctionItem> {
    tree.items
        .iter()
        .filter_map(|item| {
            let nia_item_tree::ItemTreeNodeKind::Function(function) = &item.kind else {
                return None;
            };
            let def_id = defs.def_nodes.get(&function.node_key)?;
            Some((
                GlobalDefId {
                    module_id: defs.module_id,
                    def_id,
                },
                function,
            ))
        })
        .collect()
}
