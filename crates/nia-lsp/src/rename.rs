// SPDX-License-Identifier: GPL-3.0-or-later
//! Validates workspace edits against fresh compiler analyses.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, OptionalVersionedTextDocumentIdentifier,
    Position, PrepareRenameResponse, RenameFile, ResourceOp, TextDocumentEdit, TextEdit,
    WorkspaceEdit,
};
use nia_lexer::{TokenKind, tokenize};
use nia_span::Span;

use crate::{
    analysis::{
        Analysis, Documents, OpenDocument, Session, Symbol, UriPathMapper, WorkspaceAnalysis,
        normalized, path, workspace_entry_parallelism,
    },
    document::{Document, Lines, text_workspace_edit},
    rewrite::{EditOffsets, Edits, relocated},
    workspace::{Binding, Bindings, Cancellation, Coverage, Site, WorkspaceIndex, bindings},
};

type ShorthandFields = BTreeMap<String, BTreeMap<Span, (Site, usize)>>;

mod generated;
mod manifests;
mod relocation;
use manifests::ManifestEdits;
use relocation::{NamespaceRewrite, RelocationDestination, collect_relocation};

#[derive(Default)]
struct RenamePlan {
    edits: Edits,
    moves: Moves,
    shorthand: ShorthandFields,
    namespaces: Vec<NamespaceRewrite>,
    transferred: Bindings,
    manifests: ManifestEdits,
}

impl Analysis {
    pub(crate) fn prepare_rename(
        &self,
        path: &Path,
        position: Position,
        resource_rename: bool,
    ) -> Option<PrepareRenameResponse> {
        let (symbol, span) = target(self, path, position).ok()?;
        if matches!(symbol, Symbol::Module(_)) && !resource_rename {
            return None;
        }
        let file = self.file(path)?;
        Some(PrepareRenameResponse::RangeWithPlaceholder {
            range: file.lines.range(&file.text, span),
            placeholder: file.text[span.start..span.end].to_owned(),
        })
    }
}

fn target(analysis: &Analysis, path: &Path, position: Position) -> Result<(Symbol, Span), String> {
    let file = analysis
        .file(path)
        .ok_or("Source is outside the current analysis")?;
    let offset = file
        .lines
        .offset(&file.text, position)
        .ok_or("Invalid rename position")?;
    let (symbol, span) = analysis
        .rename_symbol_at(file, offset)
        .ok_or("No resolved name at this position")?;
    let name = &file.text[span.start..span.end];
    if !analysis.rename_supported(symbol) || !identifier(name) {
        return Err("This kind of symbol cannot be renamed safely".to_owned());
    }
    Ok((symbol, span))
}

pub(crate) fn identifier(text: &str) -> bool {
    let tokens = tokenize(text);
    matches!(tokens.as_slice(), [name, eof]
        if name.kind == TokenKind::Ident && name.span == Span::new(0, text.len()) && eof.kind == TokenKind::Eof)
}

pub(crate) struct Rename<'a> {
    pub(crate) path: &'a Path,
    pub(crate) position: Position,
    pub(crate) new_name: &'a str,
    pub(crate) folders: &'a [PathBuf],
    pub(crate) versioned: bool,
    pub(crate) resource_rename: bool,
}

