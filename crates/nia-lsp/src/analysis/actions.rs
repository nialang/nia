// SPDX-License-Identifier: GPL-3.0-or-later
//! Projects source-owned compiler suggestions onto the current editor snapshot.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use lsp_types::{
    CodeAction, CodeActionKind, CodeActionParams, CodeActionTriggerKind, OneOf,
    OptionalVersionedTextDocumentIdentifier, TextDocumentEdit, TextEdit,
};
use nia_diagnostic::{DiagnosticSuggestion, SuggestionApplicability, codes};
use nia_lexer::{TokenKind, tokenize};
use nia_span::Span;

use super::{
    Analysis, AnalysisMode, Documents, File, MemberCompletion, OpenDocument, Session, VisibleName,
    editor_diagnostic, normalized,
};
use crate::completion::{Candidate, DocumentationSource};
use crate::document::{Document, text_workspace_edit};
use crate::rewrite::{EditOffsets, Edits, preserves_bindings};
use crate::workspace::{Bindings, Cancellation, Site, bindings, symbol_site};

impl Session {
    pub(crate) fn code_actions(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        params: &CodeActionParams,
        versioned: bool,
        cancel: &Cancellation,
    ) -> Vec<CodeAction> {
        let open = &documents[path];
        let mut actions = analysis.code_actions(path, open, params, versioned);
        if params.context.only.as_ref().is_some_and(|kinds| {
            kinds.iter().any(|kind| {
                *kind == CodeActionKind::SOURCE_ORGANIZE_IMPORTS || *kind == CodeActionKind::SOURCE
            })
        }) {
            actions.extend(self.organize_imports(analysis, documents, path, versioned, cancel));
        }
        if !requests_quick_fixes(params)
            || params.context.trigger_kind == Some(CodeActionTriggerKind::AUTOMATIC)
        {
            return actions;
        }
        let Some(file) = analysis
            .file(path)
            .filter(|file| file.text == open.document.text)
        else {
            return actions;
        };
        for item in analysis.source_diagnostics(path) {
            if cancel.check().is_err() {
                break;
            }
            if item.diagnostic.code.as_str() != codes::NAME_RESOLUTION.code
                || !item.diagnostic.suggestions.is_empty()
            {
                continue;
            }
            let diagnostic = editor_diagnostic(item, &open.document);
            if diagnostic.range.start > params.range.end
                || params.range.start > diagnostic.range.end
            {
                continue;
            }
            let Some(span) = item.diagnostic.primary_span() else {
                continue;
            };
            let quick_fix = |title, edit| CodeAction {
                title,
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic.clone()]),
                edit: Some(text_workspace_edit(
                    vec![TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri: open.uri.clone(),
                            version: Some(open.document.version),
                        },
                        edits: vec![OneOf::Left(edit)],
                    }],
                    versioned,
                )),
                ..CodeAction::default()
            };
            let summary = &item.diagnostic.summary;
            let (span, candidates) = if let Some(name) = summary
                .strip_prefix("unknown method `")
                .and_then(|name| name.strip_suffix('`'))
            {
                let Some((span, call)) = method_call_spans(file.syntax().tree.green_root(), span)
                else {
                    continue;
                };
                if file.text.get(span.start..span.end) != Some(name) {
                    continue;
                }
                if let Some(edit) = self
                    .verified_method_spelling_edit(analysis, documents, path, span, call, cancel)
                {
                    let title = format!("Change method name to `{}`", edit.new_text);
                    actions.push(quick_fix(title, edit));
                }
                (
                    span,
                    self.find_import_candidates(
                        analysis,
                        documents,
                        path,
                        cancel,
                        |view, file, aliases| {
                            view.extension_imports(file, |method| method == name, aliases, cancel)
                        },
                    ),
                )
            } else {
                let Some(name) = file.text.get(span.start..span.end) else {
                    continue;
                };
                if !crate::rename::identifier(name)
                    || !["unknown value", "unknown type"]
                        .iter()
                        .any(|prefix| *summary == format!("{prefix} `{name}`"))
                    || analysis.symbol_at_offset(file, span.start).is_some()
                {
                    continue;
                }
                (
                    span,
                    self.find_import_candidates(
                        analysis,
                        documents,
                        path,
                        cancel,
                        |view, file, aliases| {
                            view.import_candidates(
                                file,
                                |item| item.name.as_ref() == name,
                                aliases,
                                cancel,
                            )
                        },
                    ),
                )
            };
            let Some(candidates) = candidates else {
                continue;
            };
            for candidate in candidates {
                let Some(import) = self.verified_import_edit(
                    analysis,
                    documents,
                    path,
                    ImportUse::Existing(span),
                    &candidate,
                    cancel,
                ) else {
                    continue;
                };
                let action = quick_fix(format!("Import `{}`", candidate.path), import);
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    fn verified_method_spelling_edit(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        span: Span,
        call: Span,
        cancel: &Cancellation,
    ) -> Option<TextEdit> {
        let file = analysis.file(path)?;
        let name = file.text.get(span.start..span.end)?;
        let receiver = MemberCompletion::at(&file.text, span.end)?.receiver(file)?;
        let members = analysis
            .db
            .source_receiver_members(
                file.module,
                receiver,
                nia_compiler_query::SourceReceiverLookup::Completion(""),
                Some(cancel.token()),
            )
            .ok()??;
        let replacement = nia_symbol::closest_text_candidate(
            name,
            members.methods.into_iter().filter_map(|method| {
                analysis
                    .db
                    .source_symbol_text(method.name)
                    .map(|text| text.to_string())
            }),
        )?;
        let open = documents.get(path)?;
        let mut updated = documents.clone();
        let mut text = file.text.to_string();
        text.replace_range(span.start..span.end, &replacement);
        updated.get_mut(path)?.document = Document::new(open.document.version, text);
        let after = self
            .analyze_snapshot(&updated, &analysis.request, cancel, AnalysisMode::Full)
            .ok()?;
        let source = normalized(path);
        let edits = Edits::from([(
            source.clone(),
            BTreeMap::from([(span, replacement.clone())]),
        )]);
        let offsets = EditOffsets::new(&edits);
        let updated_call = offsets.diagnostic_span(&source, call)?;
        after
            .db
            .source_resolved_call(after.file(path)?.module, updated_call, Some(cancel.token()))
            .ok()??;
        verified_import_context(analysis, &after, &offsets, None, cancel)?;
        Some(TextEdit::new(
            file.lines.range(&file.text, span),
            replacement,
        ))
    }

    pub(super) fn complete_imports(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        position: lsp_types::Position,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let file = analysis.file(path)?;
        if let Some(end) = completion_semicolon(file, position) {
            // The parser suppresses body facts until the statement terminates.
            // Compare two valid snapshots so binding verification remains active.
            // Both the completion range and the import precede this insertion.
            let mut overlay = documents.clone();
            let document = &mut overlay.get_mut(path)?.document;
            let mut text = document.text.to_string();
            text.insert(end, ';');
            if file.text[end..].trim().is_empty() {
                // Nested blocks may still be open when the user types at EOF.
                // Count lexer tokens so braces in strings or comments are inert.
                let open_blocks =
                    tokenize(&text)
                        .iter()
                        .fold(0usize, |open, token| match token.kind {
                            TokenKind::LBrace => open + 1,
                            TokenKind::RBrace => open.saturating_sub(1),
                            _ => open,
                        });
                text.extend(std::iter::repeat_n('}', open_blocks));
            }
            *document = Document::new(document.version, text);
            let checked = self
                .analyze_snapshot(&overlay, &analysis.request, cancel, AnalysisMode::Full)
                .ok()?;
            let names = checked.complete(path, position)?;
            if !names.is_empty() {
                return Some(names);
            }
            return self.complete_import_names(&checked, &overlay, path, position, cancel);
        }
        self.complete_import_names(analysis, documents, path, position, cancel)
    }

    fn complete_import_names(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        position: lsp_types::Position,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let file = analysis.file(path)?;
        let (span, prefix, type_only) = crate::editing::unqualified_completion(file, position)?;
        if analysis.symbol_at_offset(file, span.start).is_some() {
            return None;
        }
        let candidates = self.find_import_candidates(
            analysis,
            documents,
            path,
            cancel,
            |view, file, aliases| {
                view.import_candidates(
                    file,
                    |item| completion_matches_import(item, prefix, type_only),
                    aliases,
                    cancel,
                )
            },
        )?;
        let range = file.lines.range(&file.text, span);
        let mut items = Vec::new();
        for candidate in candidates {
            cancel.check().ok()?;
            let Some(import) = self.verified_import_edit(
                analysis,
                documents,
                path,
                ImportUse::Completion(span),
                &candidate,
                cancel,
            ) else {
                continue;
            };
            items.push(candidate.completion(range, import));
        }
        Some(items)
    }

    fn find_import_candidates(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        cancel: &Cancellation,
        collect: impl Fn(&Analysis, &File, Option<&BTreeSet<String>>) -> Option<Vec<ImportCandidate>>,
    ) -> Option<Vec<ImportCandidate>> {
        let file = analysis.file(path)?;
        let mut candidates = collect(analysis, file, None)?;
        let aliases = analysis.unmounted_aliases(file);
        if aliases.is_empty() {
            return Some(candidates);
        }
        let mut overlay = documents.clone();
        let open = overlay.get_mut(path)?;
        let mut text = String::new();
        for alias in &aliases {
            text.push_str(&format!("using {alias}::*;\n"));
        }
        text.push_str(&file.text);
        open.document = Document::new(open.document.version, text);
        if let Ok(discovery) = self.analyze_snapshot(
            &overlay,
            &analysis.request,
            cancel,
            AnalysisMode::Declarations(None),
        ) && let Some(discovered) = discovery
            .file(path)
            .and_then(|file| collect(&discovery, file, Some(&aliases)))
        {
            candidates.extend(discovered);
        }
        candidates.sort_by(|left, right| {
            (left.path.len(), &left.path).cmp(&(right.path.len(), &right.path))
        });
        let mut seen = BTreeSet::new();
        candidates
            .retain(|candidate| seen.insert((candidate.target.clone(), candidate.name.clone())));
        candidates.sort_by(|left, right| left.path.cmp(&right.path));
        Some(candidates)
    }

    pub(super) fn complete_extension_imports(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        member: &MemberCompletion,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let file = analysis.file(path)?;
        let span = member.replacement();
        let prefix = member.prefix(&file.text);
        let has_call = is_method_callee(file.syntax().tree.green_root(), span);
        let candidates = self.find_import_candidates(
            analysis,
            documents,
            path,
            cancel,
            |view, file, aliases| {
                view.extension_imports(file, |name| name.starts_with(prefix), aliases, cancel)
            },
        )?;
        let range = file.lines.range(&file.text, span);
        let mut items = Vec::new();
        if has_call {
            for candidate in candidates {
                cancel.check().ok()?;
                if let Some(import) = self.verified_import_edit(
                    analysis,
                    documents,
                    path,
                    ImportUse::Existing(span),
                    &candidate,
                    cancel,
                ) {
                    items.push(candidate.completion(range, import));
                }
            }
        } else {
            // Every method from the same module proposes the same source edit.
            // Check that edit once, asking the receiver checker for all its names.
            let mut imports = BTreeMap::<String, Vec<ImportCandidate>>::new();
            for candidate in candidates {
                imports
                    .entry(candidate.path.clone())
                    .or_default()
                    .push(candidate);
            }
            for candidates in imports.into_values() {
                cancel.check().ok()?;
                if let Some(verified) = self
                    .verified_member_imports(analysis, documents, path, member, candidates, cancel)
                {
                    items.extend(verified);
                }
            }
        }
        Some(items)
    }

    fn verified_member_imports(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        member: &MemberCompletion,
        candidates: Vec<ImportCandidate>,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let open = documents.get(path)?;
        let file = analysis
            .file(path)
            .filter(|file| file.text == open.document.text)?;
        let (at, import) = import_insertion(&file.text, &candidates.first()?.path);
        let source = normalized(path);
        let edits = Edits::from([(source, BTreeMap::from([(at, import.clone())]))]);
        let offsets = EditOffsets::new(&edits);
        let mut updated = documents.clone();
        let mut probe = member.without_member_name(&file.text);
        probe.insert_str(at.start, &import);
        updated.get_mut(path)?.document = Document::new(open.document.version, probe);
        let analyzed = self
            .analyze_snapshot(
                &updated,
                &analysis.request,
                cancel,
                AnalysisMode::Declarations(None),
            )
            .ok()?;
        let probed = analyzed.file(path)?;
        let cursor = import.len() + member.replacement().start;
        let receiver = MemberCompletion::at(&probed.text, cursor)?.receiver(probed)?;
        let names: Vec<_> = candidates
            .iter()
            .map(|candidate| {
                nia_symbol::SymbolId::from_stable_hash(nia_symbol::stable_hash(&candidate.name))
            })
            .collect();
        let checked = analyzed
            .db
            .source_receiver_members(
                probed.module,
                receiver,
                nia_compiler_query::SourceReceiverLookup::Named(&names),
                Some(cancel.token()),
            )
            .ok()??;
        let applicable: Vec<_> = candidates
            .into_iter()
            .zip(names)
            .filter_map(|(candidate, name)| {
                let target = offsets.binding_span(&candidate.target.source, candidate.target.span);
                checked
                    .methods
                    .iter()
                    .any(|method| {
                        method.name == name
                            && method.declaration.as_ref().is_some_and(|(source, span)| {
                                source.as_str() == candidate.target.source.as_ref()
                                    && span.start <= target.start
                                    && target.end <= span.end
                            })
                    })
                    .then_some(candidate)
            })
            .collect();
        if applicable.is_empty() {
            return None;
        }

        let mut edited = file.text.to_string();
        edited.insert_str(at.start, &import);
        updated.get_mut(path)?.document = Document::new(open.document.version, edited);
        let after = self
            .analyze_snapshot(&updated, &analysis.request, cancel, AnalysisMode::Full)
            .ok()?;
        verified_import_context(analysis, &after, &offsets, None, cancel)?;
        let edit = TextEdit::new(file.lines.range(&file.text, at), import);
        let range = file.lines.range(&file.text, member.replacement());
        Some(
            applicable
                .into_iter()
                .map(|candidate| candidate.completion(range, edit.clone()))
                .collect(),
        )
    }

    fn verified_import_edit(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        usage: ImportUse,
        candidate: &ImportCandidate,
        cancel: &Cancellation,
    ) -> Option<TextEdit> {
        let (ImportUse::Completion(span) | ImportUse::Existing(span)) = usage;
        let open = documents.get(path)?;
        let file = analysis
            .file(path)
            .filter(|file| file.text == open.document.text)?;
        let (at, text) = import_insertion(&file.text, &candidate.path);
        let source = normalized(path);
        let mut changes = BTreeMap::from([(at, text.clone())]);
        let mut edited = file.text.to_string();
        if file.text[span.start..span.end] != *candidate.name {
            changes.insert(span, candidate.name.to_string());
            edited.replace_range(span.start..span.end, &candidate.name);
        }
        edited.insert_str(at.start, &text);
        let edits = Edits::from([(source.clone(), changes)]);
        let mut updated = documents.clone();
        updated.get_mut(path)?.document = Document::new(open.document.version, edited);
        let after = self
            .analyze_snapshot(&updated, &analysis.request, cancel, AnalysisMode::Full)
            .ok()?;
        let offsets = EditOffsets::new(&edits);
        let name = offsets.binding_span(&source, span);
        let unfinished = (matches!(usage, ImportUse::Completion(_))
            && candidate.kind == Some(nia_defs::DefKind::Function)
            && !file.text[span.end..].trim_start().starts_with('('))
        .then_some((source.as_str(), name));
        let current = verified_import_context(analysis, &after, &offsets, unfinished, cancel)?;
        let target = Site {
            source: candidate.target.source.clone(),
            span: offsets.binding_span(&candidate.target.source, candidate.target.span),
        };
        matches_import_target(&source, span, &target, &offsets, &current)
            .then(|| TextEdit::new(file.lines.range(&file.text, at), text))
    }
}

