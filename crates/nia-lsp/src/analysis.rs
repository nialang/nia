// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use lsp_types::{
    CompletionItemKind, Diagnostic, DiagnosticSeverity, DocumentHighlight, Location,
    NumberOrString, Position, Uri,
};
use nia_compiler_query::{CheckedModule, CompilerDatabase, LexicalUsingScopes, ProgramDiagnostic};
use nia_const_check::{ConstCheck, ConstKey, ConstValue};
use nia_defs::{
    DefCollection, DefKind, ModulePublicSurface, ModuleUsingScope, PublicNamespace,
    PublicSurfaceLookup, UsingScopeLookup,
};
use nia_diagnostic::LabelStyle;
use nia_driver::{CheckRequest, Driver, DriverConfig};
use nia_ids::{GlobalDefId, InternedTyId, LocalId, ModuleId};
use nia_imports::{ModuleGraphSnapshot, ModuleRootSegment};
use nia_lexer::TokenKind;
use nia_loader_query::{LoaderDatabase, SourceFrontendSnapshot};
use nia_sema_ir::{ResolvedCall, SemanticValueUse};
use nia_source::SourcePath;
use nia_span::Span;
use nia_symbol::{SymbolId, stable_hash};
use nia_syntax::{GreenElement, GreenNode, GreenToken, SyntaxKind};
use nia_toolchain::ToolchainLayout;
use nia_ty::{TyKind, TypeStore};
use nia_type_resolve::TypeNameResolution;
use url::Url;

use crate::completion::{Candidate, DocumentationSource};
use crate::document::{Document, Lines};
use crate::editing::{CallableDeclaration, MemberCompletion, call_target, field_accesses};
use crate::highlight::{Class, Kind, Resolved};
use crate::project::{EditorRequest, Projects};
use crate::workspace::Cancellation;

mod actions;
mod imports;
mod namespaces;
mod organize;
#[cfg(test)]
mod rename_tests;
use imports::ImportOccurrences;

type CompletionDeclaration = (String, Option<DocumentationSource>);

fn namespace_root(name: &str) -> ModuleRootSegment {
    match name {
        "self" => ModuleRootSegment::Current,
        "root" => ModuleRootSegment::Root,
        "super" => ModuleRootSegment::Parent,
        name => ModuleRootSegment::Named(SymbolId::from_stable_hash(stable_hash(name))),
    }
}

pub(crate) type Documents = BTreeMap<PathBuf, OpenDocument>;

#[derive(Clone)]
pub(crate) struct OpenDocument {
    pub(crate) uri: Uri,
    pub(crate) document: Document,
}

pub(crate) fn path(uri: &Uri) -> Option<PathBuf> {
    let path = Url::parse(uri.as_str()).ok()?.to_file_path().ok()?;
    #[cfg(windows)]
    let path = PathBuf::from(normalized(&path));
    Some(path)
}

pub(crate) fn uri(path: &Path) -> Option<Uri> {
    #[cfg(windows)]
    {
        let path = canonicalize_parent(path);
        uri_lexical(&path)
    }
    #[cfg(not(windows))]
    uri_lexical(path)
}

fn uri_lexical(path: &Path) -> Option<Uri> {
    Url::from_file_path(path).ok()?.as_str().parse().ok()
}

#[derive(Clone, Default)]
pub(crate) struct UriPathMapper {
    roots: Vec<(PathBuf, PathBuf)>,
}

impl UriPathMapper {
    pub(crate) fn from_documents(documents: &Documents) -> Self {
        let mut roots = Vec::new();
        for (identity, document) in documents {
            let Some(display) = Url::parse(document.uri.as_str())
                .ok()
                .and_then(|uri| uri.to_file_path().ok())
            else {
                continue;
            };
            let identity = PathBuf::from(normalized(identity));
            let identity_ancestors = identity.ancestors().collect::<Vec<_>>();
            let display_ancestors = display.ancestors().collect::<Vec<_>>();
            for (identity, display) in identity_ancestors.into_iter().zip(display_ancestors) {
                roots.push((identity.to_owned(), display.to_owned()));
            }
        }
        roots.sort_by_key(|(identity, _)| std::cmp::Reverse(identity.components().count()));
        roots.dedup_by(|left, right| left.0 == right.0);
        Self { roots }
    }

    pub(crate) fn uri(&self, path: &Path) -> Option<Uri> {
        let identity = PathBuf::from(normalized(path));
        self.roots
            .iter()
            .find_map(|(root, display)| {
                identity
                    .strip_prefix(root)
                    .ok()
                    .and_then(|relative| uri_lexical(&display.join(relative)))
            })
            .or_else(|| uri(path))
    }
}

pub(crate) fn normalized(path: &Path) -> String {
    #[cfg(windows)]
    let path = canonicalize_parent(path);
    let normalized = nia_source::normalize_path(&path.to_string_lossy());
    #[cfg(windows)]
    {
        let mut normalized = normalized;
        if normalized.as_bytes().get(1) == Some(&b':')
            && normalized.as_bytes()[0].is_ascii_lowercase()
        {
            let drive = char::from(normalized.as_bytes()[0].to_ascii_uppercase());
            normalized.replace_range(..1, &drive.to_string());
        }
        normalized
    }
    #[cfg(not(windows))]
    normalized
}

#[cfg(windows)]
fn canonicalize_parent(path: &Path) -> PathBuf {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return path.to_owned();
    };
    let mut existing = parent;
    let mut suffix = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return path.to_owned();
        };
        suffix.push(name.to_owned());
        let Some(next) = existing.parent() else {
            return path.to_owned();
        };
        existing = next;
    }
    if !existing.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(is_windows_short_name)
    }) {
        return path.to_owned();
    }
    let Ok(canonical_existing) = existing.canonicalize() else {
        return path.to_owned();
    };
    let mut original = existing.components();
    let mut canonical = canonical_existing.components();
    let mut expanded = PathBuf::new();
    while let (Some(component), Some(canonical_component)) = (original.next(), canonical.next()) {
        let text = component.as_os_str().to_str();
        if text.is_some_and(is_windows_short_name) {
            expanded.push(canonical_component.as_os_str());
        } else {
            expanded.push(component.as_os_str());
        }
    }
    for component in suffix.into_iter().rev() {
        expanded.push(component);
    }
    expanded.join(file_name)
}

#[cfg(windows)]
fn is_windows_short_name(component: &str) -> bool {
    if !component.is_ascii() {
        return false;
    }
    let Some((_, suffix)) = component.rsplit_once('~') else {
        return false;
    };
    let prefix_length = component.len() - suffix.len() - 1;
    let (digits, extension) = suffix.split_once('.').unwrap_or((suffix, ""));
    (1..=6).contains(&prefix_length)
        && (1..=6).contains(&digits.len())
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && extension.len() <= 3
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub(crate) struct Session {
    pub(crate) toolchain: Arc<ToolchainLayout>,
    drivers: RefCell<VecDeque<CompilationEntry>>,
    frontend_snapshot: Option<SourceFrontendSnapshot>,
    overlays: BTreeMap<PathBuf, Arc<str>>,
    source_revision: u64,
    pub(crate) workspace_entry_capacity: usize,
    configuration_changed: bool,
    member_probe: Option<MemberProbe>,
    pub(crate) projects: Projects,
    pub(crate) workspace_index: Option<crate::workspace::WorkspaceSnapshot>,
    pub(crate) changed_disk_sources: BTreeSet<String>,
    uri_paths: UriPathMapper,
}

pub(crate) fn changed_embedded_paths<'a>(
    resources: impl Iterator<Item = &'a nia_source::EmbeddedResource>,
) -> BTreeSet<String> {
    let mut seen = std::collections::HashSet::new();
    resources
        .filter(|resource| seen.insert(*resource) && !resource.is_current())
        .map(embedded_path)
        .collect()
}

pub(crate) fn embedded_path(resource: &nia_source::EmbeddedResource) -> String {
    normalized(&resource.resolve_at(Path::new(resource.source.as_str())))
}

struct CompilationEntry {
    request: EditorRequest,
    driver: Driver,
    overlays_current: bool,
    consulted_sources: Option<Arc<BTreeSet<String>>>,
    embedded_inputs: std::collections::HashSet<nia_source::EmbeddedResource>,
}

impl CompilationEntry {
    fn frontend_snapshot(&self) -> Option<SourceFrontendSnapshot> {
        self.driver.source_frontend_snapshot().ok()
    }
}

pub(crate) fn combined_frontend_snapshot(
    snapshots: impl IntoIterator<Item = SourceFrontendSnapshot>,
) -> Option<SourceFrontendSnapshot> {
    let mut snapshots = snapshots.into_iter();
    let mut combined = snapshots.next()?;
    for snapshot in snapshots {
        combined.merge(snapshot);
    }
    Some(combined)
}

pub(crate) const MIN_RETAINED_COMPILATION_ENTRIES: usize = 1;
const MAX_WORKSPACE_ENTRY_PARALLELISM: usize = 3;

pub(crate) fn workspace_entry_parallelism() -> usize {
    // Each entry has its own compiler session with a parallel query executor.
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .div_ceil(2)
        .min(MAX_WORKSPACE_ENTRY_PARALLELISM)
}