impl Session {
    pub(crate) fn will_rename_files(
        &mut self,
        files: Vec<lsp_types::FileRename>,
        documents: &Documents,
        folders: &[PathBuf],
        versioned: bool,
        cancel: &Cancellation,
    ) -> Result<Option<WorkspaceEdit>, String> {
        self.set_uri_paths(documents);
        let moves = file_moves(files);
        let is_nia = |path: &Path| path.extension().is_some_and(|ext| ext == "nia");
        let mut anchor = moves.iter().find_map(|(old, _)| {
            if is_nia(old) {
                return Some(old.clone());
            }
            // Module subtrees may have dots in an ancestor path. Append the extension
            // to the final component, which is the module name.
            let sibling = old.with_file_name(format!("{}.nia", old.file_name()?.to_str()?));
            (old.is_dir() && sibling.is_file()).then_some(sibling)
        });
        if anchor.is_none() {
            for (old, _) in &moves {
                if old.is_dir()
                    && let Some(package) = self.projects.package(&old.join("nia.toml"))?
                    && let Some(entry) = package
                        .declared_entries()
                        .into_iter()
                        .map(|(entry, _)| PathBuf::from(normalized(&entry)))
                        .find(|entry| entry.starts_with(old))
                {
                    anchor = Some(entry);
                    break;
                }
            }
        }
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let workspace = self.workspace_index(&anchor, documents, folders, cancel)?;
        let declared: Vec<_> = moves
            .iter()
            .filter_map(|(old, new)| {
                Some((
                    old,
                    new,
                    workspace.module_declarations.get(&normalized(old))?,
                ))
            })
            .collect();
        let mut plan = RenamePlan::default();
        for (from, to) in &moves {
            if workspace
                .configuration
                .declared_entries
                .iter()
                .any(|(entry, owner)| {
                    entry.starts_with(from) && from.starts_with(owner) && owner != from
                })
            {
                validate_move(from, to, &workspace)?;
                plan.moves.push((from.clone(), to.clone()));
            }
        }
        if declared.is_empty() && plan.moves.is_empty() {
            if moves.iter().any(|(old, _)| {
                old.is_dir()
                    && workspace.module_declarations.keys().any(|module| {
                        Path::new(module).starts_with(old)
                            || Path::new(module).with_extension("") == *old
                    })
            }) {
                return Err("A module subtree must move with its source file".into());
            }
            return Ok(None);
        }
        let mut analyses = BTreeMap::new();
        let mut use_analyses = HashMap::new();
        let directories: Moves = moves
            .iter()
            .filter(|(old, _)| old.is_dir())
            .cloned()
            .collect();
        for (old, new, declarations) in declared {
            cancel.check()?;
            if declarations.len() != 1 {
                return Err(format!(
                    "Multiple declarations resolve to {}",
                    normalized(old)
                ));
            }
            let new_name = new
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|_| is_nia(new))
                .ok_or("A module destination must be a Nia source file")?;
            let old_parent = old
                .parent()
                .ok_or("A module source must have a parent directory")?;
            let parent = relocated(&normalized(old_parent), &directories)
                .unwrap_or_else(|| old_parent.to_path_buf());
            let declaration = declarations.first().expect("one declaration");
            let source = Path::new(declaration.source.as_ref());
            let analysis = match analyses.entry(source) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(self.analyze_with_cancel(documents, source, Some(cancel))?)
                }
            };
            let file = analysis
                .file(source)
                .ok_or("Module declaration is unavailable")?;
            if workspace
                .files
                .get(declaration.source.as_ref())
                .map(|(_, text)| text)
                != Some(&file.text)
            {
                return Err("The module declaration changed during the file operation".into());
            }
            let position = file.lines.range(&file.text, declaration.span).start;
            let (symbol, _) = target(analysis, source, position)?;
            if analysis.module_file(symbol) != Some(normalized(old).as_str()) {
                return Err("The module declaration changed during the file operation".into());
            }
            let change = if Some(parent.as_path()) == new.parent() {
                collect_rename(analysis, &workspace, source, symbol, new_name, cancel)?
            } else {
                let moved_source = normalized(old);
                let original_root = analysis
                    .module_package_root_path(&moved_source)
                    .ok_or("Moving module package root is unavailable")?;
                let local_parent = analysis.destination_module(symbol, new);
                let destination = match local_parent {
                    Some(parent) => relocation_destination(analysis, parent, new, original_root)?,
                    None => {
                        let destination_path = normalized(new);
                        let mut destination = None;
                        for (index, entry) in workspace.entries.iter().enumerate() {
                            cancel.check()?;
                            if !workspace.entry_may_reach(entry, &destination_path)
                                || matches!(&entry.coverage, Coverage::Unavailable(_))
                            {
                                continue;
                            }
                            let context = match use_analyses.entry(index) {
                                std::collections::hash_map::Entry::Occupied(entry) => {
                                    entry.into_mut()
                                }
                                std::collections::hash_map::Entry::Vacant(slot) => slot
                                    .insert(self.analyze_request(entry.request.clone(), cancel)?),
                            };
                            if let Some(parent) = context.destination_parent(new, None) {
                                let candidate =
                                    relocation_destination(context, parent, new, original_root)?;
                                if destination
                                    .as_ref()
                                    .is_some_and(|other| other != &candidate)
                                {
                                    return Err(
                                        "A module destination must have a unique declaring parent"
                                            .into(),
                                    );
                                }
                                destination = Some(candidate);
                            }
                        }
                        destination
                            .ok_or("A module destination must have a unique declaring parent")?
                    }
                };
                collect_relocation(
                    analysis,
                    &workspace,
                    symbol,
                    old,
                    &destination,
                    cancel,
                    |site| {
                        for (index, entry) in workspace.entries.iter().enumerate() {
                            if !entry
                                .bindings
                                .get(site.source.as_ref())
                                .is_some_and(|bindings| bindings.contains_key(&site.span))
                            {
                                continue;
                            }
                            let context = match use_analyses.entry(index) {
                                std::collections::hash_map::Entry::Occupied(entry) => {
                                    entry.into_mut()
                                }
                                std::collections::hash_map::Entry::Vacant(slot) => slot
                                    .insert(self.analyze_request(entry.request.clone(), cancel)?),
                            };
                            let root = if destination.crosses_package {
                                context
                                    .name_for_package_root(&site.source, &destination.package_root)
                            } else {
                                context.module_root_name(&site.source, &moved_source)
                            };
                            if let Some(root) = root {
                                return Ok(Some(root));
                            }
                        }
                        Ok(None)
                    },
                )?
            };
            plan.namespaces.extend(change.namespaces);
            for (source, sites) in change.transferred {
                plan.transferred.entry(source).or_default().extend(sites);
            }
            plan.manifests.merge(change.manifests)?;
            for (source, spans) in change.edits {
                let merged = plan.edits.entry(source).or_default();
                for (span, text) in spans {
                    if merged.insert(span, text).is_some() {
                        return Err("The module declarations require overlapping edits".into());
                    }
                }
            }
            plan.moves
                .extend(change.moves.into_iter().map(|(old, new)| {
                    let destination = relocated(&normalized(&new), &directories).unwrap_or(new);
                    (old, destination)
                }));
        }
        if plan
            .moves
            .iter()
            .any(|operation| !moves.contains(operation))
            || moves
                .iter()
                .any(|(old, new)| relocated(&normalized(old), &plan.moves).as_ref() != Some(new))
        {
            return Err("The file operation must match each module source and its child directory, if present".into());
        }
        self.verify_rename(&workspace, documents, plan, versioned, false, cancel)
            .map(Some)
    }

    pub(crate) fn rename(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        request: Rename<'_>,
        cancel: &Cancellation,
    ) -> Result<WorkspaceEdit, String> {
        let Rename {
            path,
            position,
            new_name,
            folders,
            versioned,
            resource_rename,
        } = request;
        let (symbol, _) = target(analysis, path, position)?;
        validate_new_name(symbol, new_name)?;
        let (text, span) = analysis
            .declaration_source(symbol)
            .ok_or("The declaration is unavailable")?;
        if text[span.start..span.end] == *new_name {
            return Ok(WorkspaceEdit::default());
        }
        if matches!(symbol, Symbol::Module(_)) && !resource_rename {
            return Err("The editor must support rename file operations".into());
        }
        let workspace = self.workspace_index(path, documents, folders, cancel)?;
        let plan = collect_rename(analysis, &workspace, path, symbol, new_name, cancel)?;
        self.verify_rename(
            &workspace,
            documents,
            plan,
            versioned,
            resource_rename,
            cancel,
        )
    }

    fn verify_rename(
        &mut self,
        workspace: &WorkspaceIndex,
        documents: &Documents,
        plan: RenamePlan,
        versioned: bool,
        resource_rename: bool,
        cancel: &Cancellation,
    ) -> Result<WorkspaceEdit, String> {
        let result = self.verify_rename_in_current_session(
            workspace,
            documents,
            plan,
            versioned,
            resource_rename,
            cancel,
        );
        let restored = self.restore_editor_documents(documents);
        match (result, restored) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(edit), Ok(())) => Ok(edit),
        }
    }

    fn verify_rename_in_current_session(
        &mut self,
        workspace: &WorkspaceIndex,
        documents: &Documents,
        plan: RenamePlan,
        versioned: bool,
        resource_rename: bool,
        cancel: &Cancellation,
    ) -> Result<WorkspaceEdit, String> {
        let RenamePlan {
            mut edits,
            moves,
            shorthand,
            namespaces,
            transferred,
            manifests,
        } = plan;
        for (index, (old, new)) in moves.iter().enumerate() {
            let conflicts = moves[..index].iter().any(|(other_old, other_new)| {
                (paths_overlap(old, other_old) || paths_overlap(new, other_new))
                    && !moves_inside(old, new, other_old, other_new)
                    && !moves_inside(other_old, other_new, old, new)
            });
            if conflicts {
                return Err(format!("Overlapping module moves at {}", normalized(old)));
            }
        }
        if let Some((package, error)) = edits
            .keys()
            .find_map(|source| workspace.configuration_problem_for(source))
        {
            return Err(format!(
                "Cannot verify rename in package `{}` ({error})",
                normalized(package)
            ));
        }
        let generated = self.project_generated_rename(workspace, documents, &mut edits, cancel)?;
        if !moves.is_empty() {
            for resource in workspace
                .entries
                .iter()
                .flat_map(|entry| &entry.embedded_resources)
            {
                cancel.check()?;
                let source = Path::new(resource.source.as_str());
                let original = resource.resolve_at(source);
                let new_source = relocated(resource.source.as_str(), &moves);
                let expected = relocated(&normalized(&original), &moves).unwrap_or(original);
                let actual = resource.resolve_at(new_source.as_deref().unwrap_or(source));
                if normalized(&actual) != normalized(&expected) {
                    return Err(format!(
                        "Moving {} would change the embedded file `{}`",
                        normalized(source),
                        resource.path
                    ));
                }
            }
        }
        let files = &workspace.files;
        let mut updated = documents.clone();
        let mut manifest_edits = manifests.prepare(documents, cancel)?;
        let mut moved_entries = BTreeMap::new();
        for (source, owner) in &workspace.configuration.declared_entries {
            if let Some(destination) = relocated(&normalized(source), &moves) {
                if let Some((root, error)) =
                    workspace.configuration_problem_for(&normalized(source))
                {
                    return Err(format!(
                        "Cannot verify the entry in {} ({error})",
                        normalized(root)
                    ));
                }
                moved_entries
                    .entry(owner.clone())
                    .or_insert_with(BTreeMap::new)
                    .insert(source.clone(), destination);
            }
        }
        for (owner, entries) in moved_entries {
            manifest_edits.relocate_entries(&owner, &entries, documents)?;
        }
        let uri_paths = self.uri_path_mapper();
        let mut changes = manifest_edits.text_edits(&uri_paths)?;
        for (source, spans) in &edits {
            cancel.check()?;
            let path = PathBuf::from(source);
            let physical = path.canonicalize().map(|path| normalized(&path));
            let projected = generated.outputs.contains(source);
            if (!workspace.editable_source(&path) && !projected)
                || physical.as_ref().is_ok_and(|physical| physical != source)
                || (path.exists() && physical.is_err())
            {
                return Err(format!(
                    "A rename would edit a file outside the workspace ({source})"
                ));
            }
            let (uri, text) = files
                .get(source)
                .or_else(|| generated.sources.get(source))
                .ok_or("Rename source disappeared")?;
            let open = documents
                .iter()
                .find(|(path, _)| normalized(path) == *source);
            if open.is_none() && std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
                return Err(format!("Source changed on disk ({source})"));
            }
            let uri = open.map_or(uri, |(_, open)| &open.uri);
            let version = open.map(|(_, open)| open.document.version);
            let original = crate::document::Lines::new(text);
            let mut previous_end = 0;
            for &span in spans.keys() {
                if span.start < previous_end || text.get(span.start..span.end).is_none() {
                    return Err(format!("Overlapping or invalid rename edits in {source}"));
                }
                previous_end = span.end;
            }
            let mut changed = text.to_string();
            for (span, replacement) in spans.iter().rev() {
                changed.replace_range(span.start..span.end, replacement);
            }
            updated.insert(
                open.map_or(path, |(path, _)| path.clone()),
                OpenDocument {
                    uri: uri.clone(),
                    document: Document::new(version.unwrap_or_default(), changed),
                },
            );
            if projected {
                continue;
            }
            changes.push(TextDocumentEdit {
                text_document: OptionalVersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version,
                },
                edits: spans
                    .iter()
                    .map(|(&span, replacement)| {
                        OneOf::Left(TextEdit::new(
                            original.range(text, span),
                            replacement.clone(),
                        ))
                    })
                    .collect(),
            });
        }
        for (source, (file_uri, text)) in files {
            if let Some(destination) = relocated(source, &moves) {
                let mut document = updated
                    .iter()
                    .find(|(path, _)| normalized(path) == *source)
                    .map(|(_, document)| document.clone())
                    .unwrap_or_else(|| OpenDocument {
                        uri: file_uri.clone(),
                        document: Document::new(0, text.to_string()),
                    });
                document.uri = self
                    .uri_for_path(&destination)
                    .ok_or("Cannot form a destination URI")?;
                updated.insert(destination, document);
            }
        }
        self.install_documents(&updated)?;
        let mut verification_projects = self.projects.clone();
        let offsets = EditOffsets::new(&edits);
        let moved_sources: BTreeSet<_> = transferred
            .keys()
            .filter_map(|source| relocated(source, &moves))
            .map(|path| normalized(&path))
            .collect();
        let mut unverified_moves = moved_sources.clone();
        let transferred = shifted_bindings(transferred, &offsets, &moves, &shorthand, &namespaces);
        let destination_parents: Vec<_> = namespaces
            .iter()
            .filter_map(NamespaceRewrite::destination_parent)
            .map(|source| {
                let moved = relocated(source, &moves)
                    .map_or_else(|| source.to_owned(), |path| normalized(&path));
                (source, moved)
            })
            .collect();
        let affected: Vec<_> = workspace
            .entries
            .iter()
            .filter(|entry| {
                edits.keys().any(|source| entry.depends_on(source))
                    || moves.iter().any(|(from, to)| entry.observes_move(from, to))
            })
            .collect();
        for batch in affected.chunks(workspace_entry_parallelism()) {
            let mut requests = Vec::with_capacity(batch.len());
            for entry in batch {
                cancel.check()?;
                // Parser recovery can retain a declaration while suppressing its
                // module's semantic diagnostics, including duplicate definitions.
                if let Some(error) = entry.coverage.source_errors().iter().find(|error| {
                    let source = error.path.as_str();
                    error.diagnostic.code.def().stage
                        == nia_diagnostic::codes::DiagnosticStage::Parse
                        && (edits.contains_key(source) || relocated(source, &moves).is_some())
                }) {
                    return Err(format!(
                        "Cannot verify rename in {} until its syntax errors are fixed",
                        error.path.as_str()
                    ));
                }
                let mut request = if manifest_edits.proposed.is_empty() {
                    entry.request.clone()
                } else {
                    entry.request.with_manifest_edits(
                        &mut verification_projects,
                        &manifest_edits.proposed,
                        &self.toolchain,
                    )?
                };
                if let Some(destination) = relocated(request.check.entry_path.as_str(), &moves) {
                    if !request.follows_manifest_entry()
                        || !workspace
                            .configuration
                            .declared_entries
                            .contains_key(Path::new(request.check.entry_path.as_str()))
                    {
                        return Err(format!(
                            "The move would relocate a build entry without updating its declaration ({request})"
                        ));
                    }
                    request.check.entry_path =
                        nia_source::SourcePath::new(normalized(&destination));
                }
                requests.push(request);
            }
            let results = self.analyze_workspace_entries(
                requests,
                cancel,
                WorkspaceAnalysis::RenameVerification,
                |request, after| {
                    let result = after.and_then(|analysis| {
                        let bindings = bindings(&analysis, cancel)?;
                        Ok((analysis.errors().cloned().collect::<Vec<_>>(), bindings))
                    });
                    (request, result)
                },
            );
            for (entry, (request, after)) in batch.iter().zip(results) {
                cancel.check()?;
                let (errors, mut actual) = after
                    .map_err(|error| format!("Cannot verify rename in {request} ({error})"))?;
                if let Some(error) =
                    offsets.new_error(entry.coverage.source_errors(), errors.iter(), &moves)
                {
                    return Err(format!(
                        "Rename would break {request} ({} at {})",
                        error.diagnostic.summary,
                        error.path.as_str(),
                    ));
                }
                for rewrite in &namespaces {
                    rewrite.remove_new_prefixes(&mut actual, &offsets, &moves);
                }
                let mut expected = shifted_bindings(
                    entry.bindings.clone(),
                    &offsets,
                    &moves,
                    &shorthand,
                    &namespaces,
                );
                for (source, sites) in &transferred {
                    if !actual.contains_key(source) {
                        continue;
                    }
                    if expected.contains_key(source)
                        && !moved_sources.contains(source)
                        && !destination_parents
                            .iter()
                            .any(|(_, parent)| parent == source)
                    {
                        continue;
                    }
                    let bindings = expected.entry(source.clone()).or_default();
                    for (span, binding) in sites {
                        bindings.entry(*span).or_insert_with(|| binding.clone());
                    }
                }
                let workspace_file = |source: &str| {
                    workspace
                        .configuration
                        .editable
                        .iter()
                        .any(|root| Path::new(source).starts_with(root))
                };
                // A destination parent can enter this compilation for the first
                // time. Its projected declarations still have to resolve.
                let unobserved_destination_parent = |source: &str| {
                    destination_parents.iter().any(|(original, moved)| {
                        moved == source && !entry.bindings.contains_key(*original)
                    })
                };
                let changed = expected
                    .iter()
                    .find(|(source, before)| {
                        actual.get(*source).map_or_else(
                            || {
                                workspace_file(source)
                                    && !moved_sources.contains(*source)
                                    && !unobserved_destination_parent(source)
                            },
                            |after| {
                                if unobserved_destination_parent(source) {
                                    before
                                        .iter()
                                        .any(|(span, binding)| after.get(span) != Some(binding))
                                } else {
                                    after != *before
                                }
                            },
                        )
                    })
                    .map(|(source, _)| source)
                    .or_else(|| {
                        actual.keys().find(|source| {
                            workspace_file(source)
                                && !unobserved_destination_parent(source)
                                && !expected.contains_key(*source)
                        })
                    });
                if let Some(source) = changed {
                    return Err(format!(
                        "Rename would change name resolution in {request} ({source})"
                    ));
                }
                unverified_moves.retain(|source| !actual.contains_key(source));
            }
        }
        if let Some(source) = unverified_moves.first() {
            return Err(format!(
                "No compilation entry verifies the relocated module source ({source})"
            ));
        }
        let open: BTreeSet<_> = documents.keys().map(|path| normalized(path)).collect();
        for (source, (_, text)) in files.iter().chain(&generated.sources) {
            cancel.check()?;
            if !open.contains(source)
                && std::fs::read_to_string(source).ok().as_deref() != Some(text)
            {
                return Err(format!("Source changed on disk ({source})"));
            }
        }
        generated.verify_current(cancel)?;
        for (old, new) in &moves {
            check_destination(old, new)?;
        }
        self.verify_workspace_configuration(documents, cancel)?;
        manifest_edits.verify_current()?;
        if resource_rename && !moves.is_empty() {
            let mut operations: Vec<_> = changes
                .into_iter()
                .map(DocumentChangeOperation::Edit)
                .collect();
            for (old, new) in moves {
                operations.push(DocumentChangeOperation::Op(ResourceOp::Rename(
                    RenameFile {
                        old_uri: self.uri_for_path(&old).ok_or("Cannot form a source URI")?,
                        new_uri: self
                            .uri_for_path(&new)
                            .ok_or("Cannot form a destination URI")?,
                        options: None,
                        annotation_id: None,
                    },
                )));
            }
            Ok(WorkspaceEdit {
                document_changes: Some(DocumentChanges::Operations(operations)),
                ..WorkspaceEdit::default()
            })
        } else {
            Ok(text_workspace_edit(changes, versioned))
        }
    }
}