enum ImportUse {
    Existing(Span),
    Completion(Span),
}

pub(super) struct ImportCandidate {
    target: Site,
    path: String,
    name: std::sync::Arc<str>,
    kind: Option<nia_defs::DefKind>,
    declaration: Option<(String, Option<DocumentationSource>)>,
}

impl ImportCandidate {
    fn completion(self, range: lsp_types::Range, import: TextEdit) -> Candidate {
        let mut item = crate::editing::completion_item(
            self.name.to_string(),
            self.kind.map(crate::editing::completion_kind),
            range,
        );
        item.label_details = Some(lsp_types::CompletionItemLabelDetails {
            detail: None,
            description: Some(self.path),
        });
        if let Some((header, docs)) = self.declaration {
            item.detail = Some(header);
            item.docs = docs;
        }
        item.additional_text_edits = Some(vec![import]);
        item
    }
}

impl Analysis {
    pub(super) fn may_complete_import(
        &self,
        path: &Path,
        position: lsp_types::Position,
        cancel: &Cancellation,
    ) -> bool {
        let Some(file) = self.file(path) else {
            return false;
        };
        if completion_semicolon(file, position).is_some() {
            return true;
        }
        let Some((_, prefix, type_only)) = crate::editing::unqualified_completion(file, position)
        else {
            return false;
        };
        !self.unmounted_aliases(file).is_empty()
            || self
                .import_candidates(
                    file,
                    |item| completion_matches_import(item, prefix, type_only),
                    None,
                    cancel,
                )
                .is_some_and(|candidates| !candidates.is_empty())
    }