struct MemberProbe {
    source_revision: u64,
    analysis: Arc<Analysis>,
    receiver: (ModuleId, Span),
    prefix: String,
    graph: ModuleGraphSnapshot,
    candidates: Vec<Candidate>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceAnalysis {
    Index,
    Symbols,
    RenameVerification,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnalysisMode<'a> {
    Full,
    Workspace(WorkspaceAnalysis),
    Declarations(Option<&'a str>),
    Diagnostics(&'a str),
    Publication(&'a str),
}

#[derive(Clone, Copy)]
pub(crate) enum EditorProjection {
    Diagnostics,
    Document,
    Full,
}

impl AnalysisMode<'_> {
    fn can_reuse(self, analysis: &Analysis) -> bool {
        if let Some(focus) = &analysis.declaration_focus {
            return matches!(self, Self::Declarations(Some(path)) if focus == path);
        }
        if analysis.declaration_only {
            return matches!(
                self,
                Self::Declarations(None) | Self::Workspace(WorkspaceAnalysis::Symbols)
            );
        }
        matches!(self, Self::Diagnostics(_))
            || analysis.supports_navigation()
            || matches!(self, Self::Publication(path) if analysis.publication.as_ref().is_some_and(|snapshot| snapshot.focus == path))
                && !analysis.diagnostics_only
    }
}

impl Session {
    #[cfg(test)]
    pub(crate) fn retained_compilation_entries(&self) -> usize {
        self.drivers.borrow().len()
    }

    pub(crate) fn retain_workspace_frontend_facts(
        &mut self,
        retained_entry_capacity: usize,
        snapshots: impl IntoIterator<Item = SourceFrontendSnapshot>,
    ) {
        if let Some(incoming) = SourceFrontendSnapshot::combine_shared(snapshots) {
            match &mut self.frontend_snapshot {
                Some(current) => current.merge(incoming),
                None => self.frontend_snapshot = Some(incoming),
            }
        }
        self.workspace_entry_capacity =
            retained_entry_capacity.max(MIN_RETAINED_COMPILATION_ENTRIES);
        self.drivers
            .get_mut()
            .truncate(self.workspace_entry_capacity);
    }

    pub(crate) fn release_workspace_compilation_state(&mut self) {
        self.drivers.get_mut().clear();
        self.frontend_snapshot = None;
    }

    pub(crate) fn restore_editor_documents(&mut self, documents: &Documents) -> Result<(), String> {
        self.install_documents(documents)?;
        self.workspace_entry_capacity = documents.len().max(MIN_RETAINED_COMPILATION_ENTRIES);
        self.drivers
            .get_mut()
            .truncate(self.workspace_entry_capacity);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn has_cached_frontend_facts(&self) -> bool {
        self.frontend_snapshot.is_some()
    }

    pub(crate) fn new(toolchain: Arc<ToolchainLayout>) -> Self {
        Self {
            drivers: RefCell::default(),
            frontend_snapshot: None,
            toolchain,
            overlays: BTreeMap::new(),
            source_revision: 0,
            workspace_entry_capacity: MIN_RETAINED_COMPILATION_ENTRIES,
            configuration_changed: false,
            member_probe: None,
            projects: Projects::default(),
            workspace_index: None,
            changed_disk_sources: BTreeSet::new(),
            uri_paths: UriPathMapper::default(),
        }
    }

    pub(crate) fn isolated(&self) -> Self {
        let drivers = self.drivers.borrow();
        let frontend_snapshot = combined_frontend_snapshot(
            drivers
                .iter()
                .filter_map(CompilationEntry::frontend_snapshot)
                .chain(self.frontend_snapshot.clone()),
        );
        Self {
            frontend_snapshot,
            ..Self::new(self.toolchain.clone())
        }
    }

    #[cfg(test)]
    pub(crate) fn analyze(
        &mut self,
        documents: &Documents,
        entry: &Path,
    ) -> Result<Arc<Analysis>, String> {
        self.analyze_with_cancel(documents, entry, None)
    }

    pub(crate) fn analyze_with_cancel(
        &mut self,
        documents: &Documents,
        entry: &Path,
        cancel: Option<&Cancellation>,
    ) -> Result<Arc<Analysis>, String> {
        self.analyze_mode(documents, entry, cancel, AnalysisMode::Full, None)
    }

    #[cfg(test)]
    fn analyze_editor_snapshot(
        &mut self,
        documents: &Documents,
        entry: &Path,
        cancel: &Cancellation,
        previous: Option<(u64, &Arc<Analysis>)>,
    ) -> Result<Arc<Analysis>, String> {
        self.analyze_mode(documents, entry, Some(cancel), AnalysisMode::Full, previous)
    }

    #[cfg(test)]
    fn analyze_publication(
        &mut self,
        documents: &Documents,
        entry: &Path,
        cancel: &Cancellation,
        previous: Option<(u64, &Arc<Analysis>)>,
    ) -> Result<Arc<Analysis>, String> {
        self.analyze_mode(
            documents,
            entry,
            Some(cancel),
            AnalysisMode::Publication(&normalized(entry)),
            previous,
        )
    }

    pub(crate) fn source_revision(&self) -> u64 {
        self.source_revision
    }

    pub(crate) fn uri_for_path(&self, path: &Path) -> Option<Uri> {
        self.uri_paths.uri(path)
    }

    pub(crate) fn set_uri_paths(&mut self, documents: &Documents) {
        self.uri_paths = UriPathMapper::from_documents(documents);
    }

    pub(crate) fn uri_path_mapper(&self) -> UriPathMapper {
        self.uri_paths.clone()
    }

    pub(crate) fn project_editor(
        &mut self,
        entry: &Path,
        cancel: &Cancellation,
        projection: EditorProjection,
        previous: Option<(u64, &Arc<Analysis>)>,
        observe: impl FnMut(&Result<Arc<Analysis>, String>),
    ) -> Result<Arc<Analysis>, String> {
        let path = normalized(entry);
        let mode = match projection {
            EditorProjection::Diagnostics => AnalysisMode::Diagnostics(&path),
            EditorProjection::Document => AnalysisMode::Publication(&path),
            EditorProjection::Full => AnalysisMode::Full,
        };
        self.analyze_installed(entry, Some(cancel), mode, previous, observe)
    }

    pub(crate) fn project_callable_declaration(
        &mut self,
        path: &Path,
        name: Span,
        cancel: &Cancellation,
        previous: Option<(u64, &Arc<Analysis>)>,
    ) -> Option<Arc<Analysis>> {
        let focus = normalized(path);
        let mut attempts = 0;
        let analysis = self
            .analyze_installed(
                path,
                Some(cancel),
                AnalysisMode::Declarations(Some(&focus)),
                previous,
                |_| attempts += 1,
            )
            .ok()?;
        // Full analysis can discover the file through a provider in an
        // earlier entry that declaration inspection could not reach.
        if attempts != 1 {
            return None;
        }
        let file = analysis.files.get(&focus)?;
        let (symbol, _) = analysis.rename_symbol_at(file, name.start)?;
        let Symbol::Global(id) = symbol else {
            return None;
        };
        let (source, declaration) = analysis.definitions.get(&symbol)?;
        let definition = analysis.defs.get(&id.module_id)?.defs.get(id.def_id)?;
        (source == &focus
            && *declaration == name
            && matches!(definition.kind, DefKind::Function | DefKind::Method))
        .then_some(analysis)
    }

    #[cfg(test)]
    pub(crate) fn complete_names(
        &mut self,
        documents: &Documents,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Result<Option<Vec<Candidate>>, String> {
        self.install_analysis_sources(documents, Some(cancel))?;
        self.complete_installed_names(path, position, cancel)
    }

    pub(crate) fn complete_installed_names(
        &mut self,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Result<Option<Vec<Candidate>>, String> {
        let analysis = self.analyze_installed(
            path,
            Some(cancel),
            AnalysisMode::Declarations(None),
            None,
            |_| {},
        )?;
        nia_query::with_cancellation(Some(cancel.token()), || {
            let items = analysis.complete(path, position);
            if items.as_ref().is_some_and(Vec::is_empty)
                && (analysis.may_complete_import(path, position, cancel)
                    || analysis.file(path).is_some_and(|file| {
                        file.lines
                            .offset(&file.text, position)
                            .and_then(|cursor| {
                                crate::editing::incomplete_qualified_name(file, cursor)
                            })
                            .is_some()
                    }))
            {
                return Ok(None);
            }
            Ok(items)
        })
        .map_err(|error| error.to_string())
    }

    pub(crate) fn complete_members(
        &mut self,
        documents: &Documents,
        path: &Path,
        member: &MemberCompletion,
        known: Option<&Analysis>,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let document = &documents.get(path)?.document;
        let known = known.filter(|analysis| {
            analysis
                .file(path)
                .is_some_and(|file| file.text == document.text)
        });
        let fields = known.and_then(|analysis| {
            let file = analysis.file(path)?;
            member
                .receiver(file)
                .and_then(|receiver| analysis.receiver_type(file, receiver))
                .map(|ty| analysis.receiver_fields(ty))
        });
        let prefix = member.prefix(&document.text);
        let mut overlay = documents.clone();
        if fields.is_none() && !member.replacement().is_empty() {
            // Check the same incomplete member as the user narrows the prefix.
            overlay.get_mut(path)?.document =
                Document::new(document.version, member.without_member_name(&document.text));
        }
        let previous = self.member_probe.take();
        let previous_analysis = previous
            .as_ref()
            .map(|probe| (probe.source_revision, &probe.analysis));
        self.install_analysis_sources(&overlay, Some(cancel)).ok()?;
        let focus = normalized(path);
        let mode = AnalysisMode::Declarations(Some(&focus));
        let analysis = if let Some(known) = known {
            EditorCompilation {
                inputs: EditorCompilationInputs {
                    toolchain: &self.toolchain,
                    drivers: &self.drivers,
                    overlays: &self.overlays,
                    frontend_snapshot: self.frontend_snapshot.as_ref(),
                    retained_entry_capacity: self.workspace_entry_capacity,
                    uri_paths: &self.uri_paths,
                },
                source_revision: self.source_revision,
            }
            .analyze(
                known.request.clone(),
                known.configuration_warning.as_deref(),
                Some(cancel),
                mode,
                previous_analysis,
            )
        } else {
            self.analyze_installed(path, Some(cancel), mode, previous_analysis, |_| {})
        };
        let Some((analysis, file)) = analysis
            .as_ref()
            .ok()
            .and_then(|analysis| Some((analysis, analysis.file(path)?)))
        else {
            return Some(member.items(&document.text, &document.lines, fields?));
        };
        if let Some(span) = member.omitted(file) {
            let candidates = analysis.omitted_members(file, span, prefix, cancel)?;
            return Some(member.items(&document.text, &document.lines, candidates));
        }
        let candidates = member
            .receiver(file)
            .and_then(|receiver| {
                self.receiver_candidates(analysis, file, receiver, prefix, previous, cancel)
            })
            .or(fields)?;
        let items = member.items(&document.text, &document.lines, candidates);
        (!items.is_empty()).then_some(items)
    }

    pub(crate) fn signature_help_at_call(
        &mut self,
        documents: &Documents,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Option<lsp_types::SignatureHelp> {
        self.install_analysis_sources(documents, Some(cancel))
            .ok()?;
        let focus = normalized(path);
        self.analyze_installed(
            path,
            Some(cancel),
            AnalysisMode::Declarations(Some(&focus)),
            None,
            |_| {},
        )
        .ok()?
        .signature_help_at_call(path, position, cancel)
    }

    pub(crate) fn method_definition(
        &mut self,
        documents: &Documents,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Option<(Location, Arc<str>)> {
        let document = &documents.get(path)?.document;
        let offset = document.lines.offset(&document.text, position)?;
        let call = crate::editing::method_call_at(document.syntax()?.tree.green_root(), offset)?;
        let focus = normalized(path);
        let analysis = self
            .analyze_installed(
                path,
                Some(cancel),
                AnalysisMode::Declarations(Some(&focus)),
                None,
                |_| {},
            )
            .ok()?;
        let file = analysis.file(path)?;
        let resolved = analysis
            .db
            .source_resolved_call(file.module, call, Some(cancel.token()))
            .ok()??;
        let target = source_callee(&resolved)?;
        let graph = analysis.db.module_graph().ok()?;
        let node = graph.get(target.module_id)?;
        let defs = analysis.db.source_definitions(target.module_id).ok()?;
        let def = defs.defs.get(target.def_id)?;
        let source = DeclarationSource::load(
            &analysis.loader,
            analysis.loader.sources().source_for_id(node.source_id)?,
        )?;
        let span = declaration_name_in_tree(source.syntax.tree.green_root(), def.span, def.name)?;
        let range = Lines::new(&source.text).range(&source.text, span);
        Some((
            Location::new(self.uri_paths.uri(Path::new(node.path.as_str()))?, range),
            source.text,
        ))
    }

    fn receiver_candidates(
        &mut self,
        analysis: &Arc<Analysis>,
        file: &File,
        receiver: Span,
        prefix: &str,
        previous: Option<MemberProbe>,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let previous = previous.filter(|probe| Arc::ptr_eq(&probe.analysis, analysis));
        if let Some(probe) = previous
            && probe.receiver == (file.module, receiver)
            && prefix.starts_with(&probe.prefix)
            && analysis
                .db
                .module_graph()
                .is_ok_and(|graph| graph.ptr_eq(&probe.graph))
        {
            let items = probe.candidates.clone();
            self.member_probe = Some(probe);
            return Some(items);
        }

        let candidates = nia_timing::time_stage(
            crate::timing_mode(),
            nia_timing::TimingLevel::Summary,
            "lsp.member_receiver_check",
            || analysis.receiver_members(file, receiver, prefix, cancel),
        )?;
        if cancel.check().is_ok()
            && let Ok(graph) = analysis.db.module_graph()
        {
            self.member_probe = Some(MemberProbe {
                source_revision: self.source_revision,
                receiver: (file.module, receiver),
                analysis: Arc::clone(analysis),
                prefix: prefix.to_owned(),
                graph,
                candidates: candidates.clone(),
            });
        }
        Some(candidates)
    }

    fn analyze_mode(
        &mut self,
        documents: &Documents,
        entry: &Path,
        cancel: Option<&Cancellation>,
        mode: AnalysisMode<'_>,
        previous: Option<(u64, &Arc<Analysis>)>,
    ) -> Result<Arc<Analysis>, String> {
        self.install_analysis_sources(documents, cancel)?;
        self.analyze_installed(entry, cancel, mode, previous, |_| {})
    }

    pub(crate) fn install_analysis_sources(
        &mut self,
        documents: &Documents,
        cancel: Option<&Cancellation>,
    ) -> Result<(), String> {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        nia_timing::time_stage(
            crate::timing_mode(),
            nia_timing::TimingLevel::Summary,
            "lsp.install_sources",
            || self.install_documents(documents),
        )
    }

    fn analyze_installed(
        &mut self,
        entry: &Path,
        cancel: Option<&Cancellation>,
        mode: AnalysisMode<'_>,
        mut previous: Option<(u64, &Arc<Analysis>)>,
        mut observe: impl FnMut(&Result<Arc<Analysis>, String>),
    ) -> Result<Arc<Analysis>, String> {
        let compilation = EditorCompilation {
            inputs: EditorCompilationInputs {
                toolchain: &self.toolchain,
                drivers: &self.drivers,
                overlays: &self.overlays,
                frontend_snapshot: self.frontend_snapshot.as_ref(),
                retained_entry_capacity: self.workspace_entry_capacity,
                uri_paths: &self.uri_paths,
            },
            source_revision: self.source_revision,
        };
        let mut analyze = |request, warning: Option<&str>| {
            let result = compilation.analyze(request, warning, cancel, mode, previous.take());
            observe(&result);
            result
        };
        let Some(package) = self.projects.package(entry)? else {
            for root in self.projects.standalone_candidates(
                entry,
                self.overlays.keys(),
                |path| self.overlays.get(path),
                cancel,
            )? {
                if let Ok(analysis) =
                    analyze(EditorRequest::standalone(&root, &self.toolchain), None)
                    && analysis.source_text(entry).is_some()
                {
                    return Ok(analysis);
                }
                if let Some(cancel) = cancel {
                    cancel.check()?;
                }
            }
            return analyze(EditorRequest::standalone(entry, &self.toolchain), None);
        };
        let entry_path = normalized(entry);
        let (mut configured, configuration_warning) = match package
            .configured_requests(&self.toolchain)
        {
            Ok(configured) => (configured, None),
            Err(error) => (
                Vec::new(),
                Some(package.configuration_message().unwrap_or_else(|| {
                    format!("Configured build plan could not be applied. Using manifest entries. {error}")
                })),
            ),
        };
        configured.sort_by_key(|request| request.check.entry_path.as_str() != entry_path);
        let mut failure = None;
        for request in configured {
            match analyze(request, None) {
                Ok(analysis) if analysis.source_text(entry).is_some() => return Ok(analysis),
                Ok(_) => {}
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(error) = failure.take() {
            return Err(error);
        }
        for (path, context) in package.candidate_entries(entry) {
            let analysis = package
                .editor_request(&path, context, &self.toolchain)
                .and_then(|request| analyze(request, configuration_warning.as_deref()));
            match analysis {
                Ok(analysis) if analysis.source_text(entry).is_some() => return Ok(analysis),
                Ok(_) => {}
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let request =
            package.editor_request(entry, package.fallback_context(entry), &self.toolchain)?;
        analyze(request, configuration_warning.as_deref())
    }

    pub(crate) fn refresh_embedded_inputs(&mut self) {
        let drivers = self.drivers.get_mut();
        let changed =
            changed_embedded_paths(drivers.iter().flat_map(|entry| &entry.embedded_inputs));
        if changed.is_empty() {
            return;
        }
        drivers.retain(|entry| {
            !entry
                .embedded_inputs
                .iter()
                .any(|resource| changed.contains(&embedded_path(resource)))
        });
        if self.workspace_index.is_some() {
            self.changed_disk_sources.extend(changed);
        }
        self.source_revision += 1;
        self.member_probe = None;
    }

    pub(crate) fn install_documents(&mut self, documents: &Documents) -> Result<(), String> {
        self.uri_paths = UriPathMapper::from_documents(documents);
        self.refresh_embedded_inputs();
        self.drivers.get_mut().truncate(
            documents
                .len()
                .max(self.workspace_entry_capacity)
                .max(MIN_RETAINED_COMPILATION_ENTRIES),
        );
        let closed: Vec<_> = self
            .overlays
            .keys()
            .filter(|path| !documents.contains_key(*path))
            .cloned()
            .collect();
        for path in closed {
            let Ok(text) = nia_source::read_source_text(&path) else {
                // Reload when a closed path has no readable disk snapshot.
                self.drivers.get_mut().clear();
                self.overlays.clear();
                self.source_revision += 1;
                break;
            };
            // An inactive entry can still hold an older version of this
            // buffer, even if its latest editor text was saved to disk.
            self.replace_source(&path, text.into(), true)?;
            self.overlays.remove(&path);
        }
        for (path, open) in documents {
            let text = &open.document.text;
            let identical_replacement = self
                .overlays
                .get(path)
                .is_some_and(|old| old == text && !Arc::ptr_eq(old, text));
            if self
                .overlays
                .get(path)
                .is_some_and(|old| Arc::ptr_eq(old, text) || old == text)
            {
                continue;
            }
            self.replace_source(path, text.clone(), false)?;
            if identical_replacement {
                // Replaying an identical full-document update changes no
                // source text, but it still invalidates editor navigation
                // projections. A later request must rebuild its index.
                self.source_revision += 1;
                self.member_probe = None;
            }
            self.overlays.insert(path.clone(), text.clone());
        }
        Ok(())
    }

    fn replace_source(&mut self, path: &Path, text: Arc<str>, closing: bool) -> Result<(), String> {
        let drivers = self.drivers.get_mut();
        let mut changed = false;
        for (index, entry) in drivers.iter_mut().enumerate() {
            if index != 0 && !closing {
                entry.overlays_current = false;
                changed = true;
                continue;
            }
            match set_source(&entry.driver, path, text.clone()) {
                Ok(updated) => changed |= updated,
                Err(error) => {
                    drivers.clear();
                    self.source_revision += 1;
                    return Err(error);
                }
            }
        }
        self.source_revision += u64::from(changed);
        Ok(())
    }

    pub(crate) fn analyze_request(
        &self,
        request: EditorRequest,
        cancel: &Cancellation,
    ) -> Result<Analysis, String> {
        analyze_editor_request(
            EditorCompilationInputs {
                toolchain: &self.toolchain,
                drivers: &self.drivers,
                overlays: &self.overlays,
                frontend_snapshot: self.frontend_snapshot.as_ref(),
                retained_entry_capacity: self.workspace_entry_capacity,
                uri_paths: &self.uri_paths,
            },
            request,
            Some(cancel),
            AnalysisMode::Workspace(WorkspaceAnalysis::Index),
        )
    }

    pub(crate) fn analyze_workspace_entries<T: Send>(
        &self,
        requests: Vec<EditorRequest>,
        cancel: &Cancellation,
        product: WorkspaceAnalysis,
        project: impl Fn(EditorRequest, Result<Analysis, String>) -> T + Sync,
    ) -> Vec<T> {
        let mode = AnalysisMode::Workspace(product);
        if requests.len() <= 1 {
            return requests
                .into_iter()
                .map(|request| {
                    let analysis = analyze_editor_request(
                        EditorCompilationInputs {
                            toolchain: &self.toolchain,
                            drivers: &self.drivers,
                            overlays: &self.overlays,
                            frontend_snapshot: self.frontend_snapshot.as_ref(),
                            retained_entry_capacity: self.workspace_entry_capacity,
                            uri_paths: &self.uri_paths,
                        },
                        request.clone(),
                        Some(cancel),
                        mode,
                    );
                    project(request, analysis)
                })
                .collect();
        }
        let mut requests = requests;
        let mut seeded_result = None;
        let capacity = self
            .overlays
            .len()
            .max(self.workspace_entry_capacity)
            .max(if product == WorkspaceAnalysis::Symbols {
                0
            } else {
                requests.len()
            })
            .max(MIN_RETAINED_COMPILATION_ENTRIES);
        let needs_snapshot = requests.iter().any(|request| {
            !self
                .drivers
                .borrow()
                .iter()
                .any(|entry| entry.request == *request)
        });
        let mut snapshot = needs_snapshot
            .then(|| {
                combined_frontend_snapshot(
                    self.drivers
                        .borrow()
                        .iter()
                        .filter_map(CompilationEntry::frontend_snapshot)
                        .chain(self.frontend_snapshot.clone()),
                )
            })
            .flatten();
        if needs_snapshot && snapshot.is_none() {
            let request = requests.remove(0);
            let analysis = analyze_editor_request(
                EditorCompilationInputs {
                    toolchain: &self.toolchain,
                    drivers: &self.drivers,
                    overlays: &self.overlays,
                    frontend_snapshot: self.frontend_snapshot.as_ref(),
                    retained_entry_capacity: capacity,
                    uri_paths: &self.uri_paths,
                },
                request.clone(),
                Some(cancel),
                mode,
            );
            seeded_result = Some(project(request, analysis));
            snapshot = combined_frontend_snapshot(
                self.drivers
                    .borrow()
                    .iter()
                    .filter_map(CompilationEntry::frontend_snapshot)
                    .chain(self.frontend_snapshot.clone()),
            );
        }
        let mut drivers = self.drivers.borrow_mut();
        let snapshot = snapshot.as_ref();
        let uri_paths = &self.uri_paths;
        let completed = std::thread::scope(|scope| {
            let mut tasks = Vec::new();
            for request in requests {
                let driver = drivers
                    .iter()
                    .position(|entry| entry.request == request)
                    .and_then(|index| drivers.remove(index));
                let task_drivers = driver.into_iter().collect::<VecDeque<_>>();
                let toolchain = &self.toolchain;
                let overlays = &self.overlays;
                let project = &project;
                tasks.push(scope.spawn(move || {
                    let task_drivers = RefCell::new(task_drivers);
                    let inputs = EditorCompilationInputs {
                        toolchain,
                        drivers: &task_drivers,
                        overlays,
                        frontend_snapshot: snapshot,
                        retained_entry_capacity: capacity,
                        uri_paths,
                    };
                    let result =
                        analyze_editor_request(inputs, request.clone(), Some(cancel), mode);
                    (project(request, result), task_drivers.into_inner())
                }));
            }
            tasks
                .into_iter()
                .map(|task| {
                    task.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect::<Vec<_>>()
        });
        seeded_result
            .into_iter()
            .chain(completed.into_iter().map(|(result, mut owned)| {
                if let Some(entry) = owned.pop_front() {
                    drivers.push_front(entry);
                    drivers.truncate(capacity);
                }
                result
            }))
            .collect()
    }

    fn analyze_snapshot(
        &mut self,
        documents: &Documents,
        request: &EditorRequest,
        cancel: &Cancellation,
        mode: AnalysisMode<'_>,
    ) -> Result<Analysis, String> {
        self.member_probe = None;
        self.install_documents(documents)?;
        analyze_editor_request(
            EditorCompilationInputs {
                toolchain: &self.toolchain,
                drivers: &self.drivers,
                overlays: &self.overlays,
                frontend_snapshot: self.frontend_snapshot.as_ref(),
                retained_entry_capacity: self.workspace_entry_capacity,
                uri_paths: &self.uri_paths,
            },
            request.clone(),
            Some(cancel),
            mode,
        )
    }

    pub(crate) fn reload(&mut self) {
        *self = Self {
            source_revision: self.source_revision + 1,
            ..Self::new(self.toolchain.clone())
        };
    }

    pub(crate) fn invalidate_workspace_configuration(&mut self) {
        self.reload();
        self.configuration_changed = true;
    }

    pub(crate) fn take_configuration_change(&mut self) -> bool {
        std::mem::take(&mut self.configuration_changed)
    }

    pub(crate) fn reload_changed_sources(&mut self, paths: &BTreeSet<PathBuf>) {
        self.projects = Projects::default();
        let changed: BTreeSet<_> = paths.iter().map(|path| normalized(path)).collect();
        if self.workspace_index.is_some() {
            self.changed_disk_sources.extend(changed.iter().cloned());
        }
        let mut updates = BTreeMap::new();
        for path in paths {
            if !self.overlays.contains_key(path) {
                updates.insert(
                    normalized(path),
                    nia_source::read_source_text(path)
                        .ok()
                        .map(Arc::<str>::from),
                );
            }
        }
        let mut invalidated = false;
        self.drivers.get_mut().retain(|entry| {
            // Embedded bytes come directly from disk, even when the editor
            // owns an overlay at the same path.
            if entry
                .embedded_inputs
                .iter()
                .any(|resource| changed.contains(&embedded_path(resource)))
            {
                invalidated = true;
                return false;
            }
            if updates.is_empty() {
                return true;
            }
            let Some(consulted) = &entry.consulted_sources else {
                invalidated = true;
                return false;
            };
            // Keep every installed logical identity for each physical path
            // in sync. Also revisit negative graph lookups after a file appears.
            let mut found = BTreeSet::new();
            for file in entry.driver.sources().source_files() {
                let Some(update) = updates.get(file.path.as_str()) else {
                    continue;
                };
                let Some(text) = update else {
                    invalidated = true;
                    return false;
                };
                found.insert(file.path.as_str().to_owned());
                if file.text != *text {
                    invalidated = true;
                    if entry
                        .driver
                        .set_source_path(file.path, text.clone())
                        .is_err()
                    {
                        return false;
                    }
                }
            }
            let missing = updates
                .keys()
                .any(|path| consulted.contains(path) && !found.contains(path));
            invalidated |= missing;
            !missing
        });
        if invalidated {
            self.member_probe = None;
            self.source_revision += 1;
        }
    }

    pub(crate) fn generated_location<T: AsRef<str>>(
        &mut self,
        source: impl FnOnce(&Path) -> Option<T>,
        documents: &Documents,
        location: Location,
    ) -> Location {
        let projected = (|| {
            let mut generated = path(&location.uri)?;
            if !nia_build::source_map::map_path(&generated).is_file() {
                return None;
            }
            let text = source(&generated)?;
            let text = text.as_ref();
            let lines = Lines::new(text);
            let start = lines.offset(text, location.range.start)?;
            let end = lines.offset(text, location.range.end)?;
            let mut span = Span::new(start, end);
            let mut stage_text: Option<Arc<str>> = None;
            let mut seen = BTreeSet::new();
            while seen.insert(normalized(&generated)) {
                let package = self.projects.package(&generated).ok()??;
                let current = stage_text.as_deref().unwrap_or(text);
                let origin = package.generated_origin(&generated, current, span, |path| {
                    if let Some(open) = documents.get(Path::new(&normalized(path))) {
                        Ok(open.document.text.clone())
                    } else {
                        nia_source::read_source_text(path).map(Arc::from)
                    }
                })?;
                if !Path::new(&normalized(&origin.path)).starts_with(package.output_root()) {
                    let range = Lines::new(&origin.text).range(&origin.text, origin.span);
                    return Some(Location::new(self.uri_paths.uri(&origin.path)?, range));
                }
                generated = PathBuf::from(normalized(&origin.path));
                stage_text = Some(origin.text);
                span = origin.span;
            }
            None
        })();
        projected.unwrap_or(location)
    }

    pub(crate) fn generated_workspace_locations(
        &mut self,
        index: &crate::workspace::WorkspaceIndex,
        documents: &Documents,
        mut locations: Vec<Location>,
        cancel: &Cancellation,
    ) -> Result<Vec<Location>, String> {
        let mut projected = false;
        for location in &mut locations {
            cancel.check()?;
            let Some(generated) = path(&location.uri).filter(|path| index.managed_source(path))
            else {
                continue;
            };
            let next = self.generated_location(
                |_| {
                    index
                        .files
                        .get(&normalized(&generated))
                        .map(|(_, source)| source.as_ref())
                },
                documents,
                location.clone(),
            );
            projected |= *location != next;
            *location = next;
        }
        if projected {
            let mut seen = BTreeSet::new();
            locations.retain(|location| {
                seen.insert((
                    location.uri.as_str().to_owned(),
                    location.range.start,
                    location.range.end,
                ))
            });
        }
        Ok(locations)
    }

    pub(crate) fn complete(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let items = self.complete_bound(analysis, documents, path, position, cancel)?;
        if !items.is_empty() {
            return Some(items);
        }
        let file = analysis.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        match MemberCompletion::at(&file.text, offset) {
            Some(member) if !member.prefix(&file.text).is_empty() => {
                self.complete_extension_imports(analysis, documents, path, &member, cancel)
            }
            Some(_) => Some(items),
            None => Some(
                self.complete_imports(analysis, documents, path, position, cancel)
                    .unwrap_or_default(),
            ),
        }
    }

    pub(crate) fn complete_bound(
        &mut self,
        analysis: &Analysis,
        documents: &Documents,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let file = analysis.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let Some(member) = MemberCompletion::at(&file.text, offset) else {
            let items = nia_query::with_cancellation(Some(cancel.token()), || {
                Ok(analysis.complete(path, position))
            })
            .ok()
            .flatten()?;
            let Some(name) = crate::editing::incomplete_qualified_name(file, offset)
                .filter(|_| items.is_empty())
            else {
                return Some(items);
            };
            // A trailing separator or keyword prefix can hide the package use
            // from the loader. Complete the token to expose its namespace.
            let mut overlay = documents.clone();
            let document = &mut overlay.get_mut(path)?.document;
            let mut text = file.text.to_string();
            text.insert_str(name.end, "__nia_lsp_name");
            *document = Document::new(document.version, text);
            let checked = self
                .analyze_snapshot(
                    &overlay,
                    &analysis.request,
                    cancel,
                    AnalysisMode::Declarations(None),
                )
                .ok()?;
            let mut items = checked.complete(path, position)?;
            let range = file.lines.range(&file.text, name);
            for item in &mut items {
                if let Some(lsp_types::CompletionTextEdit::Edit(edit)) = &mut item.text_edit {
                    edit.range = range;
                }
            }
            return Some(items);
        };
        Some(
            self.complete_members(documents, path, &member, Some(analysis), cancel)
                .unwrap_or_default(),
        )
    }
}

#[derive(Clone, Copy)]
struct EditorCompilationInputs<'a> {
    toolchain: &'a Arc<ToolchainLayout>,
    drivers: &'a RefCell<VecDeque<CompilationEntry>>,
    overlays: &'a BTreeMap<PathBuf, Arc<str>>,
    frontend_snapshot: Option<&'a SourceFrontendSnapshot>,
    retained_entry_capacity: usize,
    uri_paths: &'a UriPathMapper,
}

struct EditorCompilation<'a> {
    inputs: EditorCompilationInputs<'a>,
    source_revision: u64,
}

impl EditorCompilation<'_> {
    fn analyze(
        &self,
        request: EditorRequest,
        warning: Option<&str>,
        cancel: Option<&Cancellation>,
        mode: AnalysisMode<'_>,
        previous: Option<(u64, &Arc<Analysis>)>,
    ) -> Result<Arc<Analysis>, String> {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        // Reuse an unchanged source revision after the normal entry
        // selection reaches its exact compilation request. A different
        // request may update the DB.
        if let Some(previous) = previous
            .filter(|(revision, _)| *revision == self.source_revision)
            .map(|(_, analysis)| analysis)
            && previous.request == request
            && previous.configuration_warning.as_deref() == warning
        {
            if mode.can_reuse(previous) {
                if crate::timing_mode().enabled() {
                    nia_timing::emit_counter("lsp.editor_entries_reused", 1);
                }
                return Ok(Arc::clone(previous));
            }
            if matches!(mode, AnalysisMode::Full | AnalysisMode::Publication(_))
                && let Some(snapshot) = &previous.publication
                && self
                    .inputs
                    .drivers
                    .borrow()
                    .front()
                    .is_some_and(|entry| entry.request == request)
            {
                return previous
                    .project_snapshot(snapshot, mode, cancel)
                    .map(Arc::new);
            }
        }
        analyze_editor_request(self.inputs, request, cancel, mode).map(|mut analysis| {
            analysis.configuration_warning = warning.map(str::to_owned);
            Arc::new(analysis)
        })
    }
}

fn analyze_editor_request(
    inputs: EditorCompilationInputs<'_>,
    request: EditorRequest,
    cancel: Option<&Cancellation>,
    mode: AnalysisMode<'_>,
) -> Result<Analysis, String> {
    let EditorCompilationInputs {
        toolchain,
        drivers,
        overlays,
        frontend_snapshot,
        retained_entry_capacity,
        uri_paths,
    } = inputs;
    if let Some(cancel) = cancel {
        cancel.check()?;
    }
    let context = request.context;
    let runtime =
        nia_build::compiler_inputs::runtime_spec(context.runtime, toolchain, &context.target)
            .map_err(|error| error.to_string())?;
    let mut drivers = drivers.borrow_mut();
    let mut entry = if let Some(index) = drivers.iter().position(|entry| entry.request == request) {
        drivers.remove(index).expect("located compilation entry")
    } else {
        let config = DriverConfig::new(toolchain.clone())
            .with_artifact_target(context.target)
            .with_cpu(context.cpu);
        let snapshot = frontend_snapshot.cloned().or_else(|| {
            drivers
                .front()
                .and_then(CompilationEntry::frontend_snapshot)
        });
        let driver = Driver::with_config(config).with_source_frontend(snapshot.unwrap_or_default());
        drivers.truncate(
            overlays
                .len()
                .max(retained_entry_capacity)
                .max(MIN_RETAINED_COMPILATION_ENTRIES)
                .saturating_sub(1),
        );
        CompilationEntry {
            request: request.clone(),
            driver,
            overlays_current: false,
            consulted_sources: None,
            embedded_inputs: Default::default(),
        }
    };
    if !entry.overlays_current {
        for (path, text) in overlays {
            set_source(&entry.driver, path, text.clone())?;
        }
        entry.overlays_current = true;
    }
    drivers.push_front(entry);
    let entry = drivers.front_mut().expect("current compilation entry");
    let check = request
        .check
        .clone()
        .with_runtime(runtime)
        .with_profile(context.profile)
        .with_compilation_mode(match context.mode {
            nia_build_plan::CompilationMode::Normal => nia_target_config::CompilationMode::Normal,
            nia_build_plan::CompilationMode::Test => nia_target_config::CompilationMode::Test,
        });
    let result = analyze_request(&entry.driver, request, check, cancel, mode, uri_paths);
    entry.consulted_sources = result
        .as_ref()
        .ok()
        .map(|analysis| analysis.consulted_sources.clone());
    if let Ok(analysis) = &result {
        entry
            .embedded_inputs
            .clone_from(&analysis.embedded_resources);
    }
    result
}

fn set_source(driver: &Driver, path: &Path, text: Arc<str>) -> Result<bool, String> {
    let physical = normalized(path);
    let toolchain = &driver.config().toolchain;
    let mut paths = vec![SourcePath::new(physical.clone())];
    for package in [
        toolchain.std_package(),
        toolchain.freestanding_runtime_package(),
    ] {
        if let Ok(relative) = Path::new(&physical).strip_prefix(normalized(package.directory())) {
            paths.push(SourcePath::with_identity(
                physical.clone(),
                package.identity(&normalized(relative)),
            ));
        }
    }
    let mut changed = false;
    for path in paths {
        if driver
            .sources()
            .source_for_path(&path)
            .is_some_and(|source| source.path.as_str() == path.as_str() && source.text == text)
        {
            continue;
        }
        driver
            .set_source_path(path, text.clone())
            .map_err(|error| match error {
                nia_driver::DriverError::InternalDiagnostic(diagnostic) => diagnostic.summary,
                other => format!("{other:?}"),
            })?;
        changed = true;
    }
    Ok(changed)
}

fn analyze_request(
    driver: &Driver,
    request: EditorRequest,
    check: CheckRequest,
    cancel: Option<&Cancellation>,
    mode: AnalysisMode<'_>,
    uri_paths: &UriPathMapper,
) -> Result<Analysis, String> {
    let cancel = cancel.map(Cancellation::token);
    let check = check.with_timings(crate::timing_mode());
    let result = match mode {
        AnalysisMode::Full
        | AnalysisMode::Workspace(
            WorkspaceAnalysis::Index | WorkspaceAnalysis::RenameVerification,
        )
        | AnalysisMode::Publication(_)
        | AnalysisMode::Diagnostics(_) => {
            driver.analyze_for_editor(check, cancel, |db, program, loader| {
                Analysis::from_program(
                    loader,
                    db,
                    ProgramSources {
                        request,
                        graph: program.graph,
                        modules: program.modules,
                        diagnostics: program.diagnostics.into(),
                        consulted_sources: loader.consulted_sources()?,
                        mode,
                        uri_paths: uri_paths.clone(),
                    },
                    cancel,
                )
            })
        }
        AnalysisMode::Declarations(_) | AnalysisMode::Workspace(WorkspaceAnalysis::Symbols) => {
            driver.inspect_for_editor(check, cancel, |db, loader| {
                nia_timing::time_stage(
                    crate::timing_mode(),
                    nia_timing::TimingLevel::Summary,
                    "lsp.completion_declarations",
                    || {
                        nia_query::with_cancellation(cancel, || {
                            Analysis::from_program(
                                loader,
                                db,
                                ProgramSources {
                                    request,
                                    graph: loader.module_graph()?,
                                    modules: Vec::new(),
                                    diagnostics: Arc::default(),
                                    consulted_sources: loader.consulted_sources()?,
                                    mode: match mode {
                                        AnalysisMode::Workspace(WorkspaceAnalysis::Symbols) => {
                                            AnalysisMode::Declarations(None)
                                        }
                                        _ => mode,
                                    },
                                    uri_paths: uri_paths.clone(),
                                },
                                cancel,
                            )
                        })
                    },
                )
            })
        }
    };
    result.map_err(|error| error.to_string())
}

struct ProgramSources<'a> {
    request: EditorRequest,
    graph: ModuleGraphSnapshot,
    modules: Vec<Arc<CheckedModule>>,
    diagnostics: Arc<[ProgramDiagnostic]>,
    consulted_sources: Arc<BTreeSet<String>>,
    mode: AnalysisMode<'a>,
    uri_paths: UriPathMapper,
}

struct PublicationSnapshot {
    focus: String,
    modules: Vec<Arc<CheckedModule>>,
    foreign_sources: HashMap<ModuleId, OnceLock<DeclarationSource>>,
}

struct DeclarationSource {
    text: Arc<str>,
    syntax: Arc<nia_syntax::Parse>,
}

impl DeclarationSource {
    fn load(loader: &LoaderDatabase, source: nia_source::SourceFile) -> Option<Self> {
        Some(Self {
            syntax: loader.source_syntax(source.version()).ok()?,
            text: source.text,
        })
    }
}

struct HoverConstants {
    evaluated: Arc<ConstCheck>,
    rejected: Arc<nia_const_check::BodyCheckRejections>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Symbol {
    Global(GlobalDefId),
    Module(ModuleId),
    Local(ModuleId, LocalId),
    Generic(ModuleId, Span),
    ModuleAlias(ModuleId, Span),
    ItemAlias(ModuleId, Span),
}

struct Occurrence {
    span: Span,
    symbol: Symbol,
    declaration: bool,
}

pub(crate) struct File {
    module: ModuleId,
    pub(crate) uri: Uri,
    pub(crate) text: Arc<str>,
    pub(crate) lines: Lines,
    pub(crate) inactive: Option<Arc<[Span]>>,
    pub(crate) unchecked_bodies: Option<Arc<[Span]>>,
    occurrences: Vec<Occurrence>,
    locals: HashMap<LocalId, (Kind, bool)>,
    type_highlights: Resolved,
    expr_types: HashMap<Span, InternedTyId>,
    syntax: Arc<nia_syntax::Parse>,
    field_uses: OnceLock<Vec<(Span, GlobalDefId)>>,
    rename_aliases: HashMap<Span, Symbol>,
}

impl File {
    pub(crate) fn syntax(&self) -> &nia_syntax::Parse {
        &self.syntax
    }
}

pub(crate) struct Analysis {
    request: EditorRequest,
    uri_paths: UriPathMapper,
    publication: Option<PublicationSnapshot>,
    declaration_focus: Option<String>,
    declaration_only: bool,
    diagnostics_only: bool,
    pub(crate) files: BTreeMap<String, File>,
    pub(crate) definitions: HashMap<Symbol, (String, Span)>,
    hover_constants: HashMap<ModuleId, HoverConstants>,
    pub(crate) consulted_sources: Arc<BTreeSet<String>>,
    pub(crate) embedded_resources: std::collections::HashSet<nia_source::EmbeddedResource>,
    diagnostics: Arc<[ProgramDiagnostic]>,
    configuration_warning: Option<String>,
    trait_implementations: Vec<(GlobalDefId, String, Span)>,
    trait_members: HashMap<GlobalDefId, GlobalDefId>,
    calls: Vec<(GlobalDefId, GlobalDefId, Span)>,
    loader: LoaderDatabase,
    db: CompilerDatabase,
    graph: ModuleGraphSnapshot,
    defs: HashMap<ModuleId, Arc<DefCollection>>,
    types: Arc<TypeStore>,
}

fn nominal_fields(defs: &DefCollection, id: nia_ids::DefId) -> Option<&nia_defs::NameTable> {
    let scope = defs
        .scopes
        .struct_members
        .get(&id)
        .or_else(|| defs.scopes.union_members.get(&id))?;
    Some(&scope.fields)
}

fn completion_declaration(
    parse: &Arc<nia_syntax::Parse>,
    span: Span,
    kind: Option<CompletionItemKind>,
) -> Option<CompletionDeclaration> {
    if matches!(
        kind,
        Some(CompletionItemKind::FUNCTION | CompletionItemKind::METHOD)
    ) && let Some(callable) = CallableDeclaration::in_tree(&parse.tree, span)
    {
        return Some((
            callable.signature.to_owned(),
            callable.documentation_source(parse),
        ));
    }
    let (header, start) = crate::editing::declaration_header(&parse.tree, span)?;
    Some((header.to_owned(), DocumentationSource::new(parse, start)))
}

impl Analysis {
    pub(crate) fn is_field(&self, symbol: Symbol) -> bool {
        let Symbol::Global(id) = symbol else {
            return false;
        };
        self.defs
            .get(&id.module_id)
            .and_then(|defs| defs.defs.get(id.def_id))
            .is_some_and(|def| {
                matches!(
                    def.kind,
                    DefKind::StructField | DefKind::UnionField | DefKind::EnumVariantField
                )
            })
    }

    pub(crate) fn foreign_link_attribute(&self, symbol: Symbol) -> Option<(Span, &'static str)> {
        let Symbol::Global(id) = symbol else {
            return None;
        };
        let (source, name) = self.definitions.get(&symbol)?;
        let file = self.files.get(source)?;
        let def = self.defs.get(&id.module_id)?.defs.get(id.def_id)?;
        if !matches!(def.kind, DefKind::Function | DefKind::Global) {
            return None;
        }
        let item = file.syntax().tree.green_root().child_nodes().find(|node| {
            node.kind() == &SyntaxKind::Item
                && node.span().start <= name.start
                && name.end <= node.span().end
        })?;
        let decl = item.child_nodes().find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::FunctionDecl | SyntaxKind::BindingDecl
            )
        })?;
        item.token(&TokenKind::Extern)?;
        let attribute = if decl.child(&SyntaxKind::Block).is_some() {
            "exportName"
        } else {
            "linkName"
        };
        if item
            .child_nodes()
            .filter(|node| node.kind() == &SyntaxKind::Attribute)
            .any(|node| {
                node.token(&TokenKind::Ident)
                    .is_some_and(|token| token.text() == attribute)
            })
        {
            return None;
        }
        let span = item.token_span()?;
        Some((Span::new(span.start, span.start), attribute))
    }

    pub(crate) fn supports_navigation(&self) -> bool {
        self.publication.is_none() && self.declaration_focus.is_none() && !self.declaration_only
    }

    /// Whether this analysis carries the per-source index that navigation,
    /// highlighting, and completion requests on `path` read.
    ///
    /// A diagnostics-only analysis and a projection focused on another file
    /// both lack the checked files and definition tables for `path`, even
    /// though their program-wide diagnostics and snapshots stay usable.
    pub(crate) fn indexes_source(&self, path: &Path) -> bool {
        !self.diagnostics_only && self.files.contains_key(&normalized(path))
    }

    fn project_snapshot(
        &self,
        snapshot: &PublicationSnapshot,
        mode: AnalysisMode<'_>,
        cancel: Option<&Cancellation>,
    ) -> Result<Self, String> {
        let cancel = cancel.map(Cancellation::token);
        let mut analysis = nia_timing::time_stage(
            crate::timing_mode(),
            nia_timing::TimingLevel::Summary,
            "lsp.project_snapshot",
            || {
                nia_query::with_cancellation(cancel, || {
                    Self::from_program(
                        &self.loader,
                        &self.db,
                        ProgramSources {
                            request: self.request.clone(),
                            graph: self.graph.clone(),
                            modules: snapshot.modules.clone(),
                            diagnostics: self.diagnostics.clone(),
                            consulted_sources: self.consulted_sources.clone(),
                            mode,
                            uri_paths: self.uri_paths.clone(),
                        },
                        cancel,
                    )
                })
            },
        )
        .map_err(|error| error.to_string())?;
        analysis.configuration_warning = self.configuration_warning.clone();
        Ok(analysis)
    }

    fn from_program(
        loader: &LoaderDatabase,
        db: &CompilerDatabase,
        program: ProgramSources<'_>,
        cancel: Option<&nia_query::CancellationToken>,
    ) -> nia_query::QueryResult<Self> {
        let checkpoint = || cancel.map_or(Ok(()), nia_query::CancellationToken::check);
        let publication = match program.mode {
            AnalysisMode::Publication(focus) | AnalysisMode::Diagnostics(focus) => {
                Some(PublicationSnapshot {
                    focus: focus.to_owned(),
                    modules: program.modules.clone(),
                    foreign_sources: program
                        .graph
                        .modules()
                        .filter(|node| node.path.as_str() != focus)
                        .map(|node| (node.id, OnceLock::new()))
                        .collect(),
                })
            }
            _ => None,
        };
        let mut result = Self {
            request: program.request,
            uri_paths: program.uri_paths,
            publication,
            declaration_focus: match program.mode {
                AnalysisMode::Declarations(Some(path)) => Some(path.to_owned()),
                _ => None,
            },
            declaration_only: matches!(program.mode, AnalysisMode::Declarations(_)),
            diagnostics_only: matches!(program.mode, AnalysisMode::Diagnostics(_)),
            files: BTreeMap::new(),
            definitions: HashMap::new(),
            hover_constants: program
                .modules
                .iter()
                .filter(|module| !module.const_eval.values.is_empty())
                .map(|module| {
                    (
                        module.id,
                        HoverConstants {
                            evaluated: module.const_eval.clone(),
                            rejected: module.body_check_rejections.clone(),
                        },
                    )
                })
                .collect(),
            consulted_sources: program.consulted_sources,
            embedded_resources: program
                .modules
                .iter()
                .flat_map(|m| m.const_eval.embedded_resources.iter().cloned())
                .collect(),
            diagnostics: program.diagnostics,
            configuration_warning: None,
            trait_implementations: Vec::new(),
            trait_members: HashMap::new(),
            calls: Vec::new(),
            loader: loader.clone(),
            db: db.clone(),
            graph: program.graph.clone(),
            defs: program
                .modules
                .iter()
                .map(|module| (module.id, module.defs.clone()))
                .collect(),
            types: db.type_store(),
        };
        if result.diagnostics_only {
            return Ok(result);
        }
        let modules: HashMap<_, _> = program
            .modules
            .iter()
            .map(|module| (module.id, module))
            .collect();
        let mut import_scopes = HashMap::new();
        let mut trait_members = HashMap::new();
        let mut projections = Vec::new();
        for node in program.graph.modules() {
            checkpoint()?;
            let path = node.path.as_str();
            if matches!(program.mode, AnalysisMode::Declarations(Some(focus)) if path != focus) {
                continue;
            }
            let Some(file) = loader.sources().source_for_id(node.source_id) else {
                continue;
            };
            let Some(file_uri) = result.uri_paths.uri(Path::new(path)) else {
                continue;
            };
            let module = modules.get(&node.id).copied();
            let defs = match module {
                Some(module) => module.defs.clone(),
                None => db.source_definitions(node.id)?,
            };
            result.defs.insert(node.id, defs.clone());
            let foreign = matches!(program.mode, AnalysisMode::Publication(focus) if focus != path);
            if foreign
                && !defs.defs.iter().any(|(_, def)| {
                    def.kind == DefKind::Module && node.children.contains_key(&def.name)
                })
            {
                continue;
            }
            let syntax = loader.source_syntax(file.version())?;
            let (tokens, generic_parameters) = lexical_tokens(syntax.tree.green_root());
            let names: Vec<_> = tokens
                .iter()
                .filter(|token| {
                    matches!(
                        token.kind().token_kind(),
                        Some(TokenKind::Ident | TokenKind::SelfValue)
                    )
                })
                .map(|token| token.span())
                .collect();
            let tokens_in = |span: Span| {
                let start = names.partition_point(|name| name.start < span.start);
                let end = names
                    .partition_point(|name| name.end <= span.end)
                    .max(start);
                &names[start..end]
            };
            let name_matches = |span: &Span, name| {
                SymbolId::from_stable_hash(stable_hash(&file.text[span.start..span.end])) == name
            };
            let declaration_name = |span, name| {
                tokens_in(span)
                    .iter()
                    .copied()
                    .find(|span| name_matches(span, name))
            };
            if foreign {
                // Namespace highlighting uses the same declaration locations as navigation.
                for (_, def) in defs
                    .defs
                    .iter()
                    .filter(|(_, def)| def.kind == DefKind::Module)
                {
                    if let Some(&child) = node.children.get(&def.name)
                        && let Some(span) = declaration_name(def.span, def.name)
                    {
                        result
                            .definitions
                            .insert(Symbol::Module(child), (path.to_owned(), span));
                    }
                }
                continue;
            }
            let mut occurrences = Vec::new();
            let mut locals = HashMap::new();
            let mut type_highlights = Resolved::new();
            let mut expr_types = HashMap::new();
            let mut rename_aliases = HashMap::new();
            let index_implementations =
                result.supports_navigation() && file.text.contains("extend");
            let mut declare = |symbol, span| {
                result.definitions.insert(symbol, (path.to_owned(), span));
                occurrences.push(Occurrence {
                    span,
                    symbol,
                    declaration: true,
                });
            };
            for (id, def) in defs.defs.iter() {
                if let Some(span) = declaration_name(def.span, def.name) {
                    let symbol = if def.kind == DefKind::Module {
                        node.children.get(&def.name).copied().map(Symbol::Module)
                    } else {
                        None
                    }
                    .unwrap_or(Symbol::Global(GlobalDefId {
                        module_id: node.id,
                        def_id: id,
                    }));
                    declare(symbol, span);
                }
            }
            if let Some(module) = module {
                for span in generic_parameters {
                    declare(Symbol::Generic(module.id, span), span);
                }
                let local_types: HashMap<_, _> = module
                    .semantic_facts
                    .function_facts
                    .values()
                    .flat_map(|facts| facts.local_types.iter())
                    .map(|(&id, &ty)| (id, ty))
                    .collect();
                if index_implementations {
                    let implementations = db.source_trait_implementations(module)?;
                    result.trait_implementations.extend(
                        implementations
                            .traits
                            .into_iter()
                            .map(|(id, span)| (id, path.to_owned(), span)),
                    );
                    trait_members.extend(implementations.members.into_iter().map(
                        |(definition, member)| {
                            (
                                GlobalDefId {
                                    module_id: module.id,
                                    def_id: definition,
                                },
                                member,
                            )
                        },
                    ));
                }
                for (id, local) in module.local_resolution.locals.iter() {
                    use nia_local_resolve::LocalKind;
                    let kind = match local.kind {
                        LocalKind::Param => Kind::Parameter,
                        _ => Kind::Variable,
                    };
                    locals.insert(id, (kind, local.kind == LocalKind::ConstBinding));
                    let names = tokens_in(local.span);
                    let name = if let Some(name) = local.name.symbol() {
                        names.iter().find(|span| name_matches(span, name))
                    } else if local.name.is_self_value() {
                        names
                            .iter()
                            .find(|span| &file.text[span.start..span.end] == "self")
                    } else {
                        None
                    };
                    if let Some(&span) = name {
                        declare(Symbol::Local(module.id, id), span);
                        if let Some(&ty) = local_types.get(&id) {
                            expr_types.insert(span, module.type_normalization.normalize(ty));
                        }
                    }
                }
                let call_targets: HashMap<_, _> = module
                    .semantic_facts
                    .iter_node_resolved_calls()
                    .filter_map(|(key, call)| Some((key, source_callee(call)?)))
                    .collect();
                let function_calls = (program.mode
                    == AnalysisMode::Workspace(WorkspaceAnalysis::Index))
                .then(|| {
                    module
                        .semantic_facts
                        .function_facts
                        .iter()
                        .flat_map(|(&caller, facts)| {
                            facts
                                .node_resolved_calls
                                .iter()
                                .filter_map(move |(key, call)| {
                                    let callee = source_callee(call)?;
                                    Some((key, (caller, callee)))
                                })
                        })
                        .collect::<HashMap<_, _>>()
                });
                let mut node_types = HashMap::new();
                for (key, &ty) in module.semantic_facts.iter_node_expr_types() {
                    // Keep the first fact, as the semantic lookup checks the
                    // module before checking function-owned facts.
                    node_types.entry(key).or_insert(ty);
                }
                let mut calls = HashMap::new();
                let omitted: HashMap<_, _> =
                    module.semantic_facts.iter_node_omitted_variants().collect();
                for (span, key) in db.source_origins(module.id)?.entries() {
                    if let Some(&(caller, callee)) =
                        function_calls.as_ref().and_then(|calls| calls.get(&key))
                    {
                        result.calls.push((caller, callee, span));
                    }
                    if let Some(&ty) = node_types.get(&key)
                        && ty != result.types.error()
                    {
                        expr_types.insert(span, module.type_normalization.normalize(ty));
                    }
                    if let Some(ty) = module.type_lowering.ty_for_key(&key)
                        && let Some(TyKind::Projection {
                            trait_id: nia_ty::TraitId::Source(trait_id),
                            name,
                            ..
                        }) = result.types.get(ty)
                        && let Some(token) = type_name_span(&tokens, span)
                        && name_matches(&token, *name)
                    {
                        projections.push((
                            path.to_owned(),
                            token,
                            *trait_id,
                            *name,
                            DefKind::TraitAssociatedType,
                        ));
                    }
                    if let Some(projection) =
                        module.semantic_uses.node_associated_const_projection(&key)
                        && let nia_ty::TraitId::Source(trait_id) = projection.trait_id
                        && let Some(token) = type_name_span(&tokens, span)
                        && name_matches(&token, projection.name)
                    {
                        projections.push((
                            path.to_owned(),
                            token,
                            trait_id,
                            projection.name,
                            DefKind::Const,
                        ));
                    }
                    if let Some(resolution) = module.type_resolution.node_type_names.get(key.site())
                        && let Some(name) = type_name_span(&tokens, span)
                    {
                        let symbol = match resolution {
                            TypeNameResolution::Def(def_id) => Some(GlobalDefId {
                                module_id: module.id,
                                def_id: *def_id,
                            }),
                            TypeNameResolution::External(id) => Some(*id),
                            TypeNameResolution::GenericParam(declaration) => {
                                occurrences.push(Occurrence {
                                    span: name,
                                    symbol: Symbol::Generic(module.id, *declaration),
                                    declaration: false,
                                });
                                None
                            }
                            TypeNameResolution::BuiltinTrait(_) => {
                                type_highlights.insert(name, Class::builtin(Kind::Interface));
                                None
                            }
                            _ => None,
                        };
                        if let Some(id) = symbol {
                            occurrences.push(Occurrence {
                                span: name,
                                symbol: Symbol::Global(id),
                                declaration: false,
                            });
                        }
                    }
                    let target = match module.semantic_uses.node_value_use(&key) {
                        Some(SemanticValueUse::Local(id)) => tokens_in(span)
                            .last()
                            .map(|&name| (name, Symbol::Local(module.id, id))),
                        Some(SemanticValueUse::Global(id)) => tokens_in(span)
                            .last()
                            .map(|&name| (name, Symbol::Global(id))),
                        None if let Some(usage) =
                            module.type_resolution.node_const_generic_names.get(&key) =>
                        {
                            tokens_in(span)
                                .last()
                                .map(|&name| (name, Symbol::Generic(module.id, usage.declaration)))
                        }
                        None => omitted
                            .get(&key)
                            .and_then(|id| {
                                tokens_in(span)
                                    .last()
                                    .map(|&name| (name, Symbol::Global(**id)))
                            })
                            .or_else(|| {
                                module.semantic_uses.node_type_prefix(&key).and_then(|id| {
                                    Some((type_name_span(&tokens, span)?, Symbol::Global(id)))
                                })
                            }),
                    };
                    if let Some((span, symbol)) = target {
                        occurrences.push(Occurrence {
                            span,
                            symbol,
                            declaration: false,
                        });
                    }
                    if let Some(&id) = call_targets.get(&key) {
                        calls.insert(span, id);
                    }
                }
                if !calls.is_empty() {
                    let bound: BTreeSet<_> = occurrences
                        .iter()
                        .map(|occurrence| occurrence.span)
                        .collect();
                    index_calls(
                        syntax.tree.green_root(),
                        &mut calls,
                        &bound,
                        &mut occurrences,
                    );
                }
            }
            if !matches!(program.mode, AnalysisMode::Declarations(_))
                && tokens
                    .iter()
                    .any(|token| token.kind().token_kind() == Some(&TokenKind::Using))
            {
                let mut imports = ImportOccurrences {
                    graph: &program.graph,
                    module: node.id,
                    text: &file.text,
                    tokens: &tokens,
                    occurrences: &mut occurrences,
                    aliases: &mut rename_aliases,
                    bindings: HashMap::new(),
                };
                let scopes = db.source_import_scopes(node.id)?;
                imports.index(syntax.tree.green_root(), &defs, &scopes);
                for (span, symbol) in imports.bindings {
                    result.definitions.insert(symbol, (path.to_owned(), span));
                }
                import_scopes.insert(node.id, scopes);
            }
            occurrences.sort_by_key(|occurrence| (occurrence.span, !occurrence.declaration));
            // A capture token declares the closure-local binding and reads the
            // enclosing binding. Both names change together, even in nested closures.
            let mut capture_sources = HashMap::new();
            for group in occurrences.chunk_by(|left, right| left.span == right.span) {
                if let Some(declared) = group
                    .iter()
                    .find(|item| item.declaration && matches!(item.symbol, Symbol::Local(..)))
                    && let Some(source) = group.iter().find(|item| {
                        !item.declaration
                            && matches!(item.symbol, Symbol::Local(..))
                            && item.symbol != declared.symbol
                    })
                {
                    capture_sources.insert(
                        declared.symbol,
                        capture_sources
                            .get(&source.symbol)
                            .copied()
                            .unwrap_or(source.symbol),
                    );
                }
            }
            if !capture_sources.is_empty() {
                for item in &occurrences {
                    if let Some(&source) = capture_sources.get(&item.symbol) {
                        rename_aliases.insert(item.span, source);
                    }
                }
            }
            let (inactive, unchecked_bodies) = if let AnalysisMode::Workspace(product) =
                program.mode
            {
                let mut spans: Vec<_> =
                    db.source_inactive_spans(node.id)?.iter().copied().collect();
                spans.sort_unstable();
                let mut unchecked = Vec::new();
                if product == WorkspaceAnalysis::Index
                    && syntax.errors.is_empty()
                    && !node.module_path.is_program_tree()
                {
                    for occurrence in &occurrences {
                        if occurrence.declaration
                            && let Symbol::Global(id) = occurrence.symbol
                            && defs.defs.get(id.def_id).is_some_and(|definition| {
                                matches!(
                                    definition.kind,
                                    DefKind::Function | DefKind::Method | DefKind::TraitMethod
                                )
                            })
                            && module.is_none_or(|module| !module.checked_functions.contains(&id))
                            && let Some(callable) =
                                CallableDeclaration::in_tree(&syntax.tree, occurrence.span)
                            && let Some(body) = callable.runtime_body_span()
                        {
                            unchecked.push(body);
                        }
                    }
                }
                unchecked.sort_unstable();
                (
                    (!spans.is_empty()).then(|| Arc::from(spans)),
                    (!unchecked.is_empty()).then(|| Arc::from(unchecked)),
                )
            } else {
                (None, None)
            };
            result.files.insert(
                path.to_owned(),
                File {
                    module: node.id,
                    uri: file_uri,
                    lines: Lines::new(&file.text),
                    inactive,
                    unchecked_bodies,
                    text: file.text,
                    occurrences,
                    locals,
                    type_highlights,
                    expr_types,
                    syntax,
                    field_uses: OnceLock::new(),
                    rename_aliases,
                },
            );
        }
        if matches!(program.mode, AnalysisMode::Declarations(_)) {
            return Ok(result);
        }
        for (path, span, trait_id, name, kind) in projections {
            if let Some(id) = result.associated_member(trait_id, name, kind)
                && let Some(file) = result.files.get_mut(&path)
            {
                file.occurrences.push(Occurrence {
                    span,
                    symbol: Symbol::Global(id),
                    declaration: false,
                });
            }
        }
        checkpoint()?;
        result.index_named_associated_types(&checkpoint)?;
        result.index_namespaces(&import_scopes, &checkpoint)?;
        for file in result.files.values_mut() {
            checkpoint()?;
            file.occurrences
                .sort_by_key(|item| (item.span, !item.declaration));
            for occurrence in &file.occurrences {
                if let Symbol::Global(id) = occurrence.symbol
                    && let Some(&member) = trait_members.get(&id)
                {
                    file.rename_aliases
                        .insert(occurrence.span, Symbol::Global(member));
                }
            }
        }
        result.trait_members = trait_members;
        Ok(result)
    }

    fn symbol_at(&self, path: &Path, position: Position) -> Option<Symbol> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        self.symbol_at_cursor(file, offset)
            .map(|(symbol, _)| symbol)
    }

    // An editor caret can sit immediately after the last byte of a name.
    // Preserve exact offsets for callers that index a source token.
    fn symbol_at_cursor(&self, file: &File, offset: usize) -> Option<(Symbol, usize)> {
        self.symbol_at_offset(file, offset)
            .map(|symbol| (symbol, offset))
            .or_else(|| {
                let left = offset.checked_sub(1)?;
                self.symbol_at_offset(file, left)
                    .map(|symbol| (symbol, left))
            })
    }

    pub(crate) fn file(&self, path: &Path) -> Option<&File> {
        self.files.get(&normalized(path))
    }

    pub(crate) fn source_text(&self, path: &Path) -> Option<Arc<str>> {
        let path = normalized(path);
        if let Some(file) = self.files.get(&path) {
            return Some(file.text.clone());
        }
        self.publication.as_ref()?;
        let source = self
            .graph
            .modules()
            .filter(|node| node.path.as_str() == path)
            .last()?
            .source_id;
        Some(self.loader.sources().source_for_id(source)?.text)
    }

    pub(crate) fn disk_sources(&self) -> nia_source::SourceDatabase {
        self.loader.sources().clone()
    }

    pub(crate) fn rename_symbol_at(&self, file: &File, offset: usize) -> Option<(Symbol, Span)> {
        let (symbol, offset) = self.symbol_at_cursor(file, offset)?;
        let span = self
            .reference_spans(file, symbol, true)
            .into_iter()
            .find(|span| span.start <= offset && offset < span.end)?;
        Some((
            file.rename_aliases.get(&span).copied().unwrap_or(symbol),
            span,
        ))
    }

    pub(crate) fn rename_supported(&self, symbol: Symbol) -> bool {
        let module = match symbol {
            Symbol::Global(id) => id.module_id,
            Symbol::Module(module)
            | Symbol::Local(module, _)
            | Symbol::Generic(module, _)
            | Symbol::ModuleAlias(module, _)
            | Symbol::ItemAlias(module, _) => module,
        };
        if self.graph.get(module).is_some_and(|module| {
            module
                .path
                .identity_ref()
                .normalized_path()
                .starts_with("toolchain:/")
        }) {
            return false;
        }
        match symbol {
            Symbol::Local(..) | Symbol::Generic(..) => true,
            Symbol::Global(id) => self
                .defs
                .get(&id.module_id)
                .and_then(|defs| defs.defs.get(id.def_id))
                .is_some_and(|def| {
                    let Some((source, name)) = self.declaration_source(symbol) else {
                        return false;
                    };
                    !(def.kind == DefKind::Function
                        && matches!(&source[name.start..name.end], "main" | "build"))
                        && matches!(
                            def.kind,
                            DefKind::Function
                                | DefKind::Global
                                | DefKind::Const
                                | DefKind::Struct
                                | DefKind::Union
                                | DefKind::Enum
                                | DefKind::Trait
                                | DefKind::TypeAlias
                                | DefKind::StructField
                                | DefKind::UnionField
                                | DefKind::EnumVariant
                                | DefKind::EnumVariantField
                                | DefKind::Method
                                | DefKind::TraitMethod
                                | DefKind::TraitAssociatedType
                        )
                }),
            Symbol::Module(module) => self.graph.get(module).is_some_and(|node| {
                node.parent.is_some() && self.files.contains_key(node.path.as_str())
            }),
            Symbol::ModuleAlias(..) | Symbol::ItemAlias(..) => true,
        }
    }

    fn associated_member(
        &self,
        trait_id: GlobalDefId,
        name: SymbolId,
        kind: DefKind,
    ) -> Option<GlobalDefId> {
        let defs = self.defs.get(&trait_id.module_id)?;
        if defs.defs.get(trait_id.def_id)?.kind != DefKind::Trait {
            return None;
        }
        let members = defs.scopes.struct_members.get(&trait_id.def_id)?;
        let table = if kind == DefKind::Const {
            &members.values
        } else {
            &members.fields
        };
        Some(GlobalDefId {
            module_id: trait_id.module_id,
            def_id: table.get(&name)?,
        })
    }

    fn index_named_associated_types(
        &mut self,
        checkpoint: &impl Fn() -> nia_query::QueryResult<()>,
    ) -> nia_query::QueryResult<()> {
        let mut additions = Vec::new();
        for (source, file) in &self.files {
            checkpoint()?;
            if !file.text.contains('=') || !file.text.contains('[') {
                continue;
            }
            let mut indexed = Vec::new();
            self.named_associated_types(file, file.syntax().tree.green_root(), &mut indexed);
            additions.push((source.clone(), indexed));
        }
        for (source, indexed) in additions {
            let file = self.files.get_mut(&source).expect("indexed source");
            file.occurrences.extend(indexed);
        }
        Ok(())
    }

    fn named_associated_types(
        &self,
        file: &File,
        node: &GreenNode,
        occurrences: &mut Vec<Occurrence>,
    ) {
        if node.kind() == &SyntaxKind::PathSegment
            && let Some(arguments) = node.child(&SyntaxKind::TypeArgList)
            && let Some(owner) = node.token(&TokenKind::Ident)
        {
            for binding in arguments
                .child_nodes()
                .filter(|node| node.kind() == &SyntaxKind::AssocBindingArg)
            {
                let Some(key) = binding.child_nodes().find(|node| node.kind().is_type()) else {
                    continue;
                };
                if key.kind() != &SyntaxKind::PathType {
                    continue;
                }
                let Some(key) = key
                    .child(&SyntaxKind::PathSegment)
                    .and_then(|node| node.token(&TokenKind::Ident))
                else {
                    continue;
                };
                let name = SymbolId::from_stable_hash(stable_hash(key.text()));
                if let Some(target) = file.occurrences.iter().find_map(|occurrence| {
                    let Symbol::Global(trait_id) = occurrence.symbol else {
                        return None;
                    };
                    (occurrence.span == owner.span() && !occurrence.declaration)
                        .then(|| {
                            self.associated_member(trait_id, name, DefKind::TraitAssociatedType)
                        })
                        .flatten()
                }) {
                    occurrences.push(Occurrence {
                        span: key.span(),
                        symbol: Symbol::Global(target),
                        declaration: false,
                    });
                }
            }
        }
        for child in node.child_nodes() {
            self.named_associated_types(file, child, occurrences);
        }
    }

    pub(crate) fn rename_scope(&self, symbol: Symbol) -> Option<Span> {
        if self.rename_workspace_symbol(symbol) {
            return None;
        }
        let (source, span) = self.definitions.get(&symbol)?;
        let root = self.files.get(source)?.syntax().tree.green_root();
        let item = root.child_nodes().find(|node| {
            let item = node.span();
            item.start <= span.start && span.end <= item.end
        })?;
        if matches!(symbol, Symbol::Local(..) | Symbol::Generic(..)) {
            return Some(item.span());
        }
        let mut enclosing = item;
        let mut block = None;
        while let Some(child) = enclosing.child_nodes().find(|node| {
            let region = node.span();
            region.start <= span.start && span.end <= region.end
        }) {
            if child.kind() == &SyntaxKind::Block {
                block = Some(child.span());
            }
            enclosing = child;
        }
        block
    }

    pub(crate) fn rename_workspace_symbol(&self, symbol: Symbol) -> bool {
        match symbol {
            Symbol::Global(_) | Symbol::Module(_) => true,
            Symbol::Local(..) | Symbol::Generic(..) => false,
            Symbol::ModuleAlias(module, span) | Symbol::ItemAlias(module, span) => {
                self.defs.get(&module).is_some_and(|defs| {
                    defs.module_usings.iter().any(|directive| {
                        directive.visibility != nia_ids::Visibility::Private
                            && directive.span.start <= span.start
                            && span.end <= directive.span.end
                    })
                })
            }
        }
    }

    pub(crate) fn module_file(&self, symbol: Symbol) -> Option<&str> {
        let Symbol::Module(module) = symbol else {
            return None;
        };
        Some(self.graph.get(module)?.path.as_str())
    }

    pub(crate) fn destination_module(&self, symbol: Symbol, destination: &Path) -> Option<&str> {
        let Symbol::Module(module) = symbol else {
            return None;
        };
        let package = self.graph.current_package_root(module)?;
        self.destination_parent(destination, Some(package))
    }

    pub(crate) fn destination_parent(
        &self,
        destination: &Path,
        package: Option<ModuleId>,
    ) -> Option<&str> {
        let name = destination.file_stem()?.to_str()?;
        let mut parents = self.graph.modules().filter(|candidate| {
            package.is_none_or(|package| {
                self.graph.current_package_root(candidate.id) == Some(package)
            }) && Path::new(
                candidate
                    .path
                    .derived_child_file(name, candidate.parent.is_none())
                    .as_str(),
            ) == destination
        });
        let parent = parents.next()?;
        parents.next().is_none().then(|| parent.path.as_str())
    }

    pub(crate) fn module_source_path(&self, source: &str) -> Option<&SourcePath> {
        Some(&self.graph.get(self.files.get(source)?.module)?.path)
    }

    pub(crate) fn module_package_root_path(&self, source: &str) -> Option<&SourcePath> {
        let module = self.files.get(source)?.module;
        Some(
            &self
                .graph
                .get(self.graph.current_package_root(module)?)?
                .path,
        )
    }

    pub(crate) fn name_for_package_root(&self, source: &str, root: &SourcePath) -> Option<String> {
        if self.module_package_root_path(source)?.identity_ref() == root.identity_ref() {
            return Some("root".to_owned());
        }
        self.request
            .check
            .module_map
            .declared_aliases(self.module_source_path(source)?)
            .filter(|(_, _, path)| path.identity_ref() == root.identity_ref())
            .map(|(_, name, _)| name)
            .min_by_key(|name| (name.len(), *name))
            .map(str::to_owned)
    }

    pub(crate) fn module_root_name(&self, source: &str, module_source: &str) -> Option<String> {
        let module = self.files.get(module_source)?.module;
        let target_package = self.graph.current_package_root(module)?;
        let source_module = self.files.get(source)?.module;
        if self.graph.current_package_root(source_module)? == target_package {
            Some("root".to_owned())
        } else {
            self.graph
                .package_aliases(source_module)
                .filter(|(_, root)| *root == target_package)
                .filter_map(|(alias, _)| self.db.source_symbol_text(alias))
                .min_by(|left, right| (left.len(), left).cmp(&(right.len(), right)))
                .map(|alias| alias.to_string())
        }
    }

    pub(crate) fn rooted_module_path(&self, source: &str, module_source: &str) -> Option<String> {
        let root = self.module_root_name(source, module_source)?;
        Some(root + &self.module_path_suffix(module_source)?)
    }

    pub(crate) fn module_path_suffix(&self, source: &str) -> Option<String> {
        let target = self.graph.get(self.files.get(source)?.module)?;
        let mut path = String::new();
        for segment in &target.module_path.segments {
            path.push_str("::");
            path.push_str(&self.db.source_symbol_text(*segment)?);
        }
        Some(path)
    }

    pub(crate) fn module_declarations(&self) -> impl Iterator<Item = (&str, &str, Span)> {
        self.definitions
            .iter()
            .filter_map(|(&symbol, (source, span))| {
                Some((self.module_file(symbol)?, source.as_str(), *span))
            })
    }

    pub(crate) fn errors(&self) -> impl Iterator<Item = &nia_compiler_query::ProgramDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.is_error())
    }

    pub(crate) fn frontend_snapshot(&self) -> nia_query::QueryResult<SourceFrontendSnapshot> {
        self.loader.source_frontend_snapshot()
    }

    #[cfg(test)]
    pub(crate) fn first_error(&self) -> Option<&str> {
        self.errors()
            .next()
            .map(|item| item.diagnostic.summary.as_str())
    }

    pub(crate) fn rename_occurrences<'a>(
        &self,
        file: &'a File,
    ) -> impl Iterator<Item = (Span, Symbol, Option<Symbol>)> + 'a {
        file.occurrences
            .iter()
            .map(|item| {
                (
                    item.span,
                    item.symbol,
                    file.rename_aliases.get(&item.span).copied(),
                )
            })
            .chain(
                self.field_uses(file)
                    .iter()
                    .map(|&(span, field)| (span, Symbol::Global(field), None)),
            )
    }

    fn receiver_type(&self, file: &File, receiver: Span) -> Option<&TyKind> {
        self.dereferenced_type(*file.expr_types.get(&receiver)?)
    }

    fn dereferenced_type(&self, mut ty: InternedTyId) -> Option<&TyKind> {
        loop {
            match self.types.get(ty)? {
                TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. } => ty = *elem,
                kind => return Some(kind),
            }
        }
    }

    pub(crate) fn local_type_hint(&self, file: &File, declaration: Span) -> Option<String> {
        let ty = *file.expr_types.get(&declaration)?;
        self.type_hint(ty, 16)
    }

    fn type_hint(&self, ty: InternedTyId, depth: usize) -> Option<String> {
        let depth = depth.checked_sub(1)?;
        let render = |ty| self.type_hint(ty, depth);
        let list = |types: &[InternedTyId]| {
            types
                .iter()
                .map(|&ty| render(ty))
                .collect::<Option<Vec<_>>>()
                .map(|names| names.join(", "))
        };
        let mutability = |readonly| if readonly { "" } else { "mut " };
        Some(match self.types.get(ty)? {
            TyKind::Primitive(primitive) => primitive.name().to_owned(),
            TyKind::BuiltinType(builtin) => builtin.name().to_owned(),
            TyKind::SelfParam => "Self".to_owned(),
            TyKind::GenericParam(name) => self.db.source_symbol_text(*name)?.to_string(),
            TyKind::Tuple(types) if types.len() == 1 => format!("({},)", render(types[0])?),
            TyKind::Tuple(types) => format!("({})", list(types)?),
            TyKind::Optional { elem } => format!("?{}", render(*elem)?),
            TyKind::ErrorUnion { error, value } => {
                format!("{}!{}", render(*error)?, render(*value)?)
            }
            TyKind::Pointer { is_readonly, elem } => {
                format!("&{}{}", mutability(*is_readonly), render(*elem)?)
            }
            TyKind::VolatilePointer { is_readonly, elem } => {
                format!("^{}{}", mutability(*is_readonly), render(*elem)?)
            }
            TyKind::Slice { is_readonly, elem } => {
                format!("&{}[{}]", mutability(*is_readonly), render(*elem)?)
            }
            TyKind::SlicePointee { elem } => format!("[{}]", render(*elem)?),
            TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            } => {
                let mut arguments = list(params)?;
                if *is_variadic {
                    if !arguments.is_empty() {
                        arguments.push_str(", ");
                    }
                    arguments.push_str("...");
                }
                let prefix = match abi {
                    nia_ty::FunctionPointerAbi::Nia => "&fun",
                    nia_ty::FunctionPointerAbi::C => "&extern fun",
                };
                format!("{prefix}({arguments}) {}", render(*return_type)?)
            }
            TyKind::Callable {
                is_readonly,
                params,
                return_type,
            } => format!(
                "&{}Fun({}) {}",
                mutability(*is_readonly),
                list(params)?,
                render(*return_type)?,
            ),
            TyKind::CallablePointee {
                params,
                return_type,
            } => {
                format!("Fun({}) {}", list(params)?, render(*return_type)?)
            }
            TyKind::ClosureState {
                params,
                return_type,
                ..
            } => {
                format!("closure({}) {}", list(params)?, render(*return_type)?)
            }
            TyKind::Array { len, elem } => {
                let length = match len {
                    nia_ty::ArrayLenTy::ConstValue(length) => length.to_string(),
                    nia_ty::ArrayLenTy::GenericParam(name) => {
                        self.db.source_symbol_text(*name)?.to_string()
                    }
                    _ => return None,
                };
                format!("[{}; {length}]", render(*elem)?)
            }
            TyKind::Nominal {
                def_id,
                args,
                const_args,
            } => {
                let def = self.defs.get(&def_id.module_id)?.defs.get(def_id.def_id)?;
                let name = self.db.source_symbol_text(def.name)?;
                if args.is_empty() && const_args.is_empty() {
                    name.to_string()
                } else {
                    let mut const_parameters = def.const_generic_names().peekable();
                    let mut types = args.iter().copied();
                    let mut values = const_args.iter();
                    let mut arguments = Vec::with_capacity(def.generics.len());
                    for parameter in &def.generics {
                        let argument = if const_parameters.next_if_eq(parameter).is_some() {
                            use nia_ty::ConstGenericValue;
                            match &values.next()?.value {
                                ConstGenericValue::GenericParam(name) => {
                                    self.db.source_symbol_text(*name)?.to_string()
                                }
                                ConstGenericValue::Int(value) => value.to_string(),
                                ConstGenericValue::Bool(value) => value.to_string(),
                                ConstGenericValue::Char(value) => format!("{value:?}"),
                                _ => return None,
                            }
                        } else {
                            render(types.next()?)?
                        };
                        arguments.push(argument);
                    }
                    if types.next().is_some() || values.next().is_some() {
                        return None;
                    }
                    format!("{name}[{}]", arguments.join(", "))
                }
            }
            _ => return None,
        })
    }

    fn nominal_fields(&self, id: GlobalDefId) -> Option<&nia_defs::NameTable> {
        nominal_fields(self.defs.get(&id.module_id)?, id.def_id)
    }

    fn omitted_members(
        &self,
        file: &File,
        member: Span,
        prefix: &str,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let checked = self
            .db
            .source_receiver_members(
                file.module,
                member,
                nia_compiler_query::SourceReceiverLookup::Omitted(prefix),
                Some(cancel.token()),
            )
            .ok()??;
        if let Some(TyKind::Nominal { def_id: owner, .. }) = self.types.get(checked.ty)
            && let Some(defs) = self.member_definitions(owner.module_id)
            && let Some(scope) = defs.scopes.enum_members.get(&owner.def_id)
        {
            return Some(
                scope
                    .variants
                    .entries()
                    .filter_map(|(&name, def_id)| {
                        let mut item = Candidate::from(lsp_types::CompletionItem {
                            label: self.db.source_symbol_text(name)?.to_string(),
                            kind: Some(CompletionItemKind::ENUM_MEMBER),
                            ..Default::default()
                        });
                        self.describe_completion(
                            Symbol::Global(GlobalDefId {
                                module_id: owner.module_id,
                                def_id,
                            }),
                            &mut item,
                        );
                        Some(item)
                    })
                    .collect(),
            );
        }
        Some(self.method_completion_items(checked.methods).collect())
    }

    fn receiver_members(
        &self,
        file: &File,
        receiver: Span,
        prefix: &str,
        cancel: &Cancellation,
    ) -> Option<Vec<Candidate>> {
        let checked = self
            .db
            .source_receiver_members(
                file.module,
                receiver,
                nia_compiler_query::SourceReceiverLookup::Completion(prefix),
                Some(cancel.token()),
            )
            .ok()??;
        let mut members = self.receiver_fields(self.dereferenced_type(checked.ty)?);
        members.extend(self.method_completion_items(checked.methods));
        Some(members)
    }

    fn method_completion_items(
        &self,
        methods: Vec<nia_compiler_query::SourceReceiverMethod>,
    ) -> impl Iterator<Item = Candidate> + '_ {
        methods.into_iter().filter_map(|method| {
            let label = self.db.source_symbol_text(method.name)?.to_string();
            let mut item = Candidate::from(lsp_types::CompletionItem {
                label,
                kind: Some(CompletionItemKind::METHOD),
                ..lsp_types::CompletionItem::default()
            });
            if let Some((source, span)) = method.declaration {
                self.with_source_callable(&source, span, |callable, syntax| {
                    if callable.name == item.label {
                        callable.describe_receiver_completion(&mut item, syntax);
                    }
                });
            }
            Some(item)
        })
    }