fn relocation_destination<'a>(
    analysis: &Analysis,
    parent: &str,
    file: &'a Path,
    original_root: &nia_source::SourcePath,
) -> Result<RelocationDestination<'a>, String> {
    let suffix = analysis
        .module_path_suffix(parent)
        .ok_or("Destination module path is unavailable")?;
    let root = analysis
        .module_package_root_path(parent)
        .ok_or("Destination package root is unavailable")?;
    let crosses_package = original_root.identity_ref() != root.identity_ref();
    Ok(RelocationDestination {
        file,
        parent: parent.to_owned(),
        suffix,
        crosses_package,
        package_root: root.clone(),
        previous_package_alias: crosses_package
            .then(|| analysis.name_for_package_root(parent, original_root))
            .flatten(),
    })
}

fn collect_rename(
    analysis: &Analysis,
    workspace: &WorkspaceIndex,
    path: &Path,
    symbol: Symbol,
    new_name: &str,
    cancel: &Cancellation,
) -> Result<RenamePlan, String> {
    validate_new_name(symbol, new_name)?;
    let (source, span) = analysis
        .definitions
        .get(&symbol)
        .ok_or("The declaration is unavailable")?;
    let old = &analysis.files[source].text[span.start..span.end];
    if old == new_name {
        return Ok(RenamePlan::default());
    }
    let target = Site {
        source: Arc::from(source.as_str()),
        span: *span,
    };
    let workspace_symbol = analysis.rename_workspace_symbol(symbol);
    let moves = if let Some(path) = analysis.module_file(symbol) {
        module_moves(Path::new(path), new_name, workspace)?
    } else {
        Vec::new()
    };
    let scope = analysis.rename_scope(symbol);
    let requested_source = normalized(path);
    let files = &workspace.files;
    for source in [target.source.as_ref(), requested_source.as_str()] {
        if files
            .get(source)
            .is_some_and(|(_, text)| *text != analysis.files[source].text)
        {
            return Err(format!("Source changed during rename ({source})"));
        }
    }
    let mut edits = Edits::new();
    let mut shorthand = ShorthandFields::new();
    let mut parsed = HashMap::new();
    let field = analysis.is_field(symbol);
    let matches_target = |binding: &Binding| {
        binding.alias.as_ref().or(binding.declaration.as_ref()) == Some(&target)
    };
    for entry in &workspace.entries {
        cancel.check()?;
        if !workspace.entry_may_reach(entry, source) {
            continue;
        }
        if let Coverage::Unavailable(error) = &entry.coverage {
            return Err(format!(
                "Cannot check rename in {} ({error})",
                entry.request
            ));
        }
        for (source, occurrences) in &entry.bindings {
            cancel.check()?;
            let (_, text) = &files[source];
            if (workspace_symbol || source.as_str() == target.source.as_ref())
                && workspace.editable_source(Path::new(source))
                && let Some(token) = tokenize(text).into_iter().find(|token| {
                    token.kind == TokenKind::Ident
                        && scope.is_none_or(|scope| {
                            scope.start <= token.span.start && token.span.end <= scope.end
                        })
                        && {
                            let name = &text[token.span.start..token.span.end];
                            name == old
                                || (name == new_name && entry.inactive_at(source, token.span))
                        }
                        && !occurrences.contains_key(&token.span)
                        && !(!entry.checks_binding_at(source, token.span)
                            && workspace.has_resolved_binding(source, token.span))
                })
            {
                let position = Lines::new(text).position(text, token.span.start);
                let location = format!("{source}:{}:{}", position.line + 1, position.character + 1);
                return Err(if &text[token.span.start..token.span.end] == old {
                    format!(
                        "Cannot determine every use of `{old}` in {location} under {}",
                        entry.request
                    )
                } else {
                    format!(
                        "Cannot verify the binding of `{new_name}` in inactive code in {location} under {}",
                        entry.request
                    )
                });
            }
            for (&span, candidates) in occurrences {
                if &text[span.start..span.end] == old && candidates.iter().any(matches_target) {
                    let is_shorthand = (field || matches!(symbol, Symbol::Local(..)))
                        && parsed
                            .entry(source)
                            .or_insert_with(|| nia_syntax::parse(text, None).ok())
                            .as_ref()
                            .is_some_and(|syntax| field_shorthand(syntax.tree.green_root(), span));
                    let (range, replacement) = if is_shorthand {
                        let (field_site, field_name) = if field {
                            (target.clone(), new_name)
                        } else {
                            let field = analysis
                                .file(Path::new(source))
                                .and_then(|file| {
                                    analysis
                                        .field_uses(file)
                                        .iter()
                                        .find(|(name, _)| *name == span)
                                })
                                .and_then(|(_, id)| {
                                    crate::workspace::symbol_site(analysis, Symbol::Global(*id))
                                })
                                .ok_or("Cannot resolve the field in a shorthand rename")?;
                            edits
                                .entry(source.clone())
                                .or_default()
                                .insert(span, new_name.to_owned());
                            (field, old)
                        };
                        shorthand
                            .entry(source.clone())
                            .or_default()
                            .insert(span, (field_site, field_name.len()));
                        (Span::new(span.start, span.start), format!("{field_name}: "))
                    } else {
                        (span, new_name.to_owned())
                    };
                    edits
                        .entry(source.clone())
                        .or_default()
                        .insert(range, replacement);
                }
            }
        }
    }
    if !edits
        .get(target.source.as_ref())
        .is_some_and(|spans| spans.contains_key(&target.span))
    {
        return Err("The declaration is outside the checked workspace".to_owned());
    }
    for entry in &workspace.entries {
        cancel.check()?;
        for (source, occurrences) in &entry.bindings {
            let Some(spans) = edits.get(source) else {
                continue;
            };
            if occurrences.iter().any(|(span, candidates)| {
                if shorthand
                    .get(source)
                    .is_some_and(|spans| spans.contains_key(span))
                {
                    !candidates.iter().any(matches_target)
                } else {
                    spans.contains_key(span) && !candidates.iter().all(matches_target)
                }
            }) {
                return Err(format!(
                    "A name resolves differently between entries in {source}"
                ));
            }
        }
    }
    if let Some((span, attribute)) = analysis.foreign_link_attribute(symbol) {
        edits
            .entry(source.clone())
            .or_default()
            .insert(span, format!("@[{attribute}(\"{old}\")] "));
    }
    Ok(RenamePlan {
        edits,
        moves,
        shorthand,
        namespaces: Vec::new(),
        transferred: Bindings::new(),
        manifests: ManifestEdits::default(),
    })
}

