use crate::graph::{
    ModuleGraphFactMemo, ReexportStack, TraversalResult, add_visible_declared_module_path,
    add_visible_declared_module_path_following, mark_process_used_paths_and_process,
    used_path_start,
};
use crate::used_paths::{UsedModulePath, UsedModulePathProcessing};
use nia_imports::ModuleGraph;
use nia_source::SourcePath;
use nia_symbol::SymbolId;
use std::collections::HashSet;

pub(crate) fn process_reexport_provider_request(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    facade_module: nia_imports::ModuleId,
    _exported_name: &SymbolId,
    processing: &UsedModulePathProcessing,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    match processing {
        UsedModulePathProcessing::IfProvidesTraitMethod {
            target_type_name,
            associated_name,
        } => add_public_reexport_trait_method_provider_modules(
            graph,
            requesting_module,
            facade_module,
            target_type_name.as_ref(),
            associated_name.as_ref(),
            fact_memo,
        ),
        _ => Ok(()),
    }
}

pub(crate) fn process_provider_request(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    module_id: nia_imports::ModuleId,
    processing: &UsedModulePathProcessing,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let db = fact_memo.db();
    if direct_provider_module_matches_request(graph, module_id, processing, fact_memo)? {
        mark_process_used_paths_and_process(db, graph, module_id, fact_memo)?;
        graph.add_provider_dependency(requesting_module, module_id);
    }
    match processing {
        UsedModulePathProcessing::IfProvidesTraitMethod {
            target_type_name,
            associated_name,
        } => add_public_reexport_trait_method_provider_modules(
            graph,
            requesting_module,
            module_id,
            target_type_name.as_ref(),
            associated_name.as_ref(),
            fact_memo,
        ),
        UsedModulePathProcessing::Never
        | UsedModulePathProcessing::Always
        | UsedModulePathProcessing::IfSelectedItem
        | UsedModulePathProcessing::IfImportHasEffects => Ok(()),
    }
}