    pub(crate) fn with_receiver_method<T>(
        &self,
        file: &File,
        receiver: Span,
        name: &str,
        cancel: &Cancellation,
        use_method: impl FnOnce(crate::editing::CallableDeclaration<'_>) -> T,
    ) -> Option<T> {
        let names = [SymbolId::from_stable_hash(stable_hash(name))];
        let checked = self
            .db
            .source_receiver_members(
                file.module,
                receiver,
                nia_compiler_query::SourceReceiverLookup::Named(&names),
                Some(cancel.token()),
            )
            .ok()??;
        let (source, span) = checked.methods.into_iter().next()?.declaration?;
        self.with_source_callable(&source, span, |callable, _| use_method(callable))
    }

    fn with_source_callable<T>(
        &self,
        path: &SourcePath,
        span: Span,
        use_method: impl FnOnce(crate::editing::CallableDeclaration<'_>, &Arc<nia_syntax::Parse>) -> T,
    ) -> Option<T> {
        let source = self.loader.sources().source_for_path(path)?;
        let source = DeclarationSource::load(&self.loader, source)?;
        let callable = crate::editing::CallableDeclaration::in_tree(&source.syntax.tree, span)?;
        Some(use_method(callable, &source.syntax))
    }

    fn member_definitions(&self, module: ModuleId) -> Option<Arc<DefCollection>> {
        self.defs
            .get(&module)
            .cloned()
            .or_else(|| self.db.source_definitions(module).ok())
    }

    pub(crate) fn initializer_fields(&self, file: &File, literal: Span) -> Option<Vec<Candidate>> {
        let ty = file.expr_types.get(&literal).copied().or_else(|| {
            self.db
                .source_expression_type(file.module, literal)
                .ok()
                .flatten()
        })?;
        let TyKind::Nominal { def_id, .. } = self.types.get(ty)? else {
            return None;
        };
        self.named_field_items(*def_id)
    }

    fn named_field_items(&self, owner: GlobalDefId) -> Option<Vec<Candidate>> {
        let defs = self.member_definitions(owner.module_id)?;
        Some(
            nominal_fields(&defs, owner.def_id)?
                .entries()
                .filter_map(|(&name, field)| {
                    let mut item = Candidate::from(lsp_types::CompletionItem {
                        label: self.db.source_symbol_text(name)?.to_string(),
                        kind: Some(CompletionItemKind::FIELD),
                        ..Default::default()
                    });
                    self.describe_completion(
                        Symbol::Global(GlobalDefId {
                            module_id: owner.module_id,
                            def_id: field,
                        }),
                        &mut item,
                    );
                    Some(item)
                })
                .collect(),
        )
    }

    fn receiver_fields(&self, ty: &TyKind) -> Vec<Candidate> {
        match ty {
            TyKind::Nominal { def_id, .. } => self.named_field_items(*def_id).unwrap_or_default(),
            TyKind::Tuple(elems) => (0..elems.len())
                .map(|index| {
                    Candidate::from(lsp_types::CompletionItem {
                        label: index.to_string(),
                        kind: Some(CompletionItemKind::FIELD),
                        ..Default::default()
                    })
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn field_uses<'a>(&self, file: &'a File) -> &'a [(Span, GlobalDefId)] {
        file.field_uses.get_or_init(|| {
            let mut uses = Vec::new();
            if file.expr_types.is_empty() {
                return uses;
            }
            let root = file.syntax().tree.green_root();
            field_accesses(root, &mut |name, receiver| {
                // A dot may introduce a resolved method call instead of a field access.
                if file
                    .occurrences
                    .binary_search_by_key(&name, |item| item.span)
                    .is_ok()
                {
                    return;
                }
                let Some(TyKind::Nominal { def_id, .. }) = self.receiver_type(file, receiver)
                else {
                    return;
                };
                let symbol =
                    SymbolId::from_stable_hash(stable_hash(&file.text[name.start..name.end]));
                if let Some(field) = self
                    .nominal_fields(*def_id)
                    .and_then(|fields| fields.get(&symbol))
                {
                    uses.push((
                        name,
                        GlobalDefId {
                            module_id: def_id.module_id,
                            def_id: field,
                        },
                    ));
                }
            });
            self.named_fields(file, root, &mut uses);
            uses.sort_unstable();
            uses.dedup();
            uses
        })
    }

    fn named_fields(&self, file: &File, node: &GreenNode, uses: &mut Vec<(Span, GlobalDefId)>) {
        let list = node
            .child(&SyntaxKind::FieldInitList)
            .or_else(|| node.child(&SyntaxKind::NominalNamedFields));
        if let Some(list) = list {
            let constructor = node
                .child_nodes()
                .find(|child| child.kind().is_expr() || child.kind().is_type());
            let variant = constructor.and_then(|constructor| {
                file.occurrences.iter().find_map(|occurrence| {
                    let Symbol::Global(id) = occurrence.symbol else {
                        return None;
                    };
                    let span = constructor.span();
                    (span.start <= occurrence.span.start
                        && occurrence.span.end <= span.end
                        && self.defs.get(&id.module_id)?.defs.get(id.def_id)?.kind
                            == DefKind::EnumVariant)
                        .then_some(id)
                })
            });
            let parent = variant
                .or_else(|| {
                    let span = node.token_span()?;
                    let TyKind::Nominal { def_id, .. } = self.receiver_type(file, span)? else {
                        return None;
                    };
                    Some(*def_id)
                })
                .or_else(|| {
                    let span = constructor?.span();
                    file.occurrences.iter().rev().find_map(|occurrence| {
                        let Symbol::Global(id) = occurrence.symbol else {
                            return None;
                        };
                        (span.start <= occurrence.span.start
                            && occurrence.span.end <= span.end
                            && self.nominal_fields(id).is_some())
                        .then_some(id)
                    })
                });
            if let Some(parent) = parent {
                for field in list
                    .child_nodes()
                    .filter_map(|field| field.token(&TokenKind::Ident))
                {
                    let name = SymbolId::from_stable_hash(stable_hash(field.text()));
                    let def =
                        self.nominal_fields(parent)
                            .and_then(|fields| fields.get(&name))
                            .or_else(|| {
                                self.defs.get(&parent.module_id)?.defs.iter().find_map(
                                    |(id, def)| {
                                        (def.parent == Some(parent.def_id)
                                            && def.kind == DefKind::EnumVariantField
                                            && def.name == name)
                                            .then_some(id)
                                    },
                                )
                            });
                    if let Some(def_id) = def {
                        uses.push((
                            field.span(),
                            GlobalDefId {
                                module_id: parent.module_id,
                                def_id,
                            },
                        ));
                    }
                }
            }
        }
        for child in node.child_nodes() {
            self.named_fields(file, child, uses);
        }
    }

    pub(crate) fn semantic_highlights(&self, path: &Path) -> Resolved {
        let Some(file) = self.file(path) else {
            return Resolved::new();
        };
        let mut resolved = file.type_highlights.clone();
        let mut previous = None;
        resolved.reserve(file.occurrences.len());
        for item in &file.occurrences {
            if previous == Some(item.span) {
                continue;
            }
            let kind = match item.symbol {
                Symbol::Module(_) | Symbol::ModuleAlias(..) => Some((Kind::Namespace, false)),
                Symbol::ItemAlias(..) => None,
                Symbol::Local(_, id) => file.locals.get(&id).copied(),
                Symbol::Generic(..) => Some((Kind::TypeParameter, false)),
                Symbol::Global(id) => self
                    .defs
                    .get(&id.module_id)
                    .and_then(|defs| defs.defs.get(id.def_id))
                    .map(|def| (Kind::from(def.kind), def.kind == DefKind::Const)),
            };
            if let Some((kind, readonly)) = kind {
                resolved.insert(item.span, Class::symbol(kind, item.declaration, readonly));
                previous = Some(item.span);
            }
        }
        resolved
    }

    pub(crate) fn symbol_at_offset(&self, file: &File, offset: usize) -> Option<Symbol> {
        let end = file
            .occurrences
            .partition_point(|item| item.span.start <= offset);
        file.occurrences[..end]
            .iter()
            .rev()
            .take_while(|item| item.span.end > offset)
            .filter(|item| item.span.start <= offset)
            .min_by_key(|item| (item.span.len(), !item.declaration))
            .map(|item| item.symbol)
            .or_else(|| {
                let fields = self.field_uses(file);
                let end = fields.partition_point(|(name, _)| name.start <= offset);
                let (span, field) = fields.get(end.checked_sub(1)?)?;
                (offset < span.end).then_some(Symbol::Global(*field))
            })
    }

    pub(crate) fn declaration_source(&self, symbol: Symbol) -> Option<(&str, Span)> {
        let (file, span) = self.declaration_file(symbol)?;
        Some((&file.text, span))
    }

    pub(crate) fn declaration_file(&self, symbol: Symbol) -> Option<(&File, Span)> {
        let (source, span) = self.definitions.get(&symbol)?;
        Some((self.files.get(source)?, *span))
    }

    pub(crate) fn local_names(&self, file: &File, offset: usize) -> Option<Vec<Arc<str>>> {
        self.db.source_local_names(file.module, offset).ok()
    }

    pub(crate) fn names(
        &self,
        file: &File,
        offset: usize,
        qualifier: &[&str],
    ) -> nia_query::QueryResult<Vec<VisibleName>> {
        let module = file.module;
        let scopes = self.db.source_import_scopes(module)?;
        let span = Span::new(offset, offset);
        let imports = scopes.effective_scope(span);
        if let Some((&last, parent)) = qualifier.split_last() {
            if let Some(target) = self.resolve_namespace(module, &scopes, span, qualifier)? {
                return self.namespace_names(module, target);
            }
            let name = SymbolId::from_stable_hash(stable_hash(last));
            let owner = if parent.is_empty() {
                self.defs
                    .get(&module)
                    .and_then(|defs| defs.module_scope.types.get(&name))
                    .filter(|_| {
                        !scopes.shadows_module_definition(&name, PublicNamespace::Type, span)
                    })
                    .map(|def_id| GlobalDefId {
                        module_id: module,
                        def_id,
                    })
                    .or_else(|| {
                        imports.lookup_type(&name).map(|item| GlobalDefId {
                            module_id: item.target_module,
                            def_id: item.target_def_id,
                        })
                    })
            } else if let Some(parent) = self.resolve_namespace(module, &scopes, span, parent)? {
                self.namespace_names(module, parent)?
                    .into_iter()
                    .find_map(|item| match item.symbol {
                        Some(Symbol::Global(id))
                            if item.name.as_ref() == last
                                && matches!(
                                    item.kind,
                                    Some(DefKind::Struct | DefKind::Enum | DefKind::Union)
                                ) =>
                        {
                            Some(id)
                        }
                        _ => None,
                    })
            } else {
                None
            };
            let Some(owner) = owner else {
                return Ok(Vec::new());
            };
            let mut members = self.db.source_associated_members(module, owner)?;
            if let Some(scope) = self
                .defs
                .get(&owner.module_id)
                .and_then(|defs| defs.scopes.enum_members.get(&owner.def_id))
            {
                members.extend(scope.variants.entries().map(|(&name, def_id)| {
                    (
                        name,
                        GlobalDefId {
                            module_id: owner.module_id,
                            def_id,
                        },
                    )
                }));
            }
            return Ok(members
                .into_iter()
                .filter_map(|(name, id)| {
                    Some(self.item_name(self.db.source_symbol_text(name)?, id.module_id, id.def_id))
                })
                .collect());
        }
        let mut names = self.direct_names(module, module);
        for (name, item) in imports.values.iter().chain(&imports.types) {
            if let Some(name) = self.db.source_symbol_text(*name) {
                names.push(self.item_name(name, item.target_module, item.target_def_id));
            }
        }
        for name in imports.modules.keys().chain(
            self.graph
                .get(module)
                .into_iter()
                .flat_map(|node| node.children.keys()),
        ) {
            if let Some(name) = self.db.source_symbol_text(*name) {
                names.push(VisibleName {
                    name,
                    kind: Some(DefKind::Module),
                    symbol: None,
                });
            }
        }
        if let Some(node) = self.graph.get(module) {
            names.extend(
                self.loader
                    .source_package_aliases(&node.path)
                    .filter(|(id, _)| !scopes.shadows_module_namespace(id, span))
                    .map(|(_, name)| VisibleName {
                        name: Arc::from(name),
                        kind: Some(DefKind::Module),
                        symbol: None,
                    }),
            );
        }
        Ok(names)
    }

    fn resolve_namespace(
        &self,
        current: ModuleId,
        scopes: &LexicalUsingScopes,
        span: Span,
        qualifier: &[&str],
    ) -> nia_query::QueryResult<Option<ModuleId>> {
        let root = namespace_root(qualifier[0]);
        let initial = self
            .direct_namespace_root(current, root, Some(scopes), span)
            .or_else(|| {
                let ModuleRootSegment::Named(name) = root else {
                    return None;
                };
                scopes.effective_scope(span).lookup_module(&name)
            });
        let Some(mut target) = initial else {
            return Ok(None);
        };
        for name in &qualifier[1..] {
            let name = SymbolId::from_stable_hash(stable_hash(name));
            let surface = self.db.source_exports(target)?;
            let Some(child) = self.visible_child(current, target, name, surface.as_ref(), false)
            else {
                return Ok(None);
            };
            target = child;
        }
        Ok(Some(target))
    }

    fn direct_namespace_root(
        &self,
        current: ModuleId,
        segment: ModuleRootSegment,
        scopes: Option<&LexicalUsingScopes>,
        span: Span,
    ) -> Option<ModuleId> {
        if let ModuleRootSegment::Named(name) = segment
            && scopes.is_some_and(|scopes| scopes.shadows_module_namespace(&name, span))
        {
            return None;
        }
        self.graph.root_module_for_segment(current, segment)
    }

    fn visible_child(
        &self,
        current: ModuleId,
        parent: ModuleId,
        name: SymbolId,
        surface: Option<&Arc<ModulePublicSurface>>,
        using: bool,
    ) -> Option<ModuleId> {
        Self::visible_child_in(&self.graph, current, parent, name, surface, using)
    }

    fn visible_child_in(
        graph: &nia_imports::ModuleGraph,
        current: ModuleId,
        parent: ModuleId,
        name: SymbolId,
        surface: Option<&Arc<ModulePublicSurface>>,
        using: bool,
    ) -> Option<ModuleId> {
        let exports = |_: ModuleId| surface.cloned();
        let allows =
            |restriction| nia_imports::access_restriction_allows(restriction, graph, current);
        if let Some(target) = exports.lookup_module(parent, &name, &allows).into_visible() {
            return Some(target);
        }
        let declared = nia_imports::visible_child_module(graph, current, parent, &name)?;
        // A value or type path can select an exported type before a private child
        // module. A using path prefers the child module.
        if !using
            && exports
                .lookup_type(parent, &name, &allows)
                .into_visible()
                .is_some()
        {
            return None;
        }
        Some(declared)
    }

    fn direct_names(&self, current: ModuleId, target: ModuleId) -> Vec<VisibleName> {
        self.direct_names_in(
            &self.graph,
            current,
            self.defs.get(&target).map(Arc::as_ref),
        )
    }

    fn direct_names_in(
        &self,
        graph: &nia_imports::ModuleGraph,
        current: ModuleId,
        defs: Option<&DefCollection>,
    ) -> Vec<VisibleName> {
        let Some(defs) = defs else {
            return Vec::new();
        };
        let module_id = defs.module_id;
        defs.module_scope
            .values
            .entries()
            .chain(defs.module_scope.types.entries())
            .filter_map(|(name, def_id)| {
                let def = defs.defs.get(def_id)?;
                nia_imports::visibility_allows(def.visibility, graph, module_id, current)
                    .then_some(())?;
                Some(VisibleName {
                    name: self.db.source_symbol_text(*name)?,
                    kind: Some(def.kind),
                    symbol: Some(Symbol::Global(GlobalDefId { module_id, def_id })),
                })
            })
            .collect()
    }

    fn namespace_names(
        &self,
        current: ModuleId,
        target: ModuleId,
    ) -> nia_query::QueryResult<Vec<VisibleName>> {
        let surface = self.db.source_exports(target)?;
        Ok(self.namespace_items(
            &self.graph,
            (current, target),
            surface.as_ref(),
            false,
            self.defs.get(&target).map(Arc::as_ref),
            |name, module, def| self.item_name(name, module, def),
        ))
    }

    pub(crate) fn complete_namespace(
        &self,
        file: &File,
        span: Span,
        qualifier: &[&str],
        prefix: &str,
        using: bool,
    ) -> Option<Vec<(VisibleName, Option<CompletionDeclaration>)>> {
        let (&first, rest) = qualifier.split_first()?;
        let current = file.module;
        let scopes = self.db.source_import_scopes(current).ok()?;
        let root = namespace_root(first);
        let imported = if let ModuleRootSegment::Named(name) = root {
            let resolved = self
                .direct_namespace_root(current, root, Some(&scopes), span)
                .or_else(|| scopes.effective_scope(span).lookup_module(&name));
            if resolved.is_none() && scopes.shadows_module_namespace(&name, span) {
                return None;
            }
            resolved
        } else {
            None
        };
        let segments: Vec<_> = rest
            .iter()
            .map(|name| SymbolId::from_stable_hash(stable_hash(name)))
            .collect();
        let (graph, defs) = self
            .loader
            .namespace_completion_graph(current, root, imported, &segments, prefix)
            .ok()??;
        let surfaces = self.db.declaration_exports(&graph, &defs);
        let mut target = imported.or_else(|| graph.root_module_for_segment(current, root))?;
        for name in segments {
            let surface = surfaces.public_surface(target);
            target =
                Self::visible_child_in(&graph, current, target, name, surface.as_ref(), using)?;
        }
        let defs: HashMap<_, _> = defs
            .iter()
            .map(|defs| (defs.module_id, defs.as_ref()))
            .collect();
        let surface = surfaces.public_surface(target);
        let names = self.namespace_items(
            &graph,
            (current, target),
            surface.as_ref(),
            using,
            defs.get(&target).copied(),
            |name, module_id, def_id| VisibleName {
                name,
                kind: defs
                    .get(&module_id)
                    .and_then(|defs| defs.defs.get(def_id))
                    .map(|def| def.kind),
                symbol: Some(Symbol::Global(GlobalDefId { module_id, def_id })),
            },
        );
        Some(
            names
                .into_iter()
                .filter(|name| name.name.starts_with(prefix))
                .map(|name| {
                    let declaration = name.symbol.and_then(|symbol| {
                        let Symbol::Global(id) = symbol else {
                            return None;
                        };
                        let kind = name.kind.map(crate::editing::completion_kind);
                        if let Some(declaration) = self.completion_declaration(symbol, kind) {
                            return Some(declaration);
                        }
                        let node = graph.get(id.module_id)?;
                        let source = self.loader.sources().source_for_id(node.source_id)?;
                        let parse = self.loader.source_syntax(source.version()).ok()?;
                        let def = defs.get(&id.module_id)?.defs.get(id.def_id)?;
                        let span =
                            declaration_name_in_tree(parse.tree.green_root(), def.span, def.name)?;
                        completion_declaration(&parse, span, kind)
                    });
                    (name, declaration)
                })
                .collect(),
        )
    }

    fn namespace_items(
        &self,
        graph: &nia_imports::ModuleGraph,
        (current, target): (ModuleId, ModuleId),
        surface: Option<&Arc<ModulePublicSurface>>,
        using: bool,
        defs: Option<&DefCollection>,
        item_name: impl Fn(Arc<str>, ModuleId, nia_ids::DefId) -> VisibleName,
    ) -> Vec<VisibleName> {
        let mut names = self.direct_names_in(graph, current, defs);
        if let Some(node) = graph.get(target) {
            names.extend(node.children.keys().filter_map(|&name| {
                Self::visible_child_in(graph, current, target, name, surface, using)?;
                Some(VisibleName {
                    name: self.db.source_symbol_text(name)?,
                    kind: Some(DefKind::Module),
                    symbol: None,
                })
            }));
        }
        if let Some(surface) = surface {
            let allowed = |scope: &nia_defs::ExportScope| {
                scope.allows(&|restriction| {
                    nia_imports::access_restriction_allows(restriction, graph, current)
                })
            };
            for (&name, item) in surface.values.iter().chain(&surface.types) {
                if surface
                    .item_scopes
                    .get(&(item.namespace, name))
                    .is_none_or(allowed)
                    && let Some(name) = self.db.source_symbol_text(name)
                {
                    names.push(item_name(name, item.target_module, item.target_def_id));
                }
            }
            names.extend(surface.modules.keys().filter_map(|name| {
                if !surface.module_scopes.get(name).is_none_or(allowed) {
                    return None;
                }
                Some(VisibleName {
                    name: self.db.source_symbol_text(*name)?,
                    kind: Some(DefKind::Module),
                    symbol: None,
                })
            }));
        }
        names
    }

    fn item_name(
        &self,
        name: Arc<str>,
        module_id: ModuleId,
        def_id: nia_ids::DefId,
    ) -> VisibleName {
        let kind = self
            .defs
            .get(&module_id)
            .and_then(|defs| defs.defs.get(def_id))
            .map(|def| def.kind);
        VisibleName {
            name,
            kind,
            symbol: Some(Symbol::Global(GlobalDefId { module_id, def_id })),
        }
    }

    pub(crate) fn definition(&self, path: &Path, position: Position) -> Option<Location> {
        if let Some(symbol) = self.symbol_at(path, position) {
            return self.symbol_location(symbol);
        }
        let (file, span, _) = self.unindexed_const_local(path, position)?;
        Some(Location::new(
            file.uri.clone(),
            file.lines.range(&file.text, span),
        ))
    }

    fn unindexed_const_local(
        &self,
        path: &Path,
        position: Position,
    ) -> Option<(&File, Span, Option<InternedTyId>)> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let name = crate::editing::name_span(&file.text, offset);
        if name.is_empty() {
            return None;
        }
        let mut node = file.syntax().tree.green_root();
        loop {
            if node.kind() == &SyntaxKind::FunctionDecl {
                node.token(&TokenKind::Const)?;
                break;
            }
            node = node
                .child_nodes()
                .find(|child| child.span().start <= name.start && name.end <= child.span().end)?;
        }
        let (binding, ty) = self.db.source_local_binding(file.module, name).ok()??;
        let token = crate::editing::name_span(&file.text, binding.start);
        let span = if token.is_empty()
            || file.text[token.start..token.end] != file.text[name.start..name.end]
        {
            let spelling = &file.text[name.start..name.end];
            nia_lexer::tokenize(&file.text[binding.start..binding.end])
                .into_iter()
                .find_map(|token| {
                    let span = Span::new(
                        binding.start + token.span.start,
                        binding.start + token.span.end,
                    );
                    (file.text[span.start..span.end] == *spelling).then_some(span)
                })?
        } else {
            token
        };
        Some((file, span, ty))
    }

    pub(crate) fn type_definition(&self, path: &Path, position: Position) -> Option<Vec<Location>> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let target = self.symbol_at_cursor(file, offset);
        if let Some((Symbol::Global(id), _)) = target
            && self
                .defs
                .get(&id.module_id)
                .and_then(|defs| defs.defs.get(id.def_id))
                .is_some_and(|def| {
                    matches!(
                        def.kind,
                        DefKind::Struct
                            | DefKind::Enum
                            | DefKind::Union
                            | DefKind::Trait
                            | DefKind::TypeAlias
                            | DefKind::TraitAssociatedType
                    )
                })
        {
            return Some(vec![self.symbol_location(Symbol::Global(id))?]);
        }

        let offset = target.map_or(offset, |(_, position)| position);
        let (_, &inferred) = file
            .expr_types
            .iter()
            .filter(|(span, _)| span.start <= offset && offset < span.end)
            .min_by_key(|(span, _)| (span.len(), span.start))?;
        let mut pending = vec![inferred];
        let mut visited = BTreeSet::new();
        let mut locations = Vec::new();
        while let Some(ty) = pending.pop() {
            if !visited.insert(ty) {
                continue;
            }
            let definition = match self.types.get(ty)? {
                TyKind::Nominal { def_id, .. } => Some(*def_id),
                TyKind::TraitObject {
                    trait_id: nia_ty::TraitId::Source(id),
                    ..
                }
                | TyKind::TraitObjectPointee {
                    trait_id: nia_ty::TraitId::Source(id),
                    ..
                } => Some(*id),
                TyKind::Projection {
                    trait_id: nia_ty::TraitId::Source(id),
                    name,
                    ..
                } => self.associated_member(*id, *name, DefKind::TraitAssociatedType),
                kind => {
                    match kind {
                        TyKind::Pointer { elem, .. }
                        | TyKind::VolatilePointer { elem, .. }
                        | TyKind::Optional { elem }
                        | TyKind::Slice { elem, .. }
                        | TyKind::SlicePointee { elem }
                        | TyKind::Array { elem, .. } => pending.push(*elem),
                        TyKind::Range { bound, .. } => pending.extend(bound),
                        TyKind::FunctionItem { return_type, .. }
                        | TyKind::FunctionPointer { return_type, .. }
                        | TyKind::Callable { return_type, .. }
                        | TyKind::CallablePointee { return_type, .. }
                        | TyKind::ClosureState { return_type, .. } => pending.push(*return_type),
                        TyKind::ErrorUnion { error, value } => pending.extend([*value, *error]),
                        TyKind::Tuple(elements) => pending.extend(elements.iter().rev()),
                        _ => {}
                    }
                    None
                }
            };
            if let Some(location) =
                definition.and_then(|id| self.symbol_location(Symbol::Global(id)))
                && !locations.contains(&location)
            {
                locations.push(location);
            }
        }
        (!locations.is_empty()).then_some(locations)
    }

    fn symbol_location(&self, symbol: Symbol) -> Option<Location> {
        if let Some((source, span)) = self.definitions.get(&symbol) {
            let (uri, range) = if let Some(file) = self.files.get(source) {
                (file.uri.clone(), file.lines.range(&file.text, *span))
            } else {
                let path = Path::new(source);
                let text = self.source_text(path)?;
                (
                    self.uri_paths.uri(path)?,
                    Lines::new(&text).range(&text, *span),
                )
            };
            return Some(Location::new(uri, range));
        }
        let Symbol::Global(id) = symbol else {
            return None;
        };
        let (source, span) = self.foreign_declaration(id)?;
        let node = self.graph.get(id.module_id)?;
        Some(Location::new(
            self.uri_paths.uri(Path::new(node.path.as_str()))?,
            Lines::new(&source.text).range(&source.text, span),
        ))
    }

    pub(crate) fn callable_declaration(
        &self,
        symbol: Symbol,
    ) -> Option<crate::editing::CallableDeclaration<'_>> {
        let (parse, name) = self.indexed_declaration(symbol)?;
        crate::editing::CallableDeclaration::in_tree(&parse.tree, name)
    }

    pub(crate) fn describe_completion(&self, symbol: Symbol, item: &mut Candidate) {
        if let Some((header, docs)) = self.completion_declaration(symbol, item.kind) {
            item.detail = Some(header);
            item.docs = docs;
        }
    }

    fn completion_declaration(
        &self,
        symbol: Symbol,
        kind: Option<CompletionItemKind>,
    ) -> Option<(String, Option<DocumentationSource>)> {
        self.with_declaration(symbol, |parse, span| {
            completion_declaration(parse, span, kind)
        })
    }

    fn indexed_declaration(&self, symbol: Symbol) -> Option<(&Arc<nia_syntax::Parse>, Span)> {
        if let Some((file, span)) = self.declaration_file(symbol) {
            return Some((&file.syntax, span));
        }
        match symbol {
            Symbol::Global(id) => {
                let (source, span) = self.foreign_declaration(id)?;
                Some((&source.syntax, span))
            }
            Symbol::Module(id) => {
                let (_, span) = self.definitions.get(&symbol)?;
                let source = self.foreign_source(self.graph.get(id)?.parent?)?;
                Some((&source.syntax, *span))
            }
            _ => None,
        }
    }

    fn with_declaration<T>(
        &self,
        symbol: Symbol,
        consume: impl FnOnce(&Arc<nia_syntax::Parse>, Span) -> Option<T>,
    ) -> Option<T> {
        if let Some((parse, span)) = self.indexed_declaration(symbol) {
            return consume(parse, span);
        }
        let Symbol::Global(id) = symbol else {
            return None;
        };
        let node = self.graph.get(id.module_id)?;
        let defs = self.member_definitions(id.module_id)?;
        let def = defs.defs.get(id.def_id)?;
        if def.kind == DefKind::Module && node.children.contains_key(&def.name) {
            return None;
        }
        let source = self.loader.sources().source_for_id(node.source_id)?;
        let parse = self.loader.source_syntax(source.version()).ok()?;
        let span = declaration_name_in_tree(parse.tree.green_root(), def.span, def.name)?;
        consume(&parse, span)
    }

    fn foreign_declaration(&self, id: GlobalDefId) -> Option<(&DeclarationSource, Span)> {
        let node = self.graph.get(id.module_id)?;
        let def = self.defs.get(&node.id)?.defs.get(id.def_id)?;
        if def.kind == DefKind::Module && node.children.contains_key(&def.name) {
            return None;
        }
        let source = self.foreign_source(id.module_id)?;
        let span = declaration_name_in_tree(source.syntax.tree.green_root(), def.span, def.name)?;
        Some((source, span))
    }

    fn foreign_source(&self, module: ModuleId) -> Option<&DeclarationSource> {
        let snapshot = self.publication.as_ref()?;
        let cached = snapshot.foreign_sources.get(&module)?;
        let node = self.graph.get(module)?;
        if cached.get().is_none() {
            let source = self.loader.sources().source_for_id(node.source_id)?;
            let _ = cached.set(DeclarationSource::load(&self.loader, source)?);
        }
        cached.get()
    }

    pub(crate) fn workspace_declarations(
        &self,
    ) -> impl Iterator<Item = (&str, Span, String, lsp_types::SymbolKind, String)> {
        self.definitions
            .iter()
            .filter_map(|(symbol, (source, span))| {
                use lsp_types::SymbolKind as Kind;
                let (module, kind) = match *symbol {
                    Symbol::Global(id) => {
                        let def = self.defs.get(&id.module_id)?.defs.get(id.def_id)?;
                        let kind = match def.kind {
                            DefKind::Module => Kind::MODULE,
                            DefKind::Function => Kind::FUNCTION,
                            DefKind::Global => Kind::VARIABLE,
                            DefKind::Const => Kind::CONSTANT,
                            DefKind::Struct | DefKind::Union => Kind::STRUCT,
                            DefKind::Enum => Kind::ENUM,
                            DefKind::Trait => Kind::INTERFACE,
                            DefKind::TypeAlias | DefKind::TraitAssociatedType => {
                                Kind::TYPE_PARAMETER
                            }
                            DefKind::StructField
                            | DefKind::UnionField
                            | DefKind::EnumVariantField => Kind::FIELD,
                            DefKind::EnumVariant => Kind::ENUM_MEMBER,
                            DefKind::Method | DefKind::TraitMethod => Kind::METHOD,
                        };
                        (id.module_id, kind)
                    }
                    Symbol::Module(id) => (self.graph.get(id)?.parent?, Kind::MODULE),
                    _ => return None,
                };
                let file = self.files.get(source)?;
                let name = file.text.get(span.start..span.end)?.to_owned();
                let container = self
                    .graph
                    .get(module)?
                    .module_path
                    .segments
                    .iter()
                    .filter_map(|&name| self.db.source_symbol_text(name))
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>()
                    .join("::");
                Some((source.as_str(), *span, name, kind, container))
            })
    }

    pub(crate) fn workspace_implementations(&self) -> impl Iterator<Item = (Symbol, &str, Span)> {
        self.trait_implementations
            .iter()
            .map(|(id, source, span)| (Symbol::Global(*id), source.as_str(), *span))
            .chain(
                self.trait_members
                    .iter()
                    .filter_map(|(implementation, member)| {
                        let (source, span) =
                            self.definitions.get(&Symbol::Global(*implementation))?;
                        Some((Symbol::Global(*member), source.as_str(), *span))
                    }),
            )
    }

    pub(crate) fn workspace_calls(&self) -> impl Iterator<Item = (Symbol, Symbol, Span)> + '_ {
        self.calls
            .iter()
            .map(|&(caller, callee, span)| (Symbol::Global(caller), Symbol::Global(callee), span))
    }