fn validate_new_name(symbol: Symbol, name: &str) -> Result<(), String> {
    if !identifier(name) {
        return Err("The new name must be a Nia identifier".into());
    }
    if matches!(symbol, Symbol::Global(_)) && matches!(name, "main" | "build") {
        return Err("The name is reserved for entry points".into());
    }
    Ok(())
}

fn field_shorthand(node: &nia_syntax::GreenNode, span: Span) -> bool {
    if node.span().start > span.start || span.end > node.span().end {
        return false;
    }
    if matches!(
        node.kind(),
        nia_syntax::SyntaxKind::FieldInit | nia_syntax::SyntaxKind::NamedPatternField
    ) {
        return node.token_span() == Some(span);
    }
    node.child_nodes().any(|child| field_shorthand(child, span))
}

type Moves = Vec<(PathBuf, PathBuf)>;

pub(crate) fn file_moves(files: Vec<lsp_types::FileRename>) -> BTreeSet<(PathBuf, PathBuf)> {
    let decode = |uri: &str| uri.parse().ok().and_then(|uri| path(&uri));
    files
        .iter()
        .filter_map(|file| Some((decode(&file.old_uri)?, decode(&file.new_uri)?)))
        .filter(|(old, new)| old != new)
        .collect()
}

fn paths_overlap(first: &Path, second: &Path) -> bool {
    let case_sensitive = !cfg!(windows);
    let matches = |path: &Path, prefix: &Path| {
        if case_sensitive {
            path.starts_with(prefix)
        } else {
            let mut components = path.components();
            prefix.components().all(|part| {
                components.next().is_some_and(|component| {
                    component
                        .as_os_str()
                        .as_encoded_bytes()
                        .eq_ignore_ascii_case(part.as_os_str().as_encoded_bytes())
                })
            })
        }
    };
    matches(first, second) || matches(second, first)
}