fn direct_provider_module_matches_request(
    graph: &ModuleGraph,
    module_id: nia_imports::ModuleId,
    processing: &UsedModulePathProcessing,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<bool> {
    let Some(node) = graph.get(module_id) else {
        return Ok(false);
    };
    match processing {
        UsedModulePathProcessing::IfProvidesTraitMethod {
            target_type_name,
            associated_name,
        } => {
            let summary = fact_memo.provider_summary(&node.path)?;
            Ok(summary.defines_public_extension_method_for_facade(
                |_| true,
                target_type_name.as_ref(),
                associated_name.as_ref(),
            ))
        }
        UsedModulePathProcessing::Never
        | UsedModulePathProcessing::Always
        | UsedModulePathProcessing::IfSelectedItem
        | UsedModulePathProcessing::IfImportHasEffects => Ok(false),
    }
}

pub(crate) fn add_public_reexport_source_module(
    graph: &mut ModuleGraph,
    module_id: nia_imports::ModuleId,
    name: &SymbolId,
    processing: Option<UsedModulePathProcessing>,
    reexports: &mut ReexportStack,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<Option<nia_imports::ModuleId>> {
    if reexports.contains(&(module_id, *name)) {
        return Ok(None);
    }
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(None);
    };
    let facts = fact_memo.module_facade_facts(&node.path)?;
    let mut selected = None;
    for source_path in facts.reexport_source_paths(name) {
        let source_path = processing.as_ref().map_or_else(
            || source_path.clone(),
            |processing| {
                source_path.with_appended_segments_with_processing_mode(
                    &[],
                    source_path.include_declared_children(),
                    processing.clone(),
                )
            },
        );
        let Some(start) = used_path_start(graph, module_id, &source_path) else {
            continue;
        };
        reexports.push((module_id, *name));
        let source = add_visible_declared_module_path_following(
            graph,
            module_id,
            start,
            source_path.segments(),
            source_path.processing(),
            reexports,
            fact_memo,
        );
        reexports.pop();
        // Every matching route contributes declarations to the public surface.
        // Taking the first route here would hide broader alternate routes.
        let source = source?;
        if selected.is_none() {
            selected = source;
        }
    }
    Ok(selected)
}

fn add_public_reexport_trait_method_provider_modules(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    facade_module: nia_imports::ModuleId,
    target_type_name: Option<&SymbolId>,
    associated_name: Option<&SymbolId>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let Some(node) = graph.get(facade_module).cloned() else {
        return Ok(());
    };
    let facts = fact_memo.module_facade_facts(&node.path)?;
    add_trait_provider_modules_matching(
        graph,
        requesting_module,
        facade_module,
        &facts,
        |fact_memo, path| {
            provider_candidate_has_public_extension_method_for_facade(
                fact_memo,
                path,
                &facts,
                target_type_name,
                associated_name,
            )
        },
        false,
        fact_memo,
    )
}

fn add_trait_provider_modules_matching(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    facade_module: nia_imports::ModuleId,
    facts: &crate::facade_facts::ModuleFacadeFacts,
    mut matches_provider: impl FnMut(&mut ModuleGraphFactMemo<'_>, SourcePath) -> TraversalResult<bool>,
    prefer_selected_branches: bool,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    add_reexport_provider_modules_matching(
        graph,
        requesting_module,
        facade_module,
        facts.provider_source_paths(),
        &mut matches_provider,
        prefer_selected_branches,
        fact_memo,
    )
}

fn add_reexport_provider_modules_matching(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    facade_module: nia_imports::ModuleId,
    source_paths: &[crate::facade_facts::ProviderSource],
    mut matches_provider: impl FnMut(&mut ModuleGraphFactMemo<'_>, SourcePath) -> TraversalResult<bool>,
    prefer_selected_branches: bool,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<()> {
    let selected_paths = if prefer_selected_branches {
        let mut selected = Vec::new();
        for path in source_paths {
            if provider_branch_is_semantic_selected(graph, facade_module, &path.path)? {
                selected.push(path.clone());
            }
        }
        Some(selected)
    } else {
        None
    };
    let source_paths = if prefer_selected_branches {
        if let Some(paths) = selected_paths.as_deref().filter(|paths| !paths.is_empty()) {
            paths
        } else if graph
            .get(facade_module)
            .is_some_and(|node| node.semantic_selected)
        {
            // A selected facade with no processed provider branch is only a
            // visibility scaffold. Wait for a target-aware demand instead of
            // speculatively walking every sibling provider.
            &[]
        } else {
            source_paths
        }
    } else {
        source_paths
    };
    let mut visited = HashSet::new();
    add_reexport_provider_modules_matching_inner(
        graph,
        requesting_module,
        facade_module,
        source_paths,
        &mut matches_provider,
        &mut visited,
        fact_memo,
    )?;
    Ok(())
}

fn provider_branch_is_semantic_selected(
    graph: &ModuleGraph,
    facade_module: nia_imports::ModuleId,
    path: &UsedModulePath,
) -> TraversalResult<bool> {
    let Some(candidate_path) = resolve_used_module_path_source(graph, facade_module, path)? else {
        return Ok(false);
    };
    let Some(candidate) = graph.module_id_for_source_identity(&candidate_path.identity()) else {
        return Ok(false);
    };
    let mut branch_root = candidate;
    while graph
        .get(branch_root)
        .and_then(|module| module.parent)
        .is_some_and(|parent| parent != facade_module)
    {
        let Some(parent) = graph.get(branch_root).and_then(|module| module.parent) else {
            break;
        };
        branch_root = parent;
    }
    Ok(graph
        .get(branch_root)
        .is_some_and(|module| module.semantic_selected && module.process_used_paths))
}

fn add_reexport_provider_modules_matching_inner(
    graph: &mut ModuleGraph,
    requesting_module: nia_imports::ModuleId,
    facade_module: nia_imports::ModuleId,
    source_paths: &[crate::facade_facts::ProviderSource],
    matches_provider: &mut impl FnMut(&mut ModuleGraphFactMemo<'_>, SourcePath) -> TraversalResult<bool>,
    visited: &mut HashSet<SourcePath>,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<bool> {
    let db = fact_memo.db();
    let mut any_match = false;
    for source in source_paths {
        if !nia_imports::visibility_allows(
            source.publication,
            graph,
            facade_module,
            requesting_module,
        ) {
            continue;
        }
        let source_path = &source.path;
        let Some(candidate_path) =
            resolve_used_module_path_source(graph, facade_module, source_path)?
        else {
            continue;
        };
        if visited.contains(&candidate_path) {
            continue;
        }
        let direct_match = matches_provider(fact_memo, candidate_path.clone())?;
        let nested_facts = if direct_match {
            None
        } else {
            Some(fact_memo.module_facade_facts(&candidate_path)?)
        };
        let nested_paths = nested_facts
            .as_ref()
            .map_or(&[][..], |facts| facts.provider_source_paths());
        if !direct_match && nested_paths.is_empty() {
            continue;
        }
        let existing_provider_module = if direct_match {
            existing_processed_provider_module(graph, facade_module, source_path, &candidate_path)
        } else {
            None
        };
        if let Some(provider_module) = existing_provider_module {
            // This route is already materialized and fully processed, so
            // selecting it cannot discover a fallible branch or leak partial
            // graph changes if traversal reports a diagnostic.
            visited.insert(candidate_path);
            graph.add_provider_dependency(requesting_module, provider_module);
            graph.mark_semantic_selected(facade_module);
            any_match = true;
            continue;
        }
        let mut branch_graph = graph.clone();
        let mut branch_visited = visited.clone();
        branch_visited.insert(candidate_path);
        let Some(start) = used_path_start(&branch_graph, facade_module, source_path) else {
            continue;
        };
        let Some(provider_module) = add_visible_declared_module_path(
            &mut branch_graph,
            facade_module,
            start,
            source_path.segments(),
            UsedModulePathProcessing::Never,
            fact_memo,
        )?
        else {
            continue;
        };
        let branch_matches = if direct_match {
            mark_process_used_paths_and_process(db, &mut branch_graph, provider_module, fact_memo)?;
            branch_graph.add_provider_dependency(requesting_module, provider_module);
            true
        } else {
            add_reexport_provider_modules_matching_inner(
                &mut branch_graph,
                requesting_module,
                provider_module,
                nested_paths,
                matches_provider,
                &mut branch_visited,
                fact_memo,
            )?
        };
        if branch_matches {
            branch_graph.mark_semantic_selected(facade_module);
            *graph = branch_graph;
            *visited = branch_visited;
            any_match = true;
        }
    }
    Ok(any_match)
}

fn resolve_used_module_path_source(
    graph: &ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
) -> nia_ice::IceResult<Option<SourcePath>> {
    let Some(start) = used_path_start(graph, current_module, path) else {
        return Ok(None);
    };
    resolve_child_source_path(graph, start, path.segments())
}

fn existing_processed_provider_module(
    graph: &ModuleGraph,
    current_module: nia_imports::ModuleId,
    path: &UsedModulePath,
    candidate_path: &SourcePath,
) -> Option<nia_imports::ModuleId> {
    let start = used_path_start(graph, current_module, path)?;
    let module_id = path
        .segments()
        .iter()
        .try_fold(start, |module_id, segment| {
            graph.get(module_id)?.children.get(segment).copied()
        })?;
    let module = graph.get(module_id)?;
    (module.path.identity() == candidate_path.identity() && module.process_used_paths)
        .then_some(module_id)
}

fn resolve_child_source_path(
    graph: &ModuleGraph,
    start: nia_imports::ModuleId,
    segments: &[SymbolId],
) -> nia_ice::IceResult<Option<SourcePath>> {
    let mut current = start;
    for (index, segment) in segments.iter().enumerate() {
        let Some(node) = graph.get(current) else {
            return Ok(None);
        };
        if let Some(child) = node.children.get(segment).copied() {
            current = child;
            continue;
        }

        // Provider discovery probes absent suffixes without claiming source IDs;
        // only a selected path is interned when it is added to the graph.
        let mut path = graph.declared_child_source_path(node, *segment);
        for descendant in &segments[index + 1..] {
            path = path.derived_child_file(&graph.module_symbol_text(*descendant), false);
        }
        return Ok(Some(path));
    }
    Ok(graph.get(current).map(|node| node.path.clone()))
}

fn provider_candidate_has_public_extension_method_for_facade(
    fact_memo: &mut ModuleGraphFactMemo<'_>,
    path: SourcePath,
    facade_facts: &crate::facade_facts::ModuleFacadeFacts,
    target_type_name: Option<&SymbolId>,
    associated_name: Option<&SymbolId>,
) -> TraversalResult<bool> {
    let summary = fact_memo.provider_summary(&path)?;
    Ok(summary.defines_public_extension_method_for_facade(
        |trait_name| facade_facts.public_type_exposes_name(trait_name),
        target_type_name,
        associated_name,
    ))
}

pub(crate) fn module_defines_extensions(
    graph: &ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<bool> {
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(false);
    };
    Ok(fact_memo.provider_summary(&node.path)?.has_providers())
}

/// Reports whether importing the module has an effect beyond the names it
/// declares: extension methods become callable, and the external symbols it
/// defines join the program. Either makes `using module;` select it, even
/// when no path names it.
pub(crate) fn module_has_import_effects(
    graph: &ModuleGraph,
    module_id: nia_imports::ModuleId,
    fact_memo: &mut ModuleGraphFactMemo<'_>,
) -> TraversalResult<bool> {
    let Some(node) = graph.get(module_id).cloned() else {
        return Ok(false);
    };
    let summary = fact_memo.provider_summary(&node.path)?;
    Ok(summary.has_providers() || summary.defines_external_symbols())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_imports::Visibility;
    use nia_span::Span;
    use nia_symbol::{KnownSymbolText, known};

    #[test]
    fn provider_source_resolution_preserves_existing_paths_before_deriving_suffixes() {
        let mut graph = ModuleGraph::new(SourcePath::new("src/main.nia")).expect("module graph");
        let entry = graph.entry();
        let explicit =
            SourcePath::with_identity("/opt/nia/runtime/start.nia", "toolchain:/runtime/start.nia");
        let start = graph
            .intern_declared_child_with_source_path(
                entry,
                &known::START,
                Visibility::Private,
                Span::default(),
                explicit.clone(),
            )
            .expect("explicit child");

        assert_eq!(
            resolve_child_source_path(&graph, entry, &[known::START]).expect("resolved child"),
            Some(explicit)
        );
        let descendant = resolve_child_source_path(&graph, entry, &[known::START, known::MAIN])
            .expect("resolve descendant")
            .expect("derived descendant");
        assert_eq!(descendant.as_str(), "/opt/nia/runtime/start/main.nia");
        assert_eq!(
            descendant.identity_ref().normalized_path(),
            "toolchain:/runtime/start/main.nia"
        );
        assert_eq!(graph.get(start).expect("start node").parent, Some(entry));
    }

    #[test]
    fn existing_provider_fast_path_requires_a_fully_processed_declared_route() {
        let mut graph = ModuleGraph::new(SourcePath::new("src/main.nia")).expect("module graph");
        let entry = graph.entry();
        let provider = graph
            .intern_declared_child_with_processing(
                entry,
                &known::START,
                Visibility::Public,
                Span::default(),
                false,
                false,
            )
            .expect("provider module");
        let path = UsedModulePath::Root {
            segments: vec![known::START],
            include_declared_children: false,
            processing: UsedModulePathProcessing::Never,
        };
        let candidate = graph.get(provider).expect("provider node").path.clone();

        assert_eq!(
            existing_processed_provider_module(&graph, entry, &path, &candidate),
            None,
            "an unprocessed provider must use the transactional branch"
        );
        graph.mark_process_used_paths(provider);
        assert_eq!(
            existing_processed_provider_module(&graph, entry, &path, &candidate),
            Some(provider)
        );
        let missing = UsedModulePath::Root {
            segments: vec![known::MAIN],
            include_declared_children: false,
            processing: UsedModulePathProcessing::Never,
        };
        assert_eq!(
            existing_processed_provider_module(&graph, entry, &missing, &candidate),
            None,
            "a derived or uninterned route must use the transactional branch"
        );
        let wrong_identity = SourcePath::new("src/other.nia");
        assert_eq!(
            existing_processed_provider_module(&graph, entry, &path, &wrong_identity),
            None,
            "a matching module path with a different source identity is not reusable"
        );
    }

    #[test]
    fn provider_source_resolution_uses_entry_sibling_then_nested_layout() {
        let graph = ModuleGraph::new(SourcePath::new("src/main.nia")).expect("module graph");
        let resolved =
            resolve_child_source_path(&graph, graph.entry(), &[known::START, known::MAIN])
                .expect("resolve path")
                .expect("derived path");

        assert_eq!(resolved.as_str(), "src/start/main.nia");
    }

    #[test]
    fn provider_source_resolution_preserves_relocated_identity_without_interning_paths() {
        let source_table = nia_source::SourceTable::new();
        let entry_path =
            SourcePath::with_identity("/opt/nia/runtime/start.nia", "toolchain:/runtime/start.nia");
        let graph = ModuleGraph::with_source_table(
            entry_path,
            std::sync::Arc::new(KnownSymbolText),
            source_table.clone(),
        )
        .expect("module graph");
        let before = source_table.stats();

        let resolved =
            resolve_child_source_path(&graph, graph.entry(), &[known::START, known::MAIN])
                .expect("resolve path")
                .expect("derived path");

        assert_eq!(resolved.as_str(), "/opt/nia/runtime/start/main.nia");
        assert_eq!(
            resolved.identity_ref().normalized_path(),
            "toolchain:/runtime/start/main.nia"
        );
        assert_eq!(source_table.stats(), before);
    }
}