    pub(crate) fn prepare_call_hierarchy(
        &self,
        path: &Path,
        position: Position,
        revision: u64,
    ) -> Option<lsp_types::CallHierarchyItem> {
        let symbol = self.symbol_at(path, position)?;
        let (file, name) = self.declaration_file(symbol)?;
        let context = crate::workspace::CallHierarchyContext {
            anchor: self.file(path)?.uri.clone(),
            revision,
        };
        self.callable_declaration(symbol)?
            .hierarchy_item(&file.lines, &file.uri, name, &context)
    }

    pub(crate) fn hover(&self, path: &Path, position: Position) -> Option<lsp_types::Hover> {
        let Some(symbol) = self.symbol_at(path, position) else {
            let (file, span, ty) = self.unindexed_const_local(path, position)?;
            let name = &file.text[span.start..span.end];
            let value = ty
                .and_then(|ty| self.type_hint(ty, 16))
                .map_or_else(|| name.to_owned(), |ty| format!("{name}: {ty}"));
            return Some(lsp_types::Hover {
                contents: lsp_types::HoverContents::Scalar(
                    lsp_types::MarkedString::LanguageString(lsp_types::LanguageString {
                        language: "nia".into(),
                        value,
                    }),
                ),
                range: None,
            });
        };
        let (header, documentation) = if let Some(callable) = self.callable_declaration(symbol) {
            (callable.signature.to_owned(), callable.documentation())
        } else if matches!(symbol, Symbol::Local(..))
            && let Some((file, span)) = self.declaration_file(symbol)
            && let Some(ty) = self.local_type_hint(file, span)
        {
            (format!("{}: {ty}", &file.text[span.start..span.end]), None)
        } else {
            self.with_declaration(symbol, |parse, span| {
                let (header, start) = crate::editing::declaration_header(&parse.tree, span)?;
                Some((header.to_owned(), parse.tree.leading_documentation(start)))
            })?
        };
        let signature = lsp_types::MarkedString::LanguageString(lsp_types::LanguageString {
            language: "nia".into(),
            value: header,
        });
        let evaluated = self.hover_constant(symbol);
        let contents = if evaluated.is_some() || documentation.is_some() {
            let mut parts = vec![signature];
            if let Some(value) = evaluated {
                parts.push(lsp_types::MarkedString::String(format!(
                    "Evaluates to `{value}`"
                )));
            }
            parts.extend(documentation.map(lsp_types::MarkedString::String));
            lsp_types::HoverContents::Array(parts)
        } else {
            lsp_types::HoverContents::Scalar(signature)
        };
        Some(lsp_types::Hover {
            contents,
            range: None,
        })
    }