fn moves_inside(source: &Path, destination: &Path, from: &Path, to: &Path) -> bool {
    // The nested operation can change the name in its transported directory.
    source
        .parent()
        .and_then(|parent| parent.strip_prefix(from).ok())
        .is_some_and(|relative| destination.parent() == Some(to.join(relative).as_path()))
}

fn module_moves(
    source: &Path,
    new_name: &str,
    workspace: &WorkspaceIndex,
) -> Result<Moves, String> {
    let file = source.with_file_name(format!("{new_name}.nia"));
    module_move_to(source, file, workspace)
}

fn module_move_to(
    source: &Path,
    file: PathBuf,
    workspace: &WorkspaceIndex,
) -> Result<Moves, String> {
    let subtree = source.with_extension("");
    let target_subtree = file.with_extension("");
    let mut moves = vec![(source.to_path_buf(), file)];
    if subtree.exists() {
        if !subtree.is_dir() {
            return Err(format!(
                "Module subtree is not a directory ({})",
                normalized(&subtree)
            ));
        }
        moves.push((subtree, target_subtree));
    }
    for (old, new) in &moves {
        validate_move(old, new, workspace)?;
    }
    Ok(moves)
}

fn validate_move(old: &Path, new: &Path, workspace: &WorkspaceIndex) -> Result<(), String> {
    if old.is_dir() && new.starts_with(old) {
        return Err("A module subtree cannot move inside itself".into());
    }
    if !workspace.editable_source(old)
        || !workspace.editable_source(new)
        || workspace.contains_build_state(old)
        || old
            .canonicalize()
            .ok()
            .is_none_or(|path| normalized(&path) != normalized(old))
    {
        return Err(format!(
            "Cannot move a module outside the workspace ({})",
            normalized(old)
        ));
    }
    if old.parent() != new.parent()
        && let Some(parent) = new
            .parent()
            .and_then(|parent| parent.ancestors().find(|path| path.exists()))
        && parent
            .canonicalize()
            .ok()
            .is_none_or(|path| normalized(&path) != normalized(parent))
    {
        return Err(format!(
            "Cannot move a module through a linked destination ({})",
            normalized(parent)
        ));
    }
    check_destination(old, new)
}