    fn unmounted_aliases(&self, file: &File) -> BTreeSet<String> {
        let Some(module) = self.graph.get(file.module) else {
            return BTreeSet::new();
        };
        let mounted: BTreeSet<_> = self
            .graph
            .package_aliases(file.module)
            .map(|(alias, _)| alias)
            .collect();
        let owner = self
            .graph
            .current_package_root(file.module)
            .and_then(|id| self.graph.get(id));
        self.request
            .check
            .module_map
            .declared_aliases(&module.path)
            .filter(|(alias, name, root)| {
                !mounted.contains(alias)
                    && owner.is_none_or(|owner| root.identity_ref() != owner.path.identity_ref())
                    && crate::rename::identifier(name)
            })
            .map(|(_, name, _)| name.to_owned())
            .collect()
    }

    fn code_actions(
        &self,
        path: &Path,
        open: &OpenDocument,
        params: &CodeActionParams,
        versioned: bool,
    ) -> Vec<CodeAction> {
        let document = &open.document;
        if !requests_quick_fixes(params)
            || self
                .file(path)
                .is_none_or(|file| file.text != document.text)
        {
            return Vec::new();
        }
        let mut actions = Vec::new();
        for item in self.source_diagnostics(path) {
            let suggestions = &item.diagnostic.suggestions;
            if suggestions.is_empty() {
                continue;
            }
            let diagnostic = editor_diagnostic(item, document);
            if diagnostic.range.start > params.range.end
                || params.range.start > diagnostic.range.end
            {
                continue;
            }
            let mut preferred = suggestions.iter().filter(|suggestion| {
                suggestion.applicability == SuggestionApplicability::MachineApplicable
            });
            let unique_preferred = preferred.next().is_some() && preferred.next().is_none();
            for suggestion in suggestions.iter() {
                let Some(edits) = suggestion_edits(document, suggestion) else {
                    continue;
                };
                let edit = TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: open.uri.clone(),
                        version: Some(document.version),
                    },
                    edits,
                };
                let action = CodeAction {
                    title: suggestion.message.clone(),
                    kind: Some(CodeActionKind::QUICKFIX),
                    diagnostics: Some(vec![diagnostic.clone()]),
                    edit: Some(text_workspace_edit(vec![edit], versioned)),
                    is_preferred: (unique_preferred
                        && suggestion.applicability == SuggestionApplicability::MachineApplicable)
                        .then_some(true),
                    ..CodeAction::default()
                };
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    fn import_namespaces(
        &self,
        file: &File,
        cancel: &Cancellation,
    ) -> Option<BTreeMap<Vec<String>, nia_ids::ModuleId>> {
        let scopes = self.db.source_import_scopes(file.module).ok()?;
        let imports = scopes.effective_scope(Span::default());
        let root = self.graph.current_package_root(file.module)?;
        let mut paths: BTreeMap<Vec<String>, _> = imports
            .modules
            .iter()
            .filter_map(|(alias, module)| {
                Some((
                    vec![self.db.source_symbol_text(*alias)?.to_string()],
                    *module,
                ))
            })
            .collect();
        let mut packages = BTreeMap::<_, Vec<_>>::new();
        packages.entry(root).or_default().push("root".to_owned());
        for (alias, package) in self.graph.package_aliases(file.module) {
            let Some(name) = self.db.source_symbol_text(alias) else {
                continue;
            };
            if matches!(tokenize(&name).as_slice(), [token, _] if token.kind == TokenKind::Ident) {
                packages.entry(package).or_default().push(name.to_string());
            }
        }
        for module in self.graph.modules() {
            cancel.check().ok()?;
            if module.id == file.module {
                continue;
            }
            let Some(roots) = self
                .graph
                .current_package_root(module.id)
                .and_then(|root| packages.get(&root))
            else {
                continue;
            };
            let Some(segments) = module
                .module_path
                .segments
                .iter()
                .map(|segment| {
                    self.db
                        .source_symbol_text(*segment)
                        .map(|name| name.to_string())
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            for root in roots {
                let qualifier: Vec<_> = std::iter::once(root.as_str())
                    .chain(segments.iter().map(String::as_str))
                    .collect();
                if self
                    .resolve_namespace(file.module, &scopes, Span::default(), &qualifier)
                    .ok()?
                    == Some(module.id)
                {
                    paths.insert(
                        qualifier.into_iter().map(str::to_owned).collect(),
                        module.id,
                    );
                }
            }
        }
        Some(paths)
    }

    fn extension_imports(
        &self,
        file: &File,
        matches: impl Fn(&str) -> bool,
        aliases: Option<&BTreeSet<String>>,
        cancel: &Cancellation,
    ) -> Option<Vec<ImportCandidate>> {
        let mut paths: Vec<_> = self.import_namespaces(file, cancel)?.into_iter().collect();
        paths.sort_by(|(left, _), (right, _)| (left.len(), left).cmp(&(right.len(), right)));
        let mut found = BTreeSet::new();
        let mut candidates = Vec::new();
        for (path, module) in paths {
            cancel.check().ok()?;
            if aliases.is_some_and(|aliases| !aliases.contains(&path[0]))
                || module == file.module
                || !found.insert(module)
            {
                continue;
            }
            let Some(definitions) = self.defs.get(&module) else {
                continue;
            };
            for (def_id, def) in definitions.defs.iter() {
                if def.kind == nia_defs::DefKind::Method
                    && let Some(name) = self.db.source_symbol_text(def.name)
                    && matches(&name)
                {
                    let symbol = super::Symbol::Global(nia_ids::GlobalDefId {
                        module_id: module,
                        def_id,
                    });
                    let Some(target) = symbol_site(self, symbol) else {
                        continue;
                    };
                    candidates.push(ImportCandidate {
                        target,
                        path: path.join("::"),
                        name,
                        kind: Some(nia_defs::DefKind::Method),
                        declaration: self.completion_declaration(
                            symbol,
                            Some(lsp_types::CompletionItemKind::METHOD),
                        ),
                    });
                }
            }
        }
        Some(candidates)
    }

    fn import_candidates(
        &self,
        file: &File,
        matches: impl Fn(&VisibleName) -> bool,
        aliases: Option<&BTreeSet<String>>,
        cancel: &Cancellation,
    ) -> Option<Vec<ImportCandidate>> {
        let mut found = BTreeMap::<_, ImportCandidate>::new();
        for (path, module) in self.import_namespaces(file, cancel)? {
            cancel.check().ok()?;
            if aliases.is_some_and(|aliases| !aliases.contains(&path[0])) {
                continue;
            }
            let available = self.namespace_names(file.module, module).ok()?;
            for item in available.into_iter().filter(&matches) {
                let Some(target) = item.symbol.and_then(|symbol| symbol_site(self, symbol)) else {
                    continue;
                };
                let import = format!("{}::{}", path.join("::"), item.name);
                let key = (target.clone(), item.name.clone());
                if let Some(current) = found.get_mut(&key) {
                    if (import.len(), &import) < (current.path.len(), &current.path) {
                        current.path = import;
                    }
                } else {
                    let declaration = item.symbol.and_then(|symbol| {
                        self.completion_declaration(
                            symbol,
                            item.kind.map(crate::editing::completion_kind),
                        )
                    });
                    found.insert(
                        key,
                        ImportCandidate {
                            target,
                            path: import,
                            name: item.name,
                            kind: item.kind,
                            declaration,
                        },
                    );
                }
            }
        }
        let mut candidates: Vec<_> = found.into_values().collect();
        candidates.sort_by(|left, right| left.path.cmp(&right.path));
        Some(candidates)
    }
}

fn method_call_spans(node: &nia_syntax::GreenNode, callee: Span) -> Option<(Span, Span)> {
    use nia_syntax::SyntaxKind;
    if node.kind() == &SyntaxKind::CallExpr
        && node
            .child_nodes()
            .find(|child| child.kind().is_expr())?
            .token_span()
            == Some(callee)
        && let Some((name, true)) = crate::editing::call_target(node)
    {
        return Some((name, node.token_span()?));
    }
    node.child_nodes()
        .find(|child| child.span().start <= callee.start && callee.end <= child.span().end)
        .and_then(|child| method_call_spans(child, callee))
}

fn is_method_callee(node: &nia_syntax::GreenNode, member: Span) -> bool {
    if node.kind() == &nia_syntax::SyntaxKind::CallExpr
        && crate::editing::call_target(node) == Some((member, true))
    {
        return true;
    }
    node.child_nodes()
        .find(|child| child.span().start <= member.start && member.end <= child.span().end)
        .is_some_and(|child| is_method_callee(child, member))
}

fn import_insertion(source: &str, path: &str) -> (Span, String) {
    // A blank line separates a file header from comments on the first item.
    // An SPDX identifier also belongs to the file without a separating line.
    let mut offset = 0;
    let mut insertion = 0;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("//") {
            break;
        }
        offset += line.len();
        if trimmed.is_empty() || trimmed.starts_with("// SPDX-License-Identifier:") {
            insertion = offset;
        }
    }
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    (
        Span::new(insertion, insertion),
        format!("using {path};{newline}{newline}"),
    )
}

fn completion_semicolon(file: &File, position: lsp_types::Position) -> Option<usize> {
    let offset = file.lines.offset(&file.text, position)?;
    let end = crate::editing::name_span(&file.text, offset).end;
    file.syntax()
        .errors
        .iter()
        .any(|error| {
            error.kind == nia_syntax::ParseErrorKind::MissingSemicolon && error.span.end == end
        })
        .then_some(end)
}

fn completion_matches_import(item: &VisibleName, prefix: &str, type_only: bool) -> bool {
    use nia_defs::DefKind;
    item.name.starts_with(prefix)
        && item.kind.is_some_and(|kind| {
            if type_only {
                matches!(
                    kind,
                    DefKind::Struct
                        | DefKind::Enum
                        | DefKind::Union
                        | DefKind::Trait
                        | DefKind::TypeAlias
                )
            } else {
                matches!(kind, DefKind::Function | DefKind::Const | DefKind::Global)
            }
        })
}

fn requests_quick_fixes(params: &CodeActionParams) -> bool {
    params.context.only.as_ref().is_none_or(|kinds| {
        kinds
            .iter()
            .any(|kind| kind.as_str().is_empty() || *kind == CodeActionKind::QUICKFIX)
    })
}

fn verified_import_context(
    before: &Analysis,
    after: &Analysis,
    offsets: &EditOffsets<'_>,
    unfinished: Option<(&str, Span)>,
    cancel: &Cancellation,
) -> Option<Bindings> {
    // While typing a callee, the bare function value can have the wrong type
    // for its surrounding expression. Verify its identity and other bindings
    // even before the user writes the arguments.
    let errors = after.errors().filter(|item| {
        !unfinished.is_some_and(|(path, name)| {
            item.path.as_str() == path
                && item.diagnostic.code.as_str() == codes::TYPE_CHECK.code
                && item
                    .diagnostic
                    .primary_span()
                    .is_some_and(|span| span.start <= name.start && name.end <= span.end)
        })
    });
    if offsets.new_error(before.errors(), errors, &[]).is_some() {
        return None;
    }
    let mut previous = bindings(before, cancel).ok()?;
    let current = bindings(after, cancel).ok()?;
    // Resolving a missing call can retire a speculative toolchain provider.
    // Bindings in sources that still participate retain their exact targets.
    previous.retain(|source, _| {
        current.contains_key(source)
            || !before
                .files
                .get(source)
                .and_then(|file| before.graph.get(file.module))
                .is_some_and(|module| {
                    module
                        .path
                        .identity_ref()
                        .normalized_path()
                        .starts_with("toolchain:/")
                })
    });
    preserves_bindings(
        previous,
        &current,
        |source, span| offsets.binding_span(source, span),
        cancel,
    )
    .then_some(current)
}

fn matches_import_target(
    source: &str,
    use_span: Span,
    target: &Site,
    offsets: &EditOffsets<'_>,
    current: &Bindings,
) -> bool {
    current
        .get(source)
        .and_then(|entries| entries.get(&offsets.binding_span(source, use_span)))
        .is_some_and(|candidates| {
            candidates
                .iter()
                .all(|binding| binding.declaration.as_ref() == Some(target))
        })
}

fn suggestion_edits(
    document: &Document,
    suggestion: &DiagnosticSuggestion,
) -> Option<Vec<OneOf<TextEdit, lsp_types::AnnotatedTextEdit>>> {
    let mut edits: Vec<_> = suggestion.edits.iter().collect();
    edits.sort_by_key(|edit| edit.span);
    if edits.is_empty()
        || edits.windows(2).any(|pair| {
            pair[0].span.end > pair[1].span.start || pair[0].span.start == pair[1].span.start
        })
    {
        return None;
    }
    edits
        .into_iter()
        .map(|edit| {
            document.text.get(edit.span.start..edit.span.end)?;
            Some(OneOf::Left(TextEdit::new(
                document.lines.range(&document.text, edit.span),
                edit.replacement.clone(),
            )))
        })
        .collect()
}