    fn hover_constant(&self, symbol: Symbol) -> Option<String> {
        let (module, key) = match symbol {
            Symbol::Global(id) => (id.module_id, ConstKey::Global(id)),
            Symbol::Local(module, id) => (module, ConstKey::Local(id)),
            _ => return None,
        };
        let constants = self.hover_constants.get(&module)?;
        if constants.rejected.initializers.contains(&key)
            || constants.evaluated.failed.contains(&key)
        {
            return None;
        }
        match constants.evaluated.values.get(&key)? {
            ConstValue::Int(value) => Some(value.to_string()),
            ConstValue::Bool(value) => Some(value.to_string()),
            _ => None,
        }
    }

    pub(crate) fn references(
        &self,
        path: &Path,
        position: Position,
        declaration: bool,
    ) -> Vec<Location> {
        let Some(symbol) = self.symbol_at(path, position) else {
            return Vec::new();
        };
        self.files
            .values()
            .flat_map(|file| {
                self.reference_spans(file, symbol, declaration)
                    .into_iter()
                    .map(|span| Location::new(file.uri.clone(), file.lines.range(&file.text, span)))
            })
            .collect()
    }

    pub(crate) fn reference_symbol(&self, path: &Path, position: Position) -> Option<Symbol> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        self.rename_symbol_at(file, offset)
            .map(|(symbol, _)| symbol)
    }

    pub(crate) fn document_highlights(
        &self,
        path: &Path,
        position: Position,
    ) -> Option<Vec<DocumentHighlight>> {
        let file = self.file(path)?;
        let symbol = self.symbol_at(path, position)?;
        Some(
            self.reference_spans(file, symbol, true)
                .into_iter()
                .map(|span| DocumentHighlight {
                    range: file.lines.range(&file.text, span),
                    kind: None,
                })
                .collect(),
        )
    }

    fn reference_spans(&self, file: &File, symbol: Symbol, declaration: bool) -> Vec<Span> {
        let field = match symbol {
            Symbol::Global(id) => self
                .defs
                .get(&id.module_id)
                .and_then(|defs| defs.defs.get(id.def_id))
                .filter(|def| {
                    matches!(
                        def.kind,
                        DefKind::StructField | DefKind::UnionField | DefKind::EnumVariantField
                    )
                })
                .map(|_| id),
            _ => None,
        };
        let mut spans: Vec<_> = file
            .occurrences
            .iter()
            .filter(|item| item.symbol == symbol && (declaration || !item.declaration))
            .map(|item| item.span)
            .collect();
        if let Some(field) = field {
            spans.extend(
                self.field_uses(file)
                    .iter()
                    .filter_map(|&(span, target)| (target == field).then_some(span)),
            );
        }
        spans.sort_unstable();
        spans.dedup();
        spans
    }

    pub(crate) fn diagnostics(&self, path: &Path, document: &Document) -> Vec<Diagnostic> {
        self.source_diagnostics(path)
            .map(|item| editor_diagnostic(item, document))
            .chain(self.configuration_warning.iter().map(|message| Diagnostic {
                severity: Some(DiagnosticSeverity::WARNING),
                source: Some("nia-lsp".to_owned()),
                message: message.clone(),
                ..Diagnostic::default()
            }))
            .collect()
    }

    fn source_diagnostics(
        &self,
        path: &Path,
    ) -> impl Iterator<Item = &nia_compiler_query::ProgramDiagnostic> {
        let path = normalized(path);
        self.diagnostics
            .iter()
            .filter(move |item| item.path.as_str() == path)
    }
}

fn editor_diagnostic(
    item: &nia_compiler_query::ProgramDiagnostic,
    document: &Document,
) -> Diagnostic {
    let diagnostic = &item.diagnostic;
    let primary = diagnostic
        .labels
        .iter()
        .find(|label| label.style == LabelStyle::Primary);
    let mut parts = vec![diagnostic.summary.as_str()];
    if let Some(message) = primary.and_then(|label| label.message.as_deref())
        && message != diagnostic.summary
    {
        parts.push(message);
    }
    parts.extend(diagnostic.notes.iter().map(String::as_str));
    parts.extend(diagnostic.help.iter().map(String::as_str));
    Diagnostic {
        range: document.lines.range(
            &document.text,
            primary.map_or(Span::default(), |label| label.span),
        ),
        severity: Some(if item.is_error() {
            DiagnosticSeverity::ERROR
        } else {
            DiagnosticSeverity::WARNING
        }),
        code: Some(NumberOrString::String(diagnostic.code.as_str().to_owned())),
        source: Some("nia".to_owned()),
        message: parts.join("\n"),
        ..Diagnostic::default()
    }
}

fn lexical_tokens(root: &GreenNode) -> (Vec<&GreenToken>, Vec<Span>) {
    let mut tokens = Vec::new();
    let mut generics = Vec::new();
    let mut pending: Vec<_> = root.children().iter().rev().collect();
    while let Some(element) = pending.pop() {
        match element {
            GreenElement::Node(node) => {
                if node.kind() == &SyntaxKind::GenericParam
                    && let Some(name) = node.token(&TokenKind::Ident)
                {
                    generics.push(name.span());
                }
                pending.extend(node.children().iter().rev());
            }
            GreenElement::Token(token) if token.kind().token_kind().is_some() => tokens.push(token),
            GreenElement::Token(_) => {}
        }
    }
    (tokens, generics)
}

fn declaration_name_in_tree(root: &GreenNode, span: Span, name: SymbolId) -> Option<Span> {
    let mut pending: Vec<_> = root.children().iter().rev().collect();
    while let Some(element) = pending.pop() {
        match element {
            GreenElement::Node(node)
                if span.start < node.span().end && node.span().start < span.end =>
            {
                pending.extend(node.children().iter().rev());
            }
            GreenElement::Token(token)
                if span.start <= token.span().start
                    && token.span().end <= span.end
                    && matches!(
                        token.kind().token_kind(),
                        Some(TokenKind::Ident | TokenKind::SelfValue)
                    )
                    && SymbolId::from_stable_hash(stable_hash(token.text())) == name =>
            {
                return Some(token.span());
            }
            _ => {}
        }
    }
    None
}

fn type_name_span(tokens: &[&GreenToken], span: Span) -> Option<Span> {
    let start = tokens.partition_point(|token| token.span().start < span.start);
    let mut depth = 0_u32;
    let mut name = None;
    for token in tokens[start..]
        .iter()
        .take_while(|token| token.span().end <= span.end)
    {
        match token.kind().token_kind() {
            Some(TokenKind::LBracket) => depth += 1,
            Some(TokenKind::RBracket) => depth = depth.saturating_sub(1),
            Some(TokenKind::Ident) if depth == 0 => name = Some(token.span()),
            _ => {}
        }
    }
    name
}

fn source_callee(call: &ResolvedCall) -> Option<GlobalDefId> {
    match call {
        ResolvedCall::Function(id)
        | ResolvedCall::FunctionInstance { def_id: id, .. }
        | ResolvedCall::Method { def_id: id, .. }
        | ResolvedCall::TraitMethod { method_id: id, .. }
        | ResolvedCall::DynamicTraitMethod { method_id: id, .. }
        | ResolvedCall::TraitAssociatedFunction { method_id: id, .. } => Some(*id),
        _ => None,
    }
}

fn index_calls(
    node: &GreenNode,
    targets: &mut HashMap<Span, GlobalDefId>,
    bound: &BTreeSet<Span>,
    occurrences: &mut Vec<Occurrence>,
) {
    if targets.is_empty() {
        return;
    }
    if node.kind() == &SyntaxKind::CallExpr
        && let Some(span) = node.token_span()
        && let Some(id) = targets.remove(&span)
        && let Some((name, _)) = call_target(node)
        && !bound.contains(&name)
    {
        occurrences.push(Occurrence {
            span: name,
            symbol: Symbol::Global(id),
            declaration: false,
        });
    }
    for child in node.child_nodes() {
        index_calls(child, targets, bound, occurrences);
    }
}

pub(crate) struct VisibleName {
    pub(crate) name: Arc<str>,
    pub(crate) kind: Option<DefKind>,
    pub(crate) symbol: Option<Symbol>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
    use nia_toolchain::ToolchainLayoutRequest;

    #[test]
    fn normalized_windows_error_paths_hide_the_verbatim_prefix() {
        assert_eq!(
            normalized(Path::new(r"\\?\C:\Users\nia\source.nia")),
            "C:/Users/nia/source.nia"
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalized_windows_paths_share_identity_across_short_and_long_names() {
        let source = test_dir("lsp-normalized-short-path");
        let canonical = source.canonicalize().unwrap();
        assert_eq!(normalized(&source), normalized(&canonical));
        assert_eq!(uri(&source), uri(&canonical));
    }

    #[cfg(windows)]
    #[test]
    fn uri_paths_keep_the_clients_workspace_alias_for_sibling_files() {
        let root = test_dir("lsp-uri-path-alias");
        let document_path = root.join("root.nia");
        let dependency_path = root.join("dependency.nia");
        std::fs::write(&document_path, "").unwrap();
        std::fs::write(&dependency_path, "").unwrap();
        let client_root = root.parent().unwrap().join("CLIENT~1");
        let client_document = client_root.join("root.nia");
        let document_uri = uri_lexical(&client_document).unwrap();
        let documents = Documents::from([(
            document_path.clone(),
            OpenDocument {
                uri: document_uri,
                document: Document::new(1, String::new()),
            },
        )]);
        let paths = UriPathMapper::from_documents(&documents);
        assert_eq!(
            paths.uri(&dependency_path),
            Some(uri_lexical(&client_root.join("dependency.nia")).unwrap())
        );
    }

    #[cfg(windows)]
    #[test]
    fn unc_document_uris_keep_their_authority() {
        let document: Uri = "file://wsl.localhost/Ubuntu/src/root.nia".parse().unwrap();
        let source = path(&document).unwrap();
        assert_eq!(normalized(&source), "//wsl.localhost/Ubuntu/src/root.nia");
        assert_eq!(uri(&source), Some(document));
    }

    pub(super) fn test_session() -> Session {
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        Session::new(Arc::new(toolchain))
    }

    #[test]
    fn switching_entries_installs_the_latest_editor_text_before_loading_new_imports() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-deferred-entry");
        let parent = root.join("root.nia");
        let child = root.join("child.nia");
        let initial = "pub fun old() i32 { 1 }\n";
        let edited = "pub fun latest() i32 { 2 }\n";
        let mut documents = Documents::new();
        for path in [&parent, &child] {
            std::fs::write(path, initial).unwrap();
            documents.insert(
                path.clone(),
                OpenDocument {
                    uri: uri(path).unwrap(),
                    document: Document::new(1, initial.into()),
                },
            );
        }
        let mut session = test_session();
        session.analyze(&documents, &parent).unwrap();
        session.analyze(&documents, &child).unwrap();
        documents.get_mut(&child).unwrap().document = Document::new(2, edited.into());
        session.analyze(&documents, &child).unwrap();
        let path = SourcePath::new(normalized(&child));
        let idle_text = || {
            let entries = session.drivers.borrow();
            let idle = entries.back().unwrap();
            idle.driver.sources().source_for_path(&path).unwrap().text
        };
        assert_eq!(idle_text().as_ref(), initial);
        documents.get_mut(&parent).unwrap().document = Document::new(
            2,
            "module child;\nfun read() i32 { child::latest() }".into(),
        );
        let refreshed = session.analyze(&documents, &parent).unwrap();
        assert_eq!(refreshed.first_error(), None);
        assert_eq!(refreshed.file(&child).unwrap().text.as_ref(), edited);
    }

    #[test]
    fn compilation_cache_shrinks_when_open_entries_close() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-close-compilation-entries");
        let mut documents = Documents::new();
        let source = "pub fun read() i32 { 1 }";
        for name in ["a.nia", "b.nia", "c.nia"] {
            let path = root.join(name);
            std::fs::write(&path, source).unwrap();
            documents.insert(
                path.clone(),
                OpenDocument {
                    uri: uri(&path).unwrap(),
                    document: Document::new(1, source.into()),
                },
            );
        }
        let mut session = test_session();
        for path in documents.keys() {
            session.analyze(&documents, path).unwrap();
        }
        assert_eq!(session.drivers.borrow().len(), 3);
        documents.remove(&root.join("a.nia"));
        session.install_documents(&documents).unwrap();
        assert_eq!(session.drivers.borrow().len(), 2);
    }