fn check_destination(source: &Path, destination: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(metadata)
            if !metadata.file_type().is_symlink()
                && source != destination
                && source.parent() == destination.parent()
                && source
                    .file_name()
                    .zip(destination.file_name())
                    .is_some_and(|(old, new)| {
                        old.as_encoded_bytes()
                            .eq_ignore_ascii_case(new.as_encoded_bytes())
                    })
                && destination
                    .canonicalize()
                    .is_ok_and(|path| normalized(&path) == normalized(source)) =>
        {
            Ok(())
        }
        Ok(_) => Err(format!(
            "Module destination already exists ({})",
            normalized(destination)
        )),
        Err(error) => Err(format!(
            "Cannot inspect module destination ({}) ({error})",
            normalized(destination)
        )),
    }
}

fn shifted_bindings(
    before: Bindings,
    offsets: &EditOffsets<'_>,
    moves: &Moves,
    shorthand: &ShorthandFields,
    namespaces: &[NamespaceRewrite],
) -> Bindings {
    let mut rewrites = BTreeMap::<_, Vec<_>>::new();
    for rewrite in namespaces {
        rewrites
            .entry(rewrite.before.source.as_ref())
            .or_default()
            .push(rewrite);
    }
    for spans in rewrites.values_mut() {
        spans.sort_unstable_by_key(|rewrite| rewrite.old_range);
    }
    let rewrite_at = |source: &str, span: Span| {
        let locations = rewrites.get(source)?;
        let index = locations.partition_point(|rewrite| rewrite.old_range.start <= span.start);
        let rewrite = locations.get(index.checked_sub(1)?)?;
        relocation::contains(rewrite.old_range, span).then_some(*rewrite)
    };
    let shift_site = |site: Site| Site {
        span: offsets.binding_span(&site.source, site.span),
        source: relocated(&site.source, moves).map_or(site.source, |path| normalized(&path).into()),
    };
    let translate_site = |site: Site| {
        rewrite_at(&site.source, site.span)
            .and_then(|rewrite| rewrite.translated(site.span, offsets, moves))
            .unwrap_or_else(|| shift_site(site))
    };
    let mut updated = Bindings::new();
    for (source, occurrences) in before {
        let moved =
            relocated(&source, moves).map_or_else(|| source.clone(), |path| normalized(&path));
        updated.entry(moved.clone()).or_default();
        for (span, candidates) in occurrences {
            if let Some(rewrite) = rewrite_at(&source, span) {
                if let Some(projected) = rewrite.translated(span, offsets, moves) {
                    let bindings = updated.entry(projected.source.to_string()).or_default();
                    bindings
                        .entry(projected.span)
                        .or_default()
                        .extend(candidates.into_iter().map(|binding| Binding {
                            declaration: binding.declaration.map(translate_site),
                            alias: binding.alias.map(translate_site),
                        }));
                }
                continue;
            }
            let destination = updated.get_mut(&moved).expect("relocated binding source");
            let shifted = offsets.binding_span(&source, span);
            for binding in candidates {
                let binding_span = if let Some((target, name_len)) =
                    shorthand.get(&source).and_then(|spans| spans.get(&span))
                    && binding.alias.as_ref().or(binding.declaration.as_ref()) == Some(target)
                {
                    Span::new(shifted.start - name_len - 2, shifted.start - 2)
                } else {
                    shifted
                };
                destination
                    .entry(binding_span)
                    .or_default()
                    .insert(Binding {
                        declaration: binding.declaration.map(translate_site),
                        alias: binding.alias.map(translate_site),
                    });
            }
        }
    }
    updated
}