    #[test]
    fn member_probe_reuses_candidates_with_current_replacement_range() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-member-probe");
        let path = root.join("root.nia");
        let mut session = test_session();
        let cancel = Cancellation::default();
        let mut complete = |version, field, prefix: &str| {
            let text = format!(
                "struct Shape {{ {field}: i32 }}\n\
                 extend Shape {{ fun help(&self) i32 {{ 1 }} }}\n\
                 fun read(shape: &Shape) i32 {{ shape.{prefix} }}\n"
            );
            let cursor = text.rfind(prefix).unwrap() + prefix.len();
            let member = MemberCompletion::at(&text, cursor).unwrap();
            let documents = Documents::from([(
                path.clone(),
                OpenDocument {
                    uri: uri(&path).unwrap(),
                    document: Document::new(version, text),
                },
            )]);
            let items = session
                .complete_members(&documents, &path, &member, None, &cancel)
                .unwrap();
            let probe = session.member_probe.as_ref().unwrap();
            (items, probe.analysis.clone(), probe.prefix.clone())
        };
        let (first, before, broad_prefix) = complete(1, "height", "he");
        let (second, after, retained_prefix) = complete(2, "height", "hei");
        assert_eq!(broad_prefix, "he");
        assert_eq!(retained_prefix, broad_prefix);
        assert!(Arc::ptr_eq(&before, &after));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].label, "height");
        assert_eq!(first[1].label, "help");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].label, "height");
        let range = |item: &lsp_types::CompletionItem| match &item.text_edit {
            Some(lsp_types::CompletionTextEdit::Edit(edit)) => edit.range,
            _ => panic!("expected completion text edit"),
        };
        assert_eq!(range(&second[0]).start, range(&first[0]).start);
        assert_eq!(
            range(&second[0]).end.character,
            range(&first[0]).end.character + 1
        );

        let (edited, current, _) = complete(3, "heavy", "he");
        assert!(!Arc::ptr_eq(&before, &current));
        assert_eq!(edited[0].label, "heavy");
    }

    #[test]
    fn editor_overlays_keep_toolchain_and_physical_source_in_sync() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let mut session = test_session();
        let package = session.toolchain.std_package();
        let file = package.root_file();
        let physical = normalized(&file);
        let logical = SourcePath::with_identity(physical.clone(), package.root_identity());
        for version in 1..=2 {
            let text = format!("pub const editorVersion: i32 = {version};");
            let documents = Documents::from([(
                file.clone(),
                OpenDocument {
                    uri: uri(&file).unwrap(),
                    document: Document::new(version, text.clone()),
                },
            )]);
            session.install_documents(&documents).unwrap();
            session.analyze(&documents, &file).unwrap();
            for path in [SourcePath::new(&physical), logical.clone()] {
                assert_eq!(
                    session
                        .drivers
                        .borrow()
                        .front()
                        .expect("current compilation entry")
                        .driver
                        .sources()
                        .source_for_path(&path)
                        .unwrap()
                        .text
                        .as_ref(),
                    text
                );
            }
        }
    }

    #[test]
    fn saving_an_installed_overlay_keeps_its_analysis() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-save-overlay");
        let path = root.join("root.nia");
        let mut session = test_session();
        let cancel = Cancellation::default();
        let source = "pub fun value() i32 { 2 }\n";
        std::fs::write(&path, "pub fun value() i32 { 1 }\n").unwrap();
        let documents = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri(&path).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]);
        let before = session
            .analyze_editor_snapshot(&documents, &path, &cancel, None)
            .unwrap();
        let revision = session.source_revision();
        std::fs::write(&path, source).unwrap();
        session.reload_changed_sources(&BTreeSet::from([path.clone()]));
        let saved = session
            .analyze_editor_snapshot(&documents, &path, &cancel, Some((revision, &before)))
            .unwrap();
        assert!(Arc::ptr_eq(&before, &saved));

        std::fs::write(&path, "pub fun diskValue() i32 { 3 }\n").unwrap();
        session.reload_changed_sources(&BTreeSet::from([path.clone()]));
        let open = session
            .analyze_editor_snapshot(&documents, &path, &cancel, Some((revision, &before)))
            .unwrap();
        assert!(Arc::ptr_eq(&before, &open));
        let closed = session.analyze(&Documents::new(), &path).unwrap();
        assert_eq!(
            closed.file(&path).unwrap().text.as_ref(),
            "pub fun diskValue() i32 { 3 }\n"
        );
    }

    #[test]
    fn watched_dependency_updates_match_fresh_diagnostics_in_the_same_driver() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-watch-dependency");
        let entry = root.join("root.nia");
        let dependency = root.join("child.nia");
        let source = "module child;\nfun value() i32 { child::number() }\n";
        let good = "pub fun number() i32 { 1 }\n";
        std::fs::write(&entry, source).unwrap();
        std::fs::write(&dependency, good).unwrap();
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]);
        let mut session = test_session();
        let original = session.analyze(&documents, &entry).unwrap();
        assert_eq!(original.first_error(), None);
        for (text, broken) in [("pub fun other() i32 { 2 }\n", true), (good, false)] {
            std::fs::write(&dependency, text).unwrap();
            session.reload_changed_sources(&BTreeSet::from([dependency.clone()]));
            let updated = session.analyze(&documents, &entry).unwrap();
            let fresh = test_session().analyze(&documents, &entry).unwrap();
            assert!(
                updated
                    .db
                    .query_session()
                    .ptr_eq(&original.db.query_session())
            );
            assert_eq!(updated.file(&dependency).unwrap().text.as_ref(), text);
            let document = &documents[&entry].document;
            let diagnostics = updated.diagnostics(&entry, document);
            assert_eq!(!diagnostics.is_empty(), broken);
            assert_eq!(diagnostics, fresh.diagnostics(&entry, document));
        }
    }

    #[test]
    fn watched_embedded_source_reads_the_changed_disk_bytes() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-watch-embed");
        let entry = root.join("root.nia");
        let data = root.join("data.nia");
        let source = "const data: [u8; 3] = std::builtin::embed(\"data.nia\");\n";
        std::fs::write(&entry, source).unwrap();
        std::fs::write(&data, "abc").unwrap();
        let documents = Documents::from([(
            data.clone(),
            OpenDocument {
                uri: uri(&data).unwrap(),
                document: Document::new(1, "abc".into()),
            },
        )]);
        let mut session = test_session();
        let before = session.analyze(&documents, &entry).unwrap();
        assert_eq!(before.first_error(), None);
        std::fs::write(&data, "abcd").unwrap();
        session.reload_changed_sources(&BTreeSet::from([data]));
        let after = session.analyze(&documents, &entry).unwrap();
        let fresh = test_session().analyze(&documents, &entry).unwrap();
        assert!(fresh.first_error().is_some());
        assert_eq!(after.first_error(), fresh.first_error());
    }

    #[test]
    fn embedded_assets_invalidate_cached_results_without_file_notifications() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-embed-without-notifications");
        let entry = root.join("root.nia");
        let data = root.join("data.bin");
        let source = "const bytes = std::builtin::embed(\"data.bin\");\nconst mustMatch: [u8; bytes[0] as usize] = [42u8];\n";
        std::fs::write(&entry, source).unwrap();
        std::fs::write(&data, [1u8]).unwrap();
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]);
        let mut session = test_session();
        let before = session.analyze(&documents, &entry).unwrap();
        assert_eq!(before.first_error(), None);
        let mut workspace = test_session();
        let cancel = Cancellation::default();
        let scan = |session: &mut Session| {
            session
                .index_workspace(None, &documents, &[], &cancel)
                .unwrap()
        };
        let initial = scan(&mut workspace);
        assert_eq!(initial.entries.len(), 1);
        assert!(initial.entries[0].coverage.source_errors().is_empty());
        // Workspace entries can outlive their compiler drivers.
        workspace.drivers.get_mut().clear();
        for contents in [Some(2u8), None, Some(1)] {
            if let Some(byte) = contents {
                std::fs::write(&data, [byte]).unwrap();
            } else {
                std::fs::remove_file(&data).unwrap();
            }
            let current = session.analyze(&documents, &entry).unwrap();
            let fresh = test_session().analyze(&documents, &entry).unwrap();
            assert_eq!(fresh.first_error().is_some(), contents != Some(1));
            let index = scan(&mut workspace);
            assert_eq!(
                index.entries[0].coverage.source_errors().is_empty(),
                contents == Some(1)
            );
            assert_eq!(current.first_error(), fresh.first_error());
        }
    }

    #[test]
    fn closing_an_overlay_restores_disk_bindings_in_the_same_session() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-close-overlay");
        let entry = root.join("root.nia");
        let child = root.join("child.nia");
        let entry_text = "module child;\nfun read() i32 { child::value() }\n";
        let disk = "pub fun value() i32 { 42 }\n";
        let edited = "pub fun changed() i32 { 42 }\n";
        std::fs::write(&entry, entry_text).unwrap();
        std::fs::write(&child, disk).unwrap();
        let open = |path: &Path, text: &str| OpenDocument {
            uri: uri(path).unwrap(),
            document: Document::new(1, text.into()),
        };
        let mut documents = Documents::from([
            (entry.clone(), open(&entry, entry_text)),
            (child.clone(), open(&child, edited)),
        ]);
        let mut session = test_session();
        let cancel = Cancellation::default();
        let before = session
            .analyze_editor_snapshot(&documents, &entry, &cancel, None)
            .unwrap();
        let edited_revision = session.source_revision();
        assert!(before.first_error().is_some());

        documents.remove(&child);
        let after = session
            .analyze_editor_snapshot(
                &documents,
                &entry,
                &cancel,
                Some((edited_revision, &before)),
            )
            .unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(before.db.query_session().ptr_eq(&after.db.query_session()));
        assert_eq!(after.first_error(), None);
        assert_eq!(after.file(&child).unwrap().text.as_ref(), disk);

        documents.insert(child.clone(), open(&child, edited));
        session.analyze(&documents, &entry).unwrap();
        std::fs::remove_file(&child).unwrap();
        documents.remove(&child);
        let missing = session.analyze(&documents, &entry).unwrap();
        assert!(missing.first_error().is_some());
        assert!(missing.file(&child).is_none());
    }

    #[test]
    fn editor_analysis_reuses_an_entry_across_its_open_source_files() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-editor-entry-reuse");
        let entry = root.join("root.nia");
        let child = root.join("child.nia");
        let example = root.join("example.nia");
        std::fs::write(
            root.join("nia.toml"),
            concat!(
                "[package]\nname = \"fixture\"\nversion = \"1.0.0\"\n",
                "[library]\npath = \"root.nia\"\n",
                "[[executable]]\nname = \"example\"\npath = \"example.nia\"\n",
            ),
        )
        .unwrap();
        let mut documents: Documents = [
            (
                &entry,
                "module child;\npub fun read() i32 { child::value() }\n",
            ),
            (&child, "pub fun value() i32 { 42 }\n"),
            (&example, "fun main() i32 { 0 }\n"),
        ]
        .into_iter()
        .map(|(path, text)| {
            std::fs::write(path, text).unwrap();
            (
                path.clone(),
                OpenDocument {
                    uri: uri(path).unwrap(),
                    document: Document::new(1, text.into()),
                },
            )
        })
        .collect();
        let mut session = test_session();
        let cancel = Cancellation::default();
        let parent = session
            .analyze_editor_snapshot(&documents, &entry, &cancel, None)
            .unwrap();
        let source_revision = session.source_revision();
        let nested = session
            .analyze_editor_snapshot(
                &documents,
                &child,
                &cancel,
                Some((source_revision, &parent)),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&parent, &nested));
        assert_eq!(nested.first_error(), None);
        let child_buffer = documents.remove(&child).unwrap();
        let remaining = session
            .analyze_editor_snapshot(
                &documents,
                &entry,
                &cancel,
                Some((source_revision, &nested)),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&parent, &remaining));
        documents.insert(child.clone(), child_buffer);
        let reopened = session
            .analyze_editor_snapshot(
                &documents,
                &child,
                &cancel,
                Some((source_revision, &remaining)),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&parent, &reopened));
        let other = session
            .analyze_editor_snapshot(
                &documents,
                &example,
                &cancel,
                Some((source_revision, &reopened)),
            )
            .unwrap();
        assert!(!Arc::ptr_eq(&nested, &other));
        assert_eq!(
            other.request.check.entry_path.as_str(),
            normalized(&example)
        );

        documents.get_mut(&child).unwrap().document =
            Document::new(2, "pub fun value() bool { true }\n".into());
        let edited = session.analyze(&documents, &entry).unwrap();
        assert!(parent.db.query_session().ptr_eq(&edited.db.query_session()));
        assert!(edited.first_error().is_some());
        let example_again = session.analyze(&documents, &example).unwrap();
        assert!(
            other
                .db
                .query_session()
                .ptr_eq(&example_again.db.query_session())
        );
        assert_eq!(example_again.first_error(), None);

        documents.remove(&child);
        let restored = session.analyze(&documents, &entry).unwrap();
        assert!(
            parent
                .db
                .query_session()
                .ptr_eq(&restored.db.query_session())
        );
        assert_eq!(restored.first_error(), None);

        let standalone_root = test_dir("lsp-editor-entry-eviction");
        let standalone = standalone_root.join("main.nia");
        std::fs::write(&standalone, "fun main() i32 { 0 }\n").unwrap();
        session.analyze(&documents, &standalone).unwrap();
        let retained = session.analyze(&documents, &entry).unwrap();
        assert!(
            parent
                .db
                .query_session()
                .ptr_eq(&retained.db.query_session())
        );
        let evicted = session.analyze(&documents, &example).unwrap();
        assert!(!other.db.query_session().ptr_eq(&evicted.db.query_session()));
    }

    #[test]
    fn rename_tracks_nested_import_bindings_and_unsaved_utf16_positions() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-rename-imports");
        let entry = root.join("root.nia");
        let math = root.join("math.nia");
        let other = root.join("other.nia");
        std::fs::write(&math, "pub fun amount() i32 { 1 }\n").unwrap();
        std::fs::write(&other, "pub fun amount() i32 { 2 }\n").unwrap();
        std::fs::write(&entry, "").unwrap();
        let source = concat!(
            "module math;\n",
            "module other;\n",
            "using root::math as calc;\n",
            "fun run() i32 {\n",
            "    using calc::{amount as picked};\n",
            "    { using root::other::{amount as picked}; _ = picked(); };\n",
            "    _ = \"🦀\"; picked() + calc::amount()\n",
            "}\n",
        );
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(7, source.into()),
            },
        )]);
        let analysis = test_session().analyze(&documents, &entry).unwrap();
        assert_eq!(analysis.first_error(), None);
        let position = Position::new(6, 15);
        assert_eq!(
            analysis.definition(&entry, position).unwrap().uri,
            uri(&math).unwrap()
        );
        assert_eq!(
            analysis
                .definition(&entry, Position::new(5, 51))
                .unwrap()
                .uri,
            uri(&other).unwrap()
        );
        assert_eq!(
            analysis
                .definition(&entry, Position::new(6, 26))
                .unwrap()
                .range
                .start,
            Position::new(2, 20)
        );
        let rename = |position, new_name| {
            test_session().rename(
                &analysis,
                &documents,
                crate::rename::Rename {
                    path: &entry,
                    position,
                    new_name,
                    folders: &[],
                    versioned: true,
                    resource_rename: false,
                },
                &Cancellation::default(),
            )
        };
        for (position, name, positions) in [
            (
                position,
                "chosen",
                vec![Position::new(4, 27), Position::new(6, 14)],
            ),
            (
                Position::new(6, 26),
                "numbers",
                vec![
                    Position::new(2, 20),
                    Position::new(4, 10),
                    Position::new(6, 25),
                ],
            ),
        ] {
            assert!(analysis.prepare_rename(&entry, position, true).is_some());
            let edit = rename(position, name).unwrap();
            let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
                panic!("expected versioned edits");
            };
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0].text_document.version, Some(7));
            assert_eq!(
                edits[0]
                    .edits
                    .iter()
                    .map(|edit| match edit {
                        lsp_types::OneOf::Left(edit) => edit.range.start,
                        _ => panic!("expected text edit"),
                    })
                    .collect::<Vec<_>>(),
                positions
            );
        }
        assert!(
            rename(position, "using")
                .unwrap_err()
                .contains("identifier")
        );
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), "");
    }

    #[test]
    fn rename_checks_unopened_workspace_members_and_preserves_explicit_aliases() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-rename-workspace");
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("nia.toml", "[workspace]\nmembers = [\"lib\", \"app\"]\n");
        write(
            "lib/nia.toml",
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
        );
        write(
            "app/nia.toml",
            concat!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
                "[[test]]\nname = \"suite\"\npath = \"checks.nia\"\n",
                "[dependencies]\nlib = { path = \"../lib\" }\n",
            ),
        );
        let source = "pub fun amount() i32 { 42 }\npub fun other() i32 { 1 }\n";
        let declaration = write("lib/root.nia", source);
        let test_source =
            "using lib::amount as selected;\nfun check() i32 { selected() + lib::amount() }\n";
        let test = write("app/checks.nia", test_source);
        let documents = Documents::new();
        let analysis = test_session().analyze(&documents, &declaration).unwrap();
        let folders = [root.to_path_buf()];
        let position = Position::new(0, 9);
        let cancel = Cancellation::default();
        let mut session = test_session();
        let canceled = Cancellation::default();
        canceled.cancel();
        assert!(
            session
                .workspace_index(&declaration, &documents, &folders, &canceled)
                .is_err()
        );
        let target = analysis
            .reference_symbol(&declaration, position)
            .and_then(|symbol| crate::workspace::symbol_site(&analysis, symbol))
            .unwrap();
        let filtered_index = session
            .workspace_references(
                &declaration,
                &documents,
                &folders,
                target,
                "amount",
                &cancel,
            )
            .unwrap();
        assert_eq!(filtered_index.entries.len(), 2);
        let filtered_references = filtered_index
            .references(&analysis, &declaration, position, false, &cancel)
            .unwrap();
        assert_eq!(filtered_references.len(), 4);
        let index = session
            .workspace_index(&declaration, &documents, &folders, &cancel)
            .unwrap();
        let references = index
            .references(&analysis, &declaration, position, false, &cancel)
            .unwrap();
        assert_eq!(
            references
                .iter()
                .map(|location| (location.uri.clone(), location.range.start))
                .collect::<Vec<_>>(),
            [
                (uri(&test).unwrap(), Position::new(0, 11)),
                (uri(&test).unwrap(), Position::new(0, 21)),
                (uri(&test).unwrap(), Position::new(1, 18)),
                (uri(&test).unwrap(), Position::new(1, 36)),
            ]
        );
        let mut rename = |new_name| {
            session.rename(
                &analysis,
                &documents,
                crate::rename::Rename {
                    path: &declaration,
                    position,
                    new_name,
                    folders: &folders,
                    versioned: false,
                    resource_rename: false,
                },
                &cancel,
            )
        };
        let edit = rename("quantity").unwrap();
        let Some(ref changes) = edit.changes else {
            panic!("expected unversioned edits");
        };
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[&uri(&declaration).unwrap()].len(), 1);
        assert_eq!(
            changes[&uri(&test).unwrap()]
                .iter()
                .map(|edit| edit.range.start)
                .collect::<Vec<_>>(),
            [Position::new(0, 11), Position::new(1, 36)]
        );
        assert!(rename("other").is_err());
        let reused = session
            .workspace_index(&declaration, &documents, &folders, &cancel)
            .unwrap();
        assert!(Arc::ptr_eq(&reused, &index));
        let clean = Documents::from([(
            test.clone(),
            OpenDocument {
                uri: uri(&test).unwrap(),
                document: Document::new(1, test_source.into()),
            },
        )]);
        let opened = session
            .workspace_index(&declaration, &clean, &folders, &cancel)
            .unwrap();
        let closed = session
            .workspace_index(&declaration, &documents, &folders, &cancel)
            .unwrap();
        assert!(Arc::ptr_eq(&index, &opened));
        assert!(Arc::ptr_eq(&index, &closed));
        let changed = Documents::from([(
            test.clone(),
            OpenDocument {
                uri: uri(&test).unwrap(),
                document: Document::new(2, "fun check() i32 { lib::amount() }\n".into()),
            },
        )]);
        let updated = session
            .workspace_index(&declaration, &changed, &folders, &cancel)
            .unwrap();
        assert!(!Arc::ptr_eq(&updated, &index));
        let entry_for = |index: &crate::workspace::WorkspaceIndex, path: &Path| {
            let path = normalized(path);
            index
                .entries
                .iter()
                .find(|entry| entry.request.check.entry_path.as_str() == path)
                .unwrap()
                .clone()
        };
        assert!(Arc::ptr_eq(
            &entry_for(&index, &declaration),
            &entry_for(&updated, &declaration)
        ));
        assert!(!Arc::ptr_eq(
            &entry_for(&index, &test),
            &entry_for(&updated, &test)
        ));
        assert_eq!(
            updated
                .references(&analysis, &declaration, position, false, &cancel)
                .unwrap()
                .len(),
            1
        );
        let closed = session
            .workspace_index(&declaration, &documents, &folders, &cancel)
            .unwrap();
        assert!(Arc::ptr_eq(
            &entry_for(&index, &declaration),
            &entry_for(&closed, &declaration)
        ));
        assert!(!Arc::ptr_eq(
            &entry_for(&updated, &test),
            &entry_for(&closed, &test)
        ));
        assert_eq!(
            closed
                .references(&analysis, &declaration, position, false, &cancel)
                .unwrap(),
            references,
        );
        let overlays = Documents::from([(
            declaration.clone(),
            OpenDocument {
                uri: uri(&declaration).unwrap(),
                document: Document::new(3, format!("// Unsaved comment\n{source}")),
            },
        )]);
        let dependent = session
            .workspace_index(&declaration, &overlays, &folders, &cancel)
            .unwrap();
        for (old, new) in closed.entries.iter().zip(&dependent.entries) {
            assert!(!Arc::ptr_eq(old, new));
        }
        let mut open = overlays;
        open.insert(test.clone(), changed[&test].clone());
        let symbols = session
            .index_workspace(None, &open, &folders, &cancel)
            .unwrap();
        for path in [&declaration, &test] {
            let references = session
                .workspace_index(path, &open, &folders, &cancel)
                .unwrap();
            assert!(Arc::ptr_eq(&symbols, &references));
        }
        assert_eq!(std::fs::read_to_string(&test).unwrap(), test_source);
        assert_eq!(std::fs::read_to_string(&declaration).unwrap(), source);
    }

    #[test]
    fn workspace_index_updates_when_a_standalone_entry_is_closed() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-workspace-standalone-coverage");
        let path = root.join("standalone.nia");
        let text = "pub fun standaloneSymbol() i32 { 42 }\n";
        std::fs::write(&path, text).unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        let open = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri(&path).unwrap(),
                document: Document::new(1, text.into()),
            },
        )]);
        let indexed = session.index_workspace(None, &open, &[], &cancel).unwrap();
        assert_eq!(
            indexed.symbols("standaloneSymbol", &cancel).unwrap().len(),
            1
        );
        let closed = session
            .index_workspace(None, &Documents::new(), &[], &cancel)
            .unwrap();
        assert!(!Arc::ptr_eq(&indexed, &closed));
        assert!(
            closed
                .symbols("standaloneSymbol", &cancel)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rename_rejects_capture_even_when_the_rewritten_program_compiles() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-rename-capture");
        let entry = root.join("root.nia");
        let source = "fun compute() i32 { let first = 1; { let second = 2; first + second } }\n";
        std::fs::write(&entry, source).unwrap();
        let documents = Documents::new();
        let analysis = test_session().analyze(&documents, &entry).unwrap();
        assert_eq!(analysis.first_error(), None);
        let request = |name| crate::rename::Rename {
            path: &entry,
            position: Position::new(0, 25),
            new_name: name,
            folders: &[],
            versioned: false,
            resource_rename: false,
        };
        let cancel = Cancellation::default();
        let result = test_session().rename(&analysis, &documents, request("second"), &cancel);
        assert!(result.unwrap_err().contains("change name resolution"));
        let edit = test_session()
            .rename(&analysis, &documents, request("value"), &cancel)
            .unwrap();
        assert_eq!(edit.changes.unwrap()[&uri(&entry).unwrap()].len(), 2);
    }

    #[test]
    fn compiler_queries_follow_unsaved_cross_module_changes() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-cross-module");
        let main = root.join("main.nia");
        let child = root.join("math.nia");
        let main_text =
            "module math;\nfun f() i32 {\n    let local = math::amount();\n    local\n}\n";
        let child_text = "pub fun amount() i32 { 42 }\n";
        std::fs::write(&main, main_text).unwrap();
        std::fs::write(&child, child_text).unwrap();
        let mut documents: Documents = [(&main, main_text), (&child, child_text)]
            .into_iter()
            .map(|(path, text)| {
                (
                    path.clone(),
                    OpenDocument {
                        uri: uri(path).unwrap(),
                        document: Document::new(1, text.to_owned()),
                    },
                )
            })
            .collect();
        let mut session = test_session();
        let first = session.analyze(&documents, &main).unwrap();
        assert!(
            first
                .diagnostics(&main, &documents[&main].document)
                .is_empty()
        );
        let imported = Position::new(2, 25);
        let target = first.definition(&main, imported).unwrap();
        assert_eq!(target.uri, documents[&child].uri);
        assert_eq!(target.range.start, Position::new(0, 8));
        assert_eq!(first.references(&main, imported, true).len(), 2);
        assert!(first.hover(&main, imported).is_some());
        let local = first.definition(&main, Position::new(3, 4)).unwrap();
        assert_eq!(local.range.start, Position::new(2, 8));

        documents.get_mut(&child).unwrap().document =
            Document::new(2, "\npub fun amount() bool { true }\n".into());
        let edited = session.analyze(&documents, &main).unwrap();
        assert!(
            !edited
                .diagnostics(&main, &documents[&main].document)
                .is_empty()
        );

        documents.remove(&child);
        let restored = session.analyze(&documents, &main).unwrap();
        assert!(
            restored
                .diagnostics(&main, &documents[&main].document)
                .is_empty()
        );
        assert_eq!(restored.definition(&main, imported), Some(target));
    }

    #[test]
    fn workspace_members_resolve_inherited_and_package_local_aliases() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-workspace");
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write(
            "nia.toml",
            "[workspace]\nmembers = [\"app\", \"middle\", \"leaf\"]\n\
             [workspace.package]\nversion = \"0.1.0\"\n\
             [workspace.dependencies]\ndep = { path = \"middle\" }\n",
        );
        write(
            "app/nia.toml",
            "[package]\nname = \"app\"\nversion.workspace = true\n\
             [library]\npath = \"root.nia\"\n\
             [[test]]\nname = \"suite\"\npath = \"tests/root.nia\"\n\
             [dependencies]\ndep.workspace = true\n\
             [dev-dependencies]\nfixture = { path = \"../leaf\" }\n",
        );
        write(
            "middle/nia.toml",
            "[package]\nname = \"middle\"\nversion.workspace = true\n\
             [library]\npath = \"root.nia\"\n\
             [dependencies]\ndep = { path = \"../leaf\" }\n",
        );
        write(
            "leaf/nia.toml",
            "[package]\nname = \"leaf\"\nversion.workspace = true\n\
             [library]\npath = \"root.nia\"\n",
        );
        let app_source = "fun run() i32 { dep::amount() }\n";
        let middle_source = "pub fun amount() i32 { dep::leaf_amount() }\n";
        let app = write("app/root.nia", app_source);
        let middle = write("middle/root.nia", middle_source);
        let leaf = write("leaf/root.nia", "pub fun leaf_amount() i32 { 42 }\n");
        write("app/tests/root.nia", "module checks;\n");
        let test_source = "fun check() i32 { fixture::leaf_amount() }\n";
        let test = write("app/tests/checks.nia", test_source);
        let mut documents: Documents = [
            (&app, app_source),
            (&middle, middle_source),
            (&test, test_source),
        ]
        .into_iter()
        .map(|(path, text)| {
            (
                path.clone(),
                OpenDocument {
                    uri: uri(path).unwrap(),
                    document: Document::new(1, text.to_owned()),
                },
            )
        })
        .collect();
        let mut session = test_session();
        let analysis = session.analyze(&documents, &app).unwrap();
        for (source, position, target) in [
            (&app, Position::new(0, 23), &middle),
            (&middle, Position::new(0, 29), &leaf),
        ] {
            let diagnostics = analysis.diagnostics(source, &documents[source].document);
            assert!(diagnostics.is_empty(), "{source:?}: {diagnostics:?}");
            let definition = analysis.definition(source, position).unwrap();
            assert_eq!(definition.uri, uri(target).unwrap());
        }
        let tests = session.analyze(&documents, &test).unwrap();
        assert!(
            tests
                .diagnostics(&test, &documents[&test].document)
                .is_empty()
        );
        assert_eq!(
            tests.definition(&test, Position::new(0, 30)).unwrap().uri,
            uri(&leaf).unwrap()
        );

        documents.get_mut(&middle).unwrap().document =
            Document::new(2, "pub fun amount() bool { true }\n".into());
        let changed = session.analyze(&documents, &app).unwrap();
        assert!(
            !changed
                .diagnostics(&app, &documents[&app].document)
                .is_empty()
        );
        documents.remove(&middle);
        let restored = session.analyze(&documents, &app).unwrap();
        assert!(
            restored
                .diagnostics(&app, &documents[&app].document)
                .is_empty()
        );
        assert!(!root.join("nia.lock").exists());
        assert!(!root.join("build").exists());
    }

    #[test]
    fn opening_a_standalone_child_uses_its_declared_module_tree() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-standalone-module-tree");
        let program = root.join("program.nia");
        let api = root.join("api.nia");
        let nested = root.join("api/leaf.nia");
        std::fs::create_dir(root.join("api")).unwrap();
        std::fs::write(&program, "module api; pub(root) fun seed() i32 { 7 }").unwrap();
        std::fs::write(&api, "module leaf; pub(root) fun count() i32 { 1 }").unwrap();
        let source = "pub fun amount() i32 { root::seed() + super::count() }";
        std::fs::write(&nested, source).unwrap();
        let documents = Documents::from([(
            nested.clone(),
            OpenDocument {
                uri: uri(&nested).unwrap(),
                document: Document::new(1, source.to_owned()),
            },
        )]);
        let mut session = test_session();
        let analysis = session.analyze(&documents, &nested).unwrap();
        assert_eq!(
            analysis.request.check.entry_path.as_str(),
            normalized(&program)
        );
        assert_eq!(analysis.first_error(), None);
        let cancel = Cancellation::default();
        let index = session
            .index_workspace(None, &documents, &[root.to_path_buf()], &cancel)
            .unwrap();
        assert_eq!(index.entries.len(), 1);
        assert_eq!(
            index.entries[0].request.check.entry_path.as_str(),
            normalized(&program)
        );
    }

    #[test]
    fn workspace_discovery_keeps_other_packages_when_a_folder_cannot_be_read() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-inaccessible-workspace-folder");
        let app = root.join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(
            app.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
        )
        .unwrap();
        let entry = app.join("root.nia");
        std::fs::write(&entry, "pub struct Available {}\n").unwrap();
        let unavailable = root.join("unavailable");
        std::fs::write(&unavailable, "").unwrap();
        let cancel = Cancellation::default();
        let index = test_session()
            .index_workspace(None, &Documents::new(), &[unavailable, app], &cancel)
            .unwrap();
        assert_eq!(index.symbols("Available", &cancel).unwrap().len(), 1);
        assert!(
            index
                .configuration_problem_for(&normalized(&entry))
                .is_none()
        );
        assert!(
            index
                .reference_coverage_warning(&normalized(&entry))
                .unwrap()
                .contains("unavailable")
        );
    }

    #[test]
    fn workspace_symbols_search_unopened_packages_and_use_active_buffer_declarations() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-symbols");
        std::fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\"app\", \"other\"]\n",
        )
        .unwrap();
        let other = root.join("other");
        let other_entry = other.join("root.nia");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(
            other.join("nia.toml"),
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
        )
        .unwrap();
        std::fs::write(&other_entry, "pub struct Other {}\n").unwrap();
        let app = root.join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(
            app.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
        )
        .unwrap();
        std::fs::write(app.join("root.nia"), "pub module types;\n").unwrap();
        let path = app.join("types.nia");
        std::fs::write(
            &path,
            "pub struct DiskValue {}\n@[release] pub struct Hidden {}\n",
        )
        .unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        let folders = [root.to_path_buf()];
        let symbol_index = session
            .workspace_symbols(&Documents::new(), &folders, &cancel)
            .unwrap();
        assert_eq!(session.retained_compilation_entries(), 0);
        assert!(
            symbol_index
                .entries
                .iter()
                .all(|entry| entry.bindings.is_empty())
        );
        let symbols = symbol_index
            .symbols("APP::types::DiskValue", &cancel)
            .unwrap();
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].location.uri, uri(&path).unwrap());
        assert_eq!(symbols[0].kind, lsp_types::SymbolKind::STRUCT);
        assert!(symbol_index.symbols("Hidden", &cancel).unwrap().is_empty());
        let index = session
            .index_workspace(None, &Documents::new(), &folders, &cancel)
            .unwrap();

        let other_entry = normalized(&other_entry);
        let cached_other = index
            .entries
            .iter()
            .find(|entry| entry.request.check.entry_path.as_str() == other_entry)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        session.reload_changed_sources(&BTreeSet::from([path.clone()]));
        let deleted = session
            .index_workspace(None, &Documents::new(), &folders, &cancel)
            .unwrap();
        assert!(deleted.symbols("DiskValue", &cancel).unwrap().is_empty());
        assert!(
            deleted
                .reference_coverage_warning(&normalized(&path))
                .is_some()
        );
        assert!(
            deleted
                .entries
                .iter()
                .any(|entry| Arc::ptr_eq(entry, cached_other))
        );

        std::fs::write(&path, "pub struct NewValue {}\n").unwrap();
        session.reload_changed_sources(&BTreeSet::from([path.clone()]));
        let created = session
            .index_workspace(None, &Documents::new(), &folders, &cancel)
            .unwrap();
        assert_eq!(created.symbols("NewValue", &cancel).unwrap().len(), 1);
        assert!(
            created
                .reference_coverage_warning(&normalized(&path))
                .is_none()
        );
        assert!(
            created
                .entries
                .iter()
                .any(|entry| Arc::ptr_eq(entry, cached_other))
        );

        let documents = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri(&path).unwrap(),
                document: Document::new(1, "pub struct BufferValue {}\n".into()),
            },
        )]);
        let index = session
            .index_workspace(None, &documents, &folders, &cancel)
            .unwrap();
        assert!(index.symbols("NewValue", &cancel).unwrap().is_empty());
        assert_eq!(
            index.symbols("BufferValue", &cancel).unwrap()[0]
                .location
                .uri,
            uri(&path).unwrap()
        );

        std::fs::write(
            other.join("nia.toml"),
            concat!(
                "[package]\nname = \"other\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
                "[dependencies]\napp = { path = \"../app\" }\n",
            ),
        )
        .unwrap();
        std::fs::write(&other_entry, "pub using app::types::BufferValue;\n").unwrap();
        session.reload();
        let index = session
            .index_workspace(None, &documents, &folders, &cancel)
            .unwrap();
        assert!(
            index
                .entries
                .iter()
                .all(|entry| matches!(entry.coverage, crate::workspace::Coverage::Complete))
        );
        for query in ["BufferValue", "app::types::BufferValue"] {
            let symbols = index.symbols(query, &cancel).unwrap();
            assert_eq!(symbols.len(), 1);
            assert_eq!(symbols[0].location.uri, uri(&path).unwrap());
            assert_eq!(symbols[0].container_name.as_deref(), Some("app::types"));
        }
    }

    #[test]
    fn highlights_resolve_imported_symbols_and_nested_generic_types() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-highlights");
        let main = root.join("main.nia");
        let child = root.join("shapes.nia");
        let source = concat!(
            "module shapes;\n",
            "using root::shapes::Boxed as Imported;\n",
            "using root::shapes::amount as imported_amount;\n",
            "fun combine[T](value: Imported[T], count: i32) i32 {\n",
            "    let callback = imported_amount;\n",
            "    count + callback()\n",
            "}\n",
        );
        std::fs::write(&main, source).unwrap();
        std::fs::write(
            &child,
            "pub struct Boxed[T] { item: T }\npub fun amount() i32 { 1 }\n",
        )
        .unwrap();
        let mut documents = Documents::new();
        documents.insert(
            main.clone(),
            OpenDocument {
                uri: uri(&main).unwrap(),
                document: Document::new(1, source.into()),
            },
        );
        let analysis = test_session().analyze(&documents, &main).unwrap();
        let diagnostics = analysis.diagnostics(&main, &documents[&main].document);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let resolved = analysis.semantic_highlights(&main);
        for (name, kind) in [
            ("Imported", Kind::Struct),
            ("T", Kind::TypeParameter),
            ("imported_amount", Kind::Function),
            ("count", Kind::Parameter),
            ("callback", Kind::Variable),
        ] {
            let start = source.rfind(name).unwrap();
            assert_eq!(
                resolved.get(&Span::new(start, start + name.len())),
                Some(&Class::new(kind)),
                "{name}"
            );
        }
        let target = analysis.definition(&main, Position::new(3, 25)).unwrap();
        assert_eq!(target.uri, uri(&child).unwrap());
        assert_eq!(target.range.start, Position::new(0, 11));
        let references = analysis.references(&child, target.range.start, true);
        assert_eq!(references.len(), 4);
        for column in [20, 29] {
            assert_eq!(
                analysis.definition(&main, Position::new(1, column)),
                Some(target.clone())
            );
        }
        assert!(
            references
                .iter()
                .any(|reference| reference.uri == uri(&main).unwrap()
                    && reference.range.start == Position::new(3, 22))
        );
    }

    #[test]
    fn publication_matches_navigation_after_edits_and_cancellation() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-publication");
        let entry = root.join("root.nia");
        let active = root.join("active.nia");
        let measurements = root.join("api/measurements.nia");
        std::fs::create_dir(root.join("api")).unwrap();
        for (path, source) in [
            (
                root.join("nia.toml"),
                "[package]\nname = \"publication\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
            ),
            (entry, "module active;\nmodule api;\n"),
            (
                root.join("api.nia"),
                "/// Measurement helpers.\npub module measurements;\npub using root::api::measurements::distance as span;\n",
            ),
            (
                measurements.clone(),
                "pub struct Reading { value: i32 }\npub fun distance() i32 { 1 }\n",
            ),
        ] {
            std::fs::write(path, source).unwrap();
        }
        let source = concat!(
            "using root::api as facade;\n",
            "using root::api::{span as measure};\n",
            "fun width() i32 { _ = \"\u{1f600}\"; facade::measurements::distance() + measure() }\n",
            "fun read(reading: facade::measurements::Reading) i32 { reading.value }\n",
        );
        std::fs::write(&active, source).unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        let mut previous = None;
        for (version, source) in [
            (1, source.to_owned()),
            (2, format!("// shifted declarations\n{source}")),
            (3, format!("{source}fun incomplete() i32 {{ facade::\n")),
        ] {
            let documents = Documents::from([(
                active.clone(),
                OpenDocument {
                    uri: uri(&active).unwrap(),
                    document: Document::new(version, source.clone()),
                },
            )]);
            let publication = session
                .analyze_publication(
                    &documents,
                    &active,
                    &cancel,
                    previous
                        .as_ref()
                        .map(|(revision, analysis)| (*revision, analysis)),
                )
                .unwrap();
            assert!(!publication.supports_navigation());
            assert_eq!(publication.files.len(), 1);
            let revision = session.source_revision();
            let cached = Some((revision, &publication));
            let canceled = Cancellation::default();
            canceled.cancel();
            assert!(
                session
                    .analyze_editor_snapshot(&documents, &active, &canceled, cached)
                    .is_err()
            );
            let reused = session
                .analyze_publication(&documents, &active, &cancel, cached)
                .unwrap();
            assert!(Arc::ptr_eq(&publication, &reused));
            let full = session
                .analyze_editor_snapshot(&documents, &active, &cancel, cached)
                .unwrap();
            assert!(full.supports_navigation());
            assert!(Arc::ptr_eq(&full.diagnostics, &publication.diagnostics));
            let other = session
                .analyze_publication(&documents, &measurements, &cancel, cached)
                .unwrap();
            assert!(Arc::ptr_eq(&other.diagnostics, &publication.diagnostics));
            assert!(other.file(&measurements).is_some());
            assert!(other.file(&active).is_none());
            assert_eq!(session.source_revision(), revision);
            assert_eq!(session.drivers.borrow().len(), 1);

            let document = &documents[&active].document;
            let diagnostics = publication.diagnostics(&active, document);
            assert_eq!(diagnostics, full.diagnostics(&active, document));
            assert_eq!(diagnostics.is_empty(), version < 3, "{diagnostics:?}");
            let resolved = publication.semantic_highlights(&active);
            assert_eq!(resolved, full.semantic_highlights(&active));
            assert_eq!(
                document.semantic_tokens(Some(&resolved), None).data,
                document
                    .semantic_tokens(Some(&full.semantic_highlights(&active)), None)
                    .data,
            );
            let offset = source.find("measure()").unwrap() + 1;
            let position = document.lines.position(&source, offset);
            let definition = full.definition(&active, position);
            for name in [
                "measure()",
                "reading.value",
                "value }",
                "measurements::distance",
            ] {
                let position = document.lines.position(&source, source.find(name).unwrap());
                assert_eq!(
                    publication.definition(&active, position),
                    full.definition(&active, position),
                    "{name}"
                );
                assert_eq!(
                    publication.type_definition(&active, position),
                    full.type_definition(&active, position),
                    "{name}"
                );
                assert_eq!(
                    publication.document_highlights(&active, position),
                    full.document_highlights(&active, position),
                    "{name}"
                );
                assert_eq!(
                    publication.hover(&active, position),
                    full.hover(&active, position),
                    "{name}"
                );
            }
            if version < 3 {
                let module = source.find("measurements::distance").unwrap();
                let hover = publication
                    .hover(&active, document.lines.position(&source, module))
                    .unwrap();
                assert_eq!(
                    serde_json::to_value(hover.contents).unwrap()[1],
                    "Measurement helpers."
                );
                assert_eq!(definition.unwrap().uri, uri(&measurements).unwrap());
                let field_use = document
                    .lines
                    .position(&source, source.find("value }").unwrap());
                assert_eq!(
                    publication.definition(&active, field_use).unwrap().uri,
                    uri(&measurements).unwrap()
                );
                let receiver = document
                    .lines
                    .position(&source, source.find("reading.value").unwrap());
                assert_eq!(
                    publication.type_definition(&active, receiver).unwrap()[0].uri,
                    uri(&measurements).unwrap()
                );
            } else {
                let fresh = test_session().analyze(&documents, &active).unwrap();
                assert_eq!(definition, fresh.definition(&active, position));
            }
            previous = Some((revision, full));
        }
    }

    #[test]
    fn method_references_use_the_callee_token_even_when_the_receiver_has_the_same_name() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-method-references");
        let entry = root.join("main.nia");
        let source = concat!(
            "struct Counter { value: i32 }\n",
            "extend Counter { fun read[T](&self, value: T) T { value } }\n",
            "fun main(read: Counter) i32 { read.read[i32](read.value) }\n",
        );
        let documents: Documents = [(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]
        .into_iter()
        .collect();
        let mut session = test_session();
        let cancel = Cancellation::default();
        session
            .install_analysis_sources(&documents, Some(&cancel))
            .unwrap();
        let method = Position::new(2, 35);
        let (focused, _) = session
            .method_definition(&documents, &entry, method, &cancel)
            .expect("resolve the method from its enclosing body");
        let analysis = session.analyze(&documents, &entry).unwrap();
        assert!(
            analysis
                .diagnostics(&entry, &documents[&entry].document)
                .is_empty()
        );
        let target = analysis.definition(&entry, method).unwrap();
        assert_eq!(focused, target);
        assert_eq!(target.range.start, Position::new(1, 21));
        assert_eq!(
            analysis
                .definition(&entry, Position::new(2, 30))
                .unwrap()
                .range
                .start,
            Position::new(2, 9)
        );
        let highlights = analysis.document_highlights(&entry, method).unwrap();
        assert_eq!(
            highlights
                .iter()
                .map(|highlight| highlight.range.start)
                .collect::<Vec<_>>(),
            [Position::new(1, 21), Position::new(2, 35)]
        );
        let argument = source.find("(read.value)").unwrap() + 1;
        let lines = &documents[&entry].document.lines;
        let range = lines.range(source, Span::new(argument, argument + 1));
        let hints = analysis
            .inlay_hints(&entry, range, &Cancellation::default())
            .unwrap();
        let [hint] = hints.as_slice() else {
            panic!("expected a hint for the explicit argument");
        };
        assert_eq!(hint.position, range.start);
        assert!(matches!(&hint.label, lsp_types::InlayHintLabel::String(name) if name == "value:"));
    }

    #[test]
    fn inlay_hints_show_types_of_unannotated_binding_patterns() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-inferred-hints");
        let path = root.join("main.nia");
        let source = concat!(
            "struct Boxed[T] { item: T }\n",
            "fun make() Boxed[i32] { .{ item: 1 } }\n",
            "fun inspect() () {\n",
            "    let value = make();\n",
            "    let (number, flag) = (3i32, true);\n",
            "    let explicit: i32 = number;\n",
            "    _ = (value, flag, explicit);\n",
            "}\n",
            "struct Mixed[N: usize, T, Enabled: bool] { item: T }\n",
            "fun mixed() Mixed[3, i32, true] { .{ item: 1 } }\n",
            "fun hints() () {\n",
            "    let mixed_value = mixed();\n",
            "    let callback = &mixed;\n",
            "    let next = \\value: i32 -> value + 1;\n",
            "    _ = (mixed_value, callback, next);\n",
            "}\n",
        );
        let document = Document::new(1, source.into());
        let documents = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri(&path).unwrap(),
                document: document.clone(),
            },
        )]);
        let analysis = test_session().analyze(&documents, &path).unwrap();
        assert_eq!(analysis.first_error(), None);
        let range = document.lines.range(source, Span::new(0, source.len()));
        let hints = analysis
            .inlay_hints(&path, range, &Cancellation::default())
            .unwrap();
        let labels: Vec<_> = hints
            .into_iter()
            .filter_map(|hint| {
                if let lsp_types::InlayHintLabel::String(label) = hint.label {
                    Some((hint.position, hint.kind, label))
                } else {
                    None
                }
            })
            .collect();
        let hint = |line, column, label: &str| {
            (
                Position::new(line, column),
                Some(lsp_types::InlayHintKind::TYPE),
                label.into(),
            )
        };
        assert_eq!(
            labels,
            [
                hint(3, 13, ": Boxed[i32]"),
                hint(4, 15, ": i32"),
                hint(4, 21, ": bool"),
                hint(11, 19, ": Mixed[3, i32, true]"),
                hint(12, 16, ": &fun() Mixed[3, i32, true]"),
                hint(13, 12, ": closure(i32) i32"),
            ]
        );
    }

    #[test]
    fn navigation_resolves_locals_in_const_only_function_bodies() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-const-local-navigation");
        let entry = root.join("root.nia");
        let source = concat!(
            "const fun count() usize {\n",
            "    let mut total: usize = 0;\n",
            "    while total < 10 { total += 1; }\n",
            "    let result = total;\n",
            "    result\n",
            "}\n",
            "const value: usize = count();\n",
            "pub fun main() i32 { value as i32 }\n",
        );
        std::fs::write(&entry, source).unwrap();
        let analysis = test_session().analyze(&Documents::new(), &entry).unwrap();
        for (line, character, name, declaration) in [(2, 11, "total", 1), (4, 6, "result", 3)] {
            let position = Position::new(line, character);
            let location = analysis
                .definition(&entry, position)
                .unwrap_or_else(|| panic!("missing `{name}`"));
            assert_eq!(location.range.start.line, declaration);
            let hover = analysis.hover(&entry, position).unwrap();
            assert!(
                matches!(hover.contents, lsp_types::HoverContents::Scalar(lsp_types::MarkedString::LanguageString(text)) if text.value == format!("{name}: usize")),
                "{name}"
            );
        }
    }

    #[test]
    fn hover_describes_local_types_and_multiline_declarations() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-hover-declarations");
        let entry = root.join("root.nia");
        let source = "/// Stored pair.\npub struct Pair[\n    T,\n] { x: T }\nfun read() i32 { let answer = 42; answer }";
        std::fs::write(&entry, source).unwrap();
        let checked = test_session().analyze(&Documents::new(), &entry).unwrap();
        let hover = |offset| {
            checked
                .hover(&entry, Lines::new(source).position(source, offset))
                .unwrap()
                .contents
        };
        let pair = serde_json::to_value(hover(source.find("Pair").unwrap())).unwrap();
        assert!(
            pair[0]["value"]
                .as_str()
                .unwrap()
                .contains("Pair[\n    T,\n]")
        );
        assert_eq!(pair[1], "Stored pair.");
        let local = serde_json::to_value(hover(source.rfind("answer").unwrap())).unwrap();
        assert_eq!(local["value"], "answer: i32");
    }

    #[test]
    fn hover_and_signature_help_show_standard_library_documentation() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-standard-library-documentation");
        let entry = root.join("root.nia");
        let source = concat!(
            "fun inspect(values: &std::ArrayList[i32], index: usize) ?&i32 {\n",
            "    values.get(index)\n",
            "}\n",
        );
        std::fs::write(&entry, source).unwrap();
        let analysis = test_session().analyze(&Documents::new(), &entry).unwrap();

        let hover_offset = source.find("get(index)").unwrap();
        let hover = serde_json::to_value(
            analysis
                .hover(&entry, Lines::new(source).position(source, hover_offset))
                .unwrap()
                .contents,
        )
        .unwrap();
        assert_eq!(
            hover[1],
            "Returns the element at `index`, or `null` when it is out of bounds."
        );

        let call_position =
            Lines::new(source).position(source, source.find("get(index").unwrap() + 4);
        let help = analysis
            .signature_help(&entry, call_position)
            .expect("standard library method should provide signature help");
        assert_eq!(
            help.signatures[0].documentation,
            Some(lsp_types::Documentation::String(
                "Returns the element at `index`, or `null` when it is out of bounds.".into(),
            )),
        );
    }

    #[test]
    fn hover_shows_the_current_value_of_imported_constants() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-hover-const-values");
        let entry = root.join("root.nia");
        let limits = root.join("limits.nia");
        let source = "module limits;\nusing root::limits::{limit, enabled};\nfun read() i32 { if enabled { limit } else { 0 } }";
        let original =
            "/// Upper limit.\npub const limit: i32 = 2 * 21;\npub const enabled: bool = 1 < 2;";
        std::fs::write(&entry, source).unwrap();
        std::fs::write(&limits, original).unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        for (version, replacement, value) in [
            (1, original.to_owned(), Some("Evaluates to `42`")),
            (2, original.replace("21", "20"), Some("Evaluates to `40`")),
            (3, original.replace("2 * 21", "missing"), None),
        ] {
            let documents = Documents::from([(
                limits.clone(),
                OpenDocument {
                    uri: uri(&limits).unwrap(),
                    document: Document::new(version, replacement),
                },
            )]);
            let checked = session
                .analyze_publication(&documents, &entry, &cancel, None)
                .unwrap();
            let hover = |name| {
                let offset = source.rfind(name).unwrap();
                serde_json::to_value(
                    checked
                        .hover(&entry, Lines::new(source).position(source, offset))
                        .unwrap()
                        .contents,
                )
                .unwrap()
            };
            let limit = hover("limit");
            assert_eq!(limit[1], value.unwrap_or("Upper limit."));
            if value.is_some() {
                assert_eq!(limit[2], "Upper limit.");
            }
            assert_eq!(hover("enabled")[1], "Evaluates to `true`");
        }
    }

    #[test]
    fn completion_uses_package_and_expected_type_while_typing() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-while-typing");
        let dep = root.join("lib");
        std::fs::create_dir(&dep).unwrap();
        let manifest = "[package]\nname=\"pkg\"\nversion=\"0.1.0\"\n[library]\npath=\"root.nia\"\n";
        std::fs::write(dep.join("nia.toml"), manifest).unwrap();
        std::fs::write(
            root.join("nia.toml"),
            format!(
                "{}[dependencies]\nmeasure = {{ path = \"lib\" }}\n",
                manifest.replace("pkg", "app")
            ),
        )
        .unwrap();
        std::fs::write(dep.join("root.nia"), "pub struct Pair {}\nextend Pair { pub fun init() Pair { .{} } fun internal() Pair { .{} } }\npub enum Mode { Fast, Slow }\npub enum Other { False }\npub fun twice(x:i32) i32 { x+x }\n").unwrap();
        let entry = root.join("root.nia");
        std::fs::write(&entry, "").unwrap();
        let mut session = test_session();
        let mut probe = test_session();
        let cancel = Cancellation::default();
        for (marked, expected) in [
            ("using s|", vec!["std"]),
            ("using mea|", vec!["measure"]),
            ("fun f() () { _ = measure::Pair::|; }", vec!["init"]),
            ("fun f() () { _ = measure::Pair::in|; }", vec!["init"]),
            (
                "using measure::Pair as P; fun f() () { _ = P::|; }",
                vec!["init"],
            ),
            (
                "using measure::Mode; fun f() Mode { .| }",
                vec!["Fast", "Slow"],
            ),
            (
                "using measure::Pair; fun f() Pair { let p: Pair = .|\n p }",
                vec!["init"],
            ),
            (
                "using std::mem; fun f() mem::PageAllocator { .in|() }",
                vec!["init"],
            ),
            (
                "using measure::Mode; fun f(x:Mode) i32 { match x { .F| => 1, _ => 0, } }",
                vec!["Fast"],
            ),
            ("fun f[N:usize](x:[i32;N]) usize { N| }", vec!["N"]),
            ("fun f() () { let x = twi| }", vec!["twice"]),
        ] {
            let cursor = marked.find('|').unwrap();
            let source = marked.replace('|', "");
            let document = Document::new(1, source.clone());
            let position = document.lines.position(&source, cursor);
            let documents = Documents::from([(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]);
            let full = session.analyze(&documents, &entry).unwrap();
            let items = probe
                .complete(&full, &documents, &entry, position, &cancel)
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.label.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{marked}"
            );
            for item in items {
                let Some(lsp_types::CompletionTextEdit::Edit(ref edit)) = item.item.text_edit
                else {
                    panic!("missing edit for {marked}")
                };
                assert_eq!(edit.range.end, position, "{marked}");
                if item.item.label == "twice" {
                    assert_eq!(
                        item.item.additional_text_edits.unwrap()[0].new_text,
                        "using measure::twice;\n\n"
                    );
                }
            }
        }
    }

    #[test]
    fn qualified_completion_loads_only_public_namespace_routes() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-public-namespace");
        let entry = root.join("root.nia");
        let header = "using std::io;\nusing std::process;\nfun f() () { _ = ";
        std::fs::write(&entry, "").unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        for (marked, expected) in [
            ("using std::|", "io"),
            ("using std::i|", "io"),
            ("using std::io::d|", "debug"),
            ("io::|; }", "debug"),
            ("process::ex|; }", "exit"),
        ] {
            let (before, after) = marked.split_once('|').unwrap();
            let header = if before.starts_with("using ") {
                ""
            } else {
                header
            };
            let document = Document::new(1, format!("{header}{before}{after}"));
            let position = document
                .lines
                .position(&document.text, header.len() + before.len());
            let documents = Documents::from([(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]);
            let items = session
                .complete_names(&documents, &entry, position, &cancel)
                .unwrap()
                .unwrap_or_default();
            let item = items
                .iter()
                .find(|item| item.label == expected)
                .unwrap_or_else(|| panic!("{marked}: {items:?}"));
            if expected == "debug" {
                assert!(
                    item.detail
                        .as_ref()
                        .is_some_and(|detail| detail.contains("fun debug"))
                );
                // The function is offered once; the package-private module
                // that defines it is not offered at all.
                assert_eq!(items.iter().filter(|item| item.label == "debug").count(), 1);
                assert!(!items.iter().any(|item| item.label == "debug_output"));
            }
        }
    }

    #[test]
    fn type_completion_includes_primitive_types_without_imports() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-primitive-type-completion");
        let entry = root.join("root.nia");
        let source = "fun f() () { let value: i }";
        std::fs::write(&entry, source).unwrap();
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(1, source.to_owned()),
            },
        )]);
        let analysis = test_session().analyze(&documents, &entry).unwrap();
        let cursor = source.find("i }").unwrap() + 1;
        let position = documents[&entry].document.lines.position(source, cursor);
        let items = analysis.complete(&entry, position).unwrap();
        let integer_types = items
            .iter()
            .filter(|item| item.label.starts_with('i'))
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(integer_types, ["i128", "i16", "i32", "i64", "i8", "isize"]);
        assert!(
            items
                .iter()
                .all(|item| { item.item.kind == Some(CompletionItemKind::CLASS) })
        );
    }

    #[test]
    fn completion_keeps_the_parsed_part_of_an_incomplete_statement() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-incomplete-statement");
        let entry = root.join("root.nia");
        std::fs::write(&entry, "").unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        for (marked, expected) in [
            ("let n = v.|\n    !()", "size"),
            ("defer v.s|\n    !()", "size"),
            ("_ = match v.s|", "size"),
            ("for x in v.s|", "size"),
            ("_ = match choice { .| };", "One"),
        ] {
            let header = concat!(
                "struct Value { size: i32 }\n",
                "enum Choice { One, Two }\n",
                "fun f(v: Value, choice: Choice) () {\n    ",
            );
            let (before, after) = marked.split_once('|').unwrap();
            let source = format!("{header}{before}{after}\n}}");
            let offset = header.len() + before.len();
            let document = Document::new(1, source);
            let member = MemberCompletion::at(&document.text, offset).unwrap();
            let documents = Documents::from([(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]);
            let items = session
                .complete_members(&documents, &entry, &member, None, &cancel)
                .unwrap_or_default();
            assert!(
                items.iter().any(|item| item.label == expected),
                "{marked}: {items:?}"
            );
        }
    }

    #[test]
    fn member_completion_discovers_trait_methods_from_the_receiver_package() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-iterable");
        let entry = root.join("root.nia");
        std::fs::write(&entry, "").unwrap();
        let head = "fun f(m: std::TreeMap[i32, i32]) () { for item in m.i";
        let document = Document::new(1, format!("{head} }}"));
        let member = MemberCompletion::at(&document.text, head.len()).unwrap();
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document,
            },
        )]);
        let items = test_session()
            .complete_members(&documents, &entry, &member, None, &Cancellation::default())
            .unwrap_or_default();
        assert!(items.iter().any(|item| item.label == "iter"), "{items:?}");
        assert!(
            !items.iter().any(|item| item.label == "iterMut"),
            "{items:?}"
        );
    }

    #[test]
    fn completion_lists_unwritten_initializer_fields() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-initializer-fields");
        let entry = root.join("root.nia");
        std::fs::write(&entry, "").unwrap();
        let mut session = test_session();
        let cancel = Cancellation::default();
        let header = "struct Point { x: i32, y: i32 }\nfun f(value: i32) Point { ";
        for (marked, expected) in [
            ("Point { | }", &["x", "y"][..]),
            ("Point { x: 1, y| }", &["y"][..]),
            (".{ |, y: 1 }", &["x"][..]),
            ("Point { x: va|, y: 1 }", &["value"][..]),
        ] {
            let (before, after) = marked.split_once('|').unwrap();
            let document = Document::new(1, format!("{header}{before}{after} }}"));
            let position = document
                .lines
                .position(&document.text, header.len() + before.len());
            let documents = Documents::from([(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]);
            let items = session
                .complete_names(&documents, &entry, position, &cancel)
                .unwrap()
                .unwrap();
            let labels = items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>();
            assert_eq!(labels, expected, "{marked}");
        }
    }

    #[test]
    fn namespace_lookup_follows_block_imports_even_when_a_binding_failed() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-namespace-block-imports");
        let entry = root.join("root.nia");
        let source = concat!(
            "module api; module palette;\n",
            "enum Shade { Old }\n",
            "fun use_color() () { using root::palette::Tone as Shade; _ = Shade::New; }\n",
            "fun broken() () { using root::palette::missing as api; _ = api::fallback(); }\n",
            "fun valid() () { _ = api::fallback(); }\n",
            "fun bad_group() () { using root::missing::{api::{fallback}}; }\n",
        );
        std::fs::write(&entry, source).unwrap();
        std::fs::write(root.join("api.nia"), "pub fun fallback() () {}").unwrap();
        std::fs::write(root.join("palette.nia"), "pub enum Tone { New }").unwrap();
        let analysis = test_session().analyze(&Documents::new(), &entry).unwrap();
        let file = analysis.file(&entry).unwrap();
        let names = |offset, name: &str| {
            analysis
                .names(file, offset, &[name])
                .unwrap()
                .into_iter()
                .map(|item| item.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(source.find("Shade::").unwrap(), "Shade"), ["New"]);
        let broken = source.find("api::fallback").unwrap();
        let valid = source.rfind("api::fallback").unwrap();
        assert!(names(broken, "api").is_empty());
        assert!(analysis.symbol_at_offset(file, broken).is_none());
        assert!(names(valid, "api").iter().any(|name| name == "fallback"));
        assert!(matches!(
            analysis.symbol_at_offset(file, valid),
            Some(Symbol::Module(_))
        ));
        let nested = source.find("api::{").unwrap();
        assert!(analysis.symbol_at_offset(file, nested).is_none());
    }

    #[test]
    fn completion_observes_the_compilers_lexical_scopes() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-compiler-lexical-scopes");
        let entry = root.join("root.nia");
        std::fs::write(&entry, "").unwrap();
        let mut session = test_session();
        let mut probe = test_session();
        for (marked, expected) in [
            ("fun f() () { let prior=1; let x=pr|; }", Some("prior")),
            ("fun f() () { let later=la|; }", None),
            ("fun f() () { let prior=1; let x=pr| }", Some("prior")),
            ("fun f() () { let prior=1; { let x=pr|", Some("prior")),
            (
                "fun f() () { static number:i32=1; let x=\\arg -> nu|; }",
                Some("number"),
            ),
            (
                "fun f(shown:i32) () { let x=\\[shown] arg -> sh|; }",
                Some("shown"),
            ),
            ("fun f(hidden:i32) () { let x=\\arg -> hi|; }", None),
            (
                "fun f(xs:[i32;2]) () { for value in xs { _ = va|; } }",
                Some("value"),
            ),
            (
                "enum E { One(i32) } fun f(x:E) i32 { match x { .One(inner) => inn|, } }",
                Some("inner"),
            ),
        ] {
            let cursor = marked.find('|').unwrap();
            let source = marked.replace('|', "");
            let document = Document::new(1, source.clone());
            let position = document.lines.position(&source, cursor);
            let documents = Documents::from([(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]);
            let full = session.analyze(&documents, &entry).unwrap();
            let items = probe
                .complete(
                    &full,
                    &documents,
                    &entry,
                    position,
                    &Cancellation::default(),
                )
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.label.as_str())
                    .collect::<Vec<_>>(),
                expected.into_iter().collect::<Vec<_>>(),
                "{marked}"
            );
        }
    }

    #[test]
    fn qualified_completions_use_the_named_type() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-qualified-members");
        let entry = root.join("root.nia");
        for (qualifier, expected) in [("Pair", "init"), ("Mode", "Fast")] {
            let source = format!(
                "struct Pair {{}}\nextend Pair {{ fun init() Pair {{ .{{}} }} }}\nenum Mode {{ Fast }}\nfun read() () {{ _ = {qualifier}::; }}"
            );
            std::fs::write(&entry, &source).unwrap();
            let document = Document::new(1, source.clone());
            let position = document
                .lines
                .position(&source, source.rfind("::").unwrap() + 2);
            let documents = [(
                entry.clone(),
                OpenDocument {
                    uri: uri(&entry).unwrap(),
                    document,
                },
            )]
            .into_iter()
            .collect();
            let checked = test_session().analyze(&documents, &entry).unwrap();
            let items = test_session()
                .complete(
                    &checked,
                    &documents,
                    &entry,
                    position,
                    &Cancellation::default(),
                )
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.label.as_str())
                    .collect::<Vec<_>>(),
                [expected]
            );
        }
    }

    #[test]
    fn member_completion_describes_a_provider_loaded_during_lookup() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-lazy-method-description");
        let app = root.join("app");
        let dependency = root.join("dep");
        let entry = app.join("root.nia");
        let provider = dependency.join("facade/providers.nia");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(dependency.join("facade")).unwrap();
        std::fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = ['app', 'dep']\n",
        )
        .unwrap();
        std::fs::write(
            app.join("nia.toml"),
            "[package]\nname = 'app'\nversion = '0.1.0'\n[library]\npath = 'root.nia'\n[dependencies]\ndep = { path = '../dep' }\n",
        )
        .unwrap();
        std::fs::write(
            dependency.join("nia.toml"),
            "[package]\nname = 'dep'\nversion = '0.1.0'\n[library]\npath = 'root.nia'\n",
        )
        .unwrap();
        std::fs::write(dependency.join("root.nia"), "pub module facade;\n").unwrap();
        std::fs::write(
            dependency.join("facade.nia"),
            "pub(root) module providers;\npub(root) module types;\npub using self::providers;\npub using types::Widget;\n",
        )
        .unwrap();
        std::fs::write(
            dependency.join("facade/types.nia"),
            "pub struct Widget {}\n",
        )
        .unwrap();
        std::fs::write(
            &provider,
            "using root::facade::types;\nextend types::Widget {\n    /// Returns the widget score.\n    pub fun score(&self) i32 { 42 }\n}\n",
        )
        .unwrap();
        let source = concat!(
            "using dep::facade;\n",
            "fun read(value: facade::Widget) i32 { value.sco }\n",
        );
        std::fs::write(&entry, source).unwrap();
        let documents = Documents::new();
        let cancel = Cancellation::default();
        let analysis = test_session()
            .analyze_mode(
                &documents,
                &entry,
                Some(&cancel),
                AnalysisMode::Declarations(None),
                None,
            )
            .unwrap();
        let provider_path = normalized(&provider);
        assert!(analysis.graph.module_id_for_path(&provider_path).is_none());
        let file = analysis.file(&entry).unwrap();
        let cursor = source.find("value.sco").unwrap() + "value.sco".len();
        let member = MemberCompletion::at(source, cursor).unwrap();
        let items = analysis
            .receiver_members(file, member.receiver(file).unwrap(), "sco", &cancel)
            .unwrap();
        assert!(
            analysis
                .db
                .module_graph()
                .unwrap()
                .module_id_for_path(&provider_path)
                .is_some()
        );
        let item = items.iter().find(|item| item.label == "score").unwrap();
        assert_eq!(item.detail.as_deref(), Some("fun score(&self) i32"));
        assert_eq!(
            item.label_details
                .as_ref()
                .and_then(|label| label.detail.as_deref()),
            Some("()"),
        );
        assert_eq!(
            item.documentation(),
            Some(lsp_types::Documentation::String(
                "Returns the widget score.".into(),
            )),
        );
    }

    #[test]
    fn member_completion_uses_closure_constraints_after_the_receiver() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-member-closure-context");
        let entry = root.join("root.nia");
        let source = r#"struct Widget {}
extend Widget { fun read(&self) i32 { 42 } }
fun apply(callback: &Fun(Widget) i32, value: Widget) i32 { callback(value) }
fun main() i32 {
    let inspect = \value -> {
        { _ = value.re; };
        0
    };
    apply(&inspect, Widget {})
}
"#;
        std::fs::write(&entry, source).unwrap();
        let documents = Documents::from([(
            entry.clone(),
            OpenDocument {
                uri: uri(&entry).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]);
        let cursor = source.find("value.re").unwrap() + "value.re".len();
        let member = MemberCompletion::at(source, cursor).unwrap();
        let items = test_session()
            .complete_members(&documents, &entry, &member, None, &Cancellation::default())
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "read");
    }

    #[test]
    fn type_definition_visits_each_named_component_once() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-composite-type");
        let entry = root.join("root.nia");
        let source = "enum Err { Bad }\nstruct Point {}\nfun read(value: Err!(&[Point], Point)) () { _ = value; }\n";
        std::fs::write(&entry, source).unwrap();
        let checked = test_session().analyze(&Documents::new(), &entry).unwrap();
        assert_eq!(checked.first_error(), None);
        let at = Lines::new(source).position(source, source.rfind("value").unwrap());
        let targets = checked.type_definition(&entry, at).unwrap();
        assert_eq!(
            targets
                .iter()
                .map(|location| location.range.start)
                .collect::<Vec<_>>(),
            vec![Position::new(0, 5), Position::new(1, 7)]
        );
    }

    #[test]
    fn receiver_fields_complete_in_unsaved_buffers_and_link_to_the_right_declaration() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-fields");
        let main = root.join("main.nia");
        let types = root.join("shapes.nia");
        std::fs::write(
            &types,
            concat!(
                "pub struct Point {\n",
                "    width: i32,\n",
                "    /// Weight in grams.\n",
                "    weight: i32,\n",
                "}\n",
                "pub struct Other { width: i32 }\n",
            ),
        )
        .unwrap();
        let source = concat!(
            "module shapes;\n",
            "fun measure(p: &shapes::Point, other: shapes::Other) i32 {\n",
            "    _ = other.width;\n",
            "    p.width\n",
            "}\n",
        );
        std::fs::write(&main, source).unwrap();
        let mut documents = [(
            main.clone(),
            OpenDocument {
                uri: uri(&main).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]
        .into_iter()
        .collect::<Documents>();
        let mut session = test_session();
        let mut probe = test_session();
        let checked = session.analyze(&documents, &main).unwrap();
        assert!(
            checked
                .diagnostics(&main, &documents[&main].document)
                .is_empty()
        );
        let target = checked.definition(&main, Position::new(3, 8)).unwrap();
        assert_eq!(target.uri, uri(&types).unwrap());
        assert_eq!(target.range.start, Position::new(1, 4));
        for position in [Position::new(1, 12), Position::new(3, 4)] {
            let target = &checked.type_definition(&main, position).unwrap()[0];
            assert_eq!(target.uri, uri(&types).unwrap());
            assert_eq!(target.range.start, Position::new(0, 11));
        }
        assert!(
            checked
                .type_definition(&main, Position::new(3, 8))
                .is_none()
        );
        let references = checked.references(&main, Position::new(3, 8), true);
        assert_eq!(references.len(), 2);
        assert!(references.contains(&target));
        assert!(
            references
                .iter()
                .any(|reference| reference.range.start == Position::new(3, 6))
        );

        for (version, typed, cursor) in [(2, "", 6), (3, "weXX", 8)] {
            let text = source.replace("p.width", &format!("p.{typed}"));
            documents.get_mut(&main).unwrap().document = Document::new(version, text);
            let checked = session.analyze(&documents, &main).unwrap();
            let completion = probe
                .complete(
                    &checked,
                    &documents,
                    &main,
                    Position::new(3, cursor),
                    &Cancellation::default(),
                )
                .unwrap();
            let labels: Vec<_> = completion.iter().map(|item| item.label.as_str()).collect();
            let expected: &[&str] = if typed.is_empty() {
                &["weight", "width"]
            } else {
                &["weight"]
            };
            assert_eq!(labels, expected, "{typed:?}");
            assert_eq!(completion[0].detail.as_deref(), Some("weight: i32"));
            assert_eq!(
                completion[0].documentation(),
                Some(lsp_types::Documentation::String("Weight in grams.".into()))
            );
            let Some(lsp_types::CompletionTextEdit::Edit(edit)) = &completion[0].text_edit else {
                panic!("expected replacement edit");
            };
            assert_eq!(edit.range.start, Position::new(3, 6));
            assert_eq!(edit.range.end, Position::new(3, 6 + typed.len() as u32));
        }
        assert_eq!(std::fs::read_to_string(&main).unwrap(), source);
    }

    #[test]
    fn receiver_fields_complete_after_an_inferred_projection() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-field-projection");
        let main = root.join("main.nia");
        let mut session = test_session();
        let mut probe = test_session();
        for (version, receiver, expected) in [
            (1, "shape.point", &["width"][..]),
            (2, "shape.pair", &["0", "1"][..]),
        ] {
            let source = format!(
                "struct Point {{ width: i32 }}\nstruct Shape {{ point: Point, pair: (i32, i32) }}\n\
                 fun inspect(shape: Shape) {{ _ = {receiver}.; }}\n"
            );
            let column = source.lines().nth(2).unwrap().find(".;").unwrap() as u32 + 1;
            let documents = [(
                main.clone(),
                OpenDocument {
                    uri: uri(&main).unwrap(),
                    document: Document::new(version, source),
                },
            )]
            .into_iter()
            .collect::<Documents>();
            let analysis = session.analyze(&documents, &main).unwrap();
            let items = probe
                .complete(
                    &analysis,
                    &documents,
                    &main,
                    Position::new(2, column),
                    &Cancellation::default(),
                )
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.label.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn receiver_methods_follow_visibility_mutability_and_trait_bounds() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-receiver-methods");
        let main = root.join("main.nia");
        std::fs::write(
            root.join("counters.nia"),
            concat!(
                "pub struct Counter { value: i32 }\n",
                "pub trait Scored { fun score(&self) i32; }\n",
                "extend Counter : Scored { fun score(&self) i32 { self.value } }\n",
                "extend Counter {\n",
                "    /// Reads the counter plus an offset.\n",
                "    pub fun read(&self, extra: i32) i32 { self.value + extra }\n",
                "    pub fun reset(&mut self) { self.value = 0; }\n",
                "    pub fun isEmpty(&self) bool { self.value == 0 }\n",
                "    pub fun create() i32 { 0 }\n",
                "    fun hidden(&self) i32 { self.value }\n",
                "}\n",
                "pub struct Other {}\n",
                "extend Other { pub fun unrelated(&self) {} }\n",
            ),
        )
        .unwrap();
        let mut session = test_session();
        let mut probe = test_session();
        for (line, suffix, prefix, expected) in [
            (
                "fun inspect(value: &counters::Counter) { _ = value.",
                "",
                0,
                &[
                    ("isEmpty", CompletionItemKind::METHOD),
                    ("read", CompletionItemKind::METHOD),
                    ("score", CompletionItemKind::METHOD),
                    ("value", CompletionItemKind::FIELD),
                ][..],
            ),
            (
                "fun inspect(value: &mut counters::Counter) { _ = value.",
                "reXX",
                2,
                &[
                    ("read", CompletionItemKind::METHOD),
                    ("reset", CompletionItemKind::METHOD),
                ][..],
            ),
            (
                "fun inspect(value: &counters::Counter) { _ = value.",
                "is",
                2,
                &[("isEmpty", CompletionItemKind::METHOD)][..],
            ),
            (
                "fun inspect[T](value: T) where T: counters::Scored { _ = value.",
                "",
                0,
                &[("score", CompletionItemKind::METHOD)][..],
            ),
            ("fun inspect[T](value: T) { _ = value.", "", 0, &[][..]),
        ] {
            let source = format!("module counters;\n{line}{suffix}; }}\n");
            let documents = [(
                main.clone(),
                OpenDocument {
                    uri: uri(&main).unwrap(),
                    document: Document::new(1, source),
                },
            )]
            .into_iter()
            .collect();
            let analysis = session.analyze(&documents, &main).unwrap();
            let items = probe
                .complete(
                    &analysis,
                    &documents,
                    &main,
                    Position::new(1, line.len() as u32 + prefix),
                    &Cancellation::default(),
                )
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|item| (item.label.as_str(), item.kind.unwrap()))
                    .collect::<Vec<_>>(),
                expected,
                "{line}{suffix}"
            );
            if let Some(read) = items.iter().find(|item| item.label == "read") {
                assert_eq!(
                    read.detail.as_deref(),
                    Some("fun read(&self, extra: i32) i32")
                );
                assert_eq!(
                    read.documentation(),
                    Some(lsp_types::Documentation::String(
                        "Reads the counter plus an offset.".into(),
                    ))
                );
            }
            if let Some(score) = items.iter().find(|item| item.label == "score") {
                assert_eq!(score.detail.as_deref(), Some("fun score(&self) i32"));
            }
        }
    }

    #[test]
    fn type_completions_filter_values_and_include_generic_parameters() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-type-completion");
        let entry = root.join("root.nia");
        let text = concat!(
            "struct LocalRecord {}\n",
            "fun LocalFunction() i32 { 0 }\n",
            "fun run[LocalType, LocalSize: usize](LocalValue: i32, value: Loc) () {}\n",
        );
        std::fs::write(&entry, text).unwrap();
        let analysis = test_session().analyze(&Documents::new(), &entry).unwrap();
        let offset = text.find("Loc)").unwrap() + "Loc".len();
        let position = analysis
            .file(&entry)
            .unwrap()
            .lines
            .range(text, Span::new(offset, offset))
            .start;
        let items = analysis.complete(&entry, position).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| (item.label.as_str(), item.kind))
                .collect::<Vec<_>>(),
            [
                ("LocalRecord", Some(CompletionItemKind::STRUCT)),
                ("LocalType", Some(CompletionItemKind::TYPE_PARAMETER)),
            ],
        );
    }

    #[test]
    fn completion_offers_verified_imports_from_distinct_visible_declarations() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-import");
        let main = root.join("main.nia");
        let alpha = root.join("alpha.nia");
        let beta = root.join("beta.nia");
        let source = "// SPDX-License-Identifier: GPL-3.0-or-later\r\n\r\n// Alpha module\r\nmodule alpha;\r\nmodule beta;\r\nfun example() i32 { weig }\r\n";
        let visible = "pub fun weight() i32 { 1 }\n";
        let hidden = "fun weight() i32 { 2 }\n";
        std::fs::write(&main, source).unwrap();
        std::fs::write(&alpha, visible).unwrap();
        std::fs::write(&beta, hidden).unwrap();
        let mut documents = Documents::from([(
            main.clone(),
            OpenDocument {
                uri: uri(&main).unwrap(),
                document: Document::new(1, source.to_owned()),
            },
        )]);
        let mut session = test_session();
        let mut probe = test_session();
        let cancel = Cancellation::default();
        let cursor = Position::new(5, 24);
        assert_eq!(
            session
                .complete_names(&documents, &main, cursor, &cancel)
                .unwrap(),
            None
        );
        let full = session.analyze(&documents, &main).unwrap();
        let items = probe
            .complete(&full, &documents, &main, cursor, &cancel)
            .unwrap();
        let [item] = items.as_slice() else {
            panic!("expected one verified import completion, got {items:?}");
        };
        assert_eq!(item.label, "weight");
        let edit = &item.additional_text_edits.as_ref().unwrap()[0];
        let insertion = Position::new(2, 0);
        assert_eq!(edit.range, lsp_types::Range::new(insertion, insertion));
        assert_eq!(edit.new_text, "using root::alpha::weight;\r\n\r\n");

        documents.insert(
            beta.clone(),
            OpenDocument {
                uri: uri(&beta).unwrap(),
                document: Document::new(2, visible.to_owned()),
            },
        );
        assert_eq!(
            session
                .complete_names(&documents, &main, cursor, &cancel)
                .unwrap(),
            None
        );
        let full = session.analyze(&documents, &main).unwrap();
        let items = probe
            .complete(&full, &documents, &main, cursor, &cancel)
            .unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item
                    .label_details
                    .as_ref()
                    .unwrap()
                    .description
                    .as_deref()
                    .unwrap())
                .collect::<Vec<_>>(),
            ["root::alpha::weight", "root::beta::weight"],
        );
    }

    #[test]
    fn completion_finds_reexports_through_declared_dependency_aliases() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-completion-dependency");
        let dep = root.join("dep");
        std::fs::create_dir(&dep).unwrap();
        std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n[dependencies]\nmeasure = { path = \"dep\" }\n",
        ).unwrap();
        std::fs::write(
            dep.join("nia.toml"),
            "[package]\nname = \"math\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
        )
        .unwrap();
        std::fs::write(
            dep.join("root.nia"),
            "module units;\npub module extensions;\npub using root::units::distance as span;\npub struct Marker {}\n",
        )
        .unwrap();
        std::fs::write(
            dep.join("units.nia"),
            "/// Measures a span.\npub fun distance() i32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(
            dep.join("extensions.nia"),
            concat!(
                "extend i32 { pub fun lengthUnits(&self) i32 { self.* } pub fun lengthBase(&self) i32 { self.* } }\n",
                "extend bool { pub fun lengthOther(&self) bool { self.* } }\n",
            ),
        )
        .unwrap();
        let main = root.join("root.nia");
        let source = "fun run(marker: measure::Marker) i32 { _ = marker; spa() }\n";
        std::fs::write(&main, source).unwrap();
        let documents = Documents::from([(
            main.clone(),
            OpenDocument {
                uri: uri(&main).unwrap(),
                document: Document::new(1, source.into()),
            },
        )]);
        let cursor = Position::new(0, (source.find("spa()").unwrap() + 3) as u32);
        let cancel = Cancellation::default();
        let mut session = test_session();
        assert!(
            session
                .complete_names(&documents, &main, cursor, &cancel)
                .unwrap()
                .is_none()
        );
        let full = session.analyze(&documents, &main).unwrap();
        let mut probe = test_session();
        let items = probe
            .complete(&full, &documents, &main, cursor, &cancel)
            .unwrap();
        let [item] = items.as_slice() else {
            panic!("expected one dependency import, got {items:?}");
        };
        assert_eq!(item.label, "span");
        assert_eq!(item.detail.as_deref(), Some("fun distance() i32"));
        assert_eq!(
            item.documentation(),
            Some(lsp_types::Documentation::String("Measures a span.".into()))
        );
        assert_eq!(
            item.additional_text_edits.as_ref().unwrap()[0].new_text,
            "using measure::span;\n\n",
        );

        let source = "fun run() i32 { spa() }\n";
        let mut unloaded = documents;
        unloaded.get_mut(&main).unwrap().document = Document::new(2, source.into());
        let cursor = Position::new(0, (source.find("spa()").unwrap() + 3) as u32);
        let full = session.analyze(&unloaded, &main).unwrap();
        let module = full.file(&main).unwrap().module;
        assert!(
            full.graph.package_aliases(module).all(|(alias, _)| {
                full.db.source_symbol_text(alias).as_deref() != Some("measure")
            })
        );
        let items = probe
            .complete(&full, &unloaded, &main, cursor, &cancel)
            .unwrap();
        let [item] = items.as_slice() else {
            panic!("expected one dependency import, got {items:?}");
        };
        assert_eq!(item.label, "span");
        assert_eq!(item.detail.as_deref(), Some("fun distance() i32"));
        assert_eq!(
            item.documentation(),
            Some(lsp_types::Documentation::String("Measures a span.".into()))
        );
        assert_eq!(
            item.additional_text_edits.as_ref().unwrap()[0].new_text,
            "using measure::span;\n\n"
        );

        let source = "fun run(value: i32) i32 { value.lengthUn() }\n";
        unloaded.get_mut(&main).unwrap().document = Document::new(3, source.into());
        let full = session.analyze(&unloaded, &main).unwrap();
        assert!(full.file(&dep.join("extensions.nia")).is_none());
        let cursor = Position::new(0, (source.find("lengthUn").unwrap() + 8) as u32);
        let items = probe
            .complete(&full, &unloaded, &main, cursor, &cancel)
            .unwrap();
        let [item] = items.as_slice() else {
            panic!("expected one extension import, got {items:?}");
        };
        assert_eq!(item.label, "lengthUnits");
        assert_eq!(
            item.additional_text_edits.as_ref().unwrap()[0].new_text,
            "using measure::extensions;\n\n"
        );

        let source = "fun run(value: i32) i32 { value.length }\n";
        unloaded.get_mut(&main).unwrap().document = Document::new(4, source.into());
        let full = session.analyze(&unloaded, &main).unwrap();
        let cursor = Lines::new(source).position(source, source.find("length").unwrap() + 6);
        let items = probe
            .complete(&full, &unloaded, &main, cursor, &cancel)
            .unwrap();
        let mut names: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["lengthBase", "lengthUnits"]);
        assert!(items.iter().all(
            |item| item.additional_text_edits.as_ref().unwrap()[0].new_text
                == "using measure::extensions;\n\n"
        ));
    }

    #[test]
    fn navigation_survives_a_parse_error_in_another_function() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-navigation-with-broken-function");
        let main = root.join("main.nia");
        let methods = root.join("methods.nia");
        std::fs::write(
            &methods,
            "pub struct Reader {}\nextend Reader { pub fun read(&self) i32 { 42 } }",
        )
        .unwrap();
        let source = "module methods;\nfun broken(value: i32) { value.; }\nfun intact(reader: &methods::Reader) i32 { reader.read() }\n";
        std::fs::write(&main, source).unwrap();
        let analysis = test_session().analyze(&Documents::new(), &main).unwrap();
        let cursor = Lines::new(source).position(
            source,
            source.find("reader.read").unwrap() + "reader.r".len(),
        );
        let location = analysis
            .definition(&main, cursor)
            .expect("binding in the intact function");
        assert_eq!(location.uri, uri(&methods).unwrap());
        assert_eq!(location.range.start.line, 1);
        assert!(
            analysis
                .errors()
                .any(|error| error.diagnostic.code.def().stage
                    == nia_diagnostic::codes::DiagnosticStage::Parse)
        );
    }

    #[test]
    fn method_signature_help_checks_unfinished_calls() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-unfinished-method-signature");
        let main = root.join("main.nia");
        let preamble = concat!(
            "struct Reader {}\n",
            "extend Reader {\n",
            "    /// Reads a range.\n",
            "    fun read(&self, start: i32, end: i32) i32 { start + end }\n",
            "}\n",
            "fun run(reader: &Reader) i32 {\n",
            "    reader.read(",
        );
        let mut probe = test_session();
        for (index, (arguments, suffix, active)) in [("", ")", 0), ("1, ", ")", 1), ("1, ", "", 1)]
            .into_iter()
            .enumerate()
        {
            let text = format!("{preamble}{arguments}{suffix}\n}}\n");
            let document = Document::new(index as i32 + 1, text);
            let position = document
                .lines
                .position(&document.text, preamble.len() + arguments.len());
            let documents = Documents::from([(
                main.clone(),
                OpenDocument {
                    uri: uri(&main).unwrap(),
                    document,
                },
            )]);
            let help = probe
                .signature_help_at_call(&documents, &main, position, &Cancellation::default())
                .unwrap_or_else(|| {
                    panic!("signature for unfinished call {index}: {arguments:?} {suffix:?}")
                });
            assert_eq!(help.active_parameter, Some(active));
            assert_eq!(
                help.signatures[0].label,
                "fun read(&self, start: i32, end: i32) i32"
            );
            assert_eq!(
                help.signatures[0].documentation,
                Some(lsp_types::Documentation::String("Reads a range.".into()))
            );
        }
    }

    #[test]
    fn completion_and_signature_help_follow_the_current_buffer() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let root = test_dir("lsp-editing");
        let main = root.join("main.nia");
        let math = root.join("math.nia");
        std::fs::write(
            &math,
            concat!(
                "/// Adds two integers.\n",
                "/// The parameters are evaluated first.\n",
                "pub fun add(\n",
                "    a: i32,\n",
                "    b: i32,\n",
                ") i32 { a + b }\n",
                "fun hidden() i32 { 0 }\n",
            ),
        )
        .unwrap();
        let mut session = test_session();
        let buffer = |text: &str| {
            [(
                main.clone(),
                OpenDocument {
                    uri: uri(&main).unwrap(),
                    document: Document::new(1, text.to_owned()),
                },
            )]
            .into_iter()
            .collect()
        };
        let text = concat!(
            "module math;\n",
            "using root::math as calc;\n",
            "fun run(param: i32) i32 {\n",
            "    let prior = 1;\n",
            "    { let private = 2; _ = private; };\n",
            "    _ = priXX;\n",
            "    let later = 3;\n",
            "    param + prior + later\n",
            "}\n",
        );
        std::fs::write(&main, "module math;\n").unwrap();
        let analysis = session.analyze(&buffer(text), &main).unwrap();
        let file = analysis.file(&main).expect("main buffer in analysis");
        analysis.names(file, 0, &[]).expect("visible names of main");
        let completion = analysis.complete(&main, Position::new(5, 11)).unwrap();
        assert_eq!(
            completion
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["prior"]
        );
        let Some(lsp_types::CompletionTextEdit::Edit(edit)) = &completion[0].text_edit else {
            panic!("completion must replace the entire identifier");
        };
        assert_eq!(
            edit.range,
            lsp_types::Range::new(Position::new(5, 8), Position::new(5, 13))
        );

        let incomplete =
            "module math;\nfun run() i32 {\n    using root::math as calc;\n    calc::\n}\n";
        let documents = buffer(incomplete);
        let cursor = Position::new(3, 10);
        let completion = session
            .complete_names(&documents, &main, cursor, &Cancellation::default())
            .unwrap()
            .unwrap();
        let analysis = session.analyze(&documents, &main).unwrap();
        assert_eq!(analysis.complete(&main, cursor).as_ref(), Some(&completion));
        assert_eq!(
            completion
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["add"]
        );
        let signature = "fun add(\n    a: i32,\n    b: i32,\n) i32";
        let documentation = Some(lsp_types::Documentation::String(
            "Adds two integers.\nThe parameters are evaluated first.".into(),
        ));
        assert_eq!(completion[0].detail.as_deref(), Some(signature));
        assert_eq!(completion[0].documentation(), documentation);

        let incomplete =
            "module math;\nusing root::math as calc;\nfun run() i32 { calc::add((1, 2).0, \n";
        let analysis = session.analyze(&buffer(incomplete), &main).unwrap();
        let help = analysis
            .signature_help(&main, Position::new(2, 35))
            .unwrap();
        assert_eq!(help.active_parameter, Some(1));
        assert_eq!(help.signatures[0].label, signature);
        assert_eq!(help.signatures[0].documentation, documentation);
        let params = help.signatures[0].parameters.as_ref().unwrap();
        assert_eq!(
            params[1].label,
            lsp_types::ParameterLabel::Simple("b: i32".into())
        );
    }
}
