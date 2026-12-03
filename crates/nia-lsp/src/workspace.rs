// SPDX-License-Identifier: GPL-3.0-or-later
//! Compiler bindings with source identities that survive separate entry analyses.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use crate::structure::FlatSymbol;
use lsp_types::{CallHierarchyItem, Location, Position, Range, SymbolKind, Uri};
use nia_compiler_query::ProgramDiagnostic;
use nia_compiler_query::{SourceContentFingerprint, source_content_fingerprint};
use nia_span::Span;

use crate::{
    analysis::{
        Analysis, Documents, Session, Symbol, WorkspaceAnalysis, normalized,
        workspace_entry_parallelism,
    },
    document::Lines,
    editing::CallableDeclaration,
    project::{EditorRequest, Projects, WorkspaceRequests, declares_build_hook_in},
};

const MAX_SYMBOL_INDEX_PARALLELISM: usize = 24;

#[derive(Clone, Default)]
pub(crate) struct Cancellation(nia_query::CancellationToken);

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.0.cancel();
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        self.0.check().map_err(|error| error.to_string())
    }

    pub(crate) fn token(&self) -> &nia_query::CancellationToken {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Site {
    pub(crate) source: Arc<str>,
    pub(crate) span: Span,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Binding {
    pub(crate) declaration: Option<Site>,
    pub(crate) alias: Option<Site>,
}

pub(crate) type Bindings = BTreeMap<String, BTreeMap<Span, BTreeSet<Binding>>>;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CallHierarchyContext {
    pub(crate) anchor: Uri,
    pub(crate) revision: u64,
}

struct CallEdge {
    caller: Site,
    callee: Site,
    span: Span,
}

type CallRelations = HashMap<Site, BTreeMap<Site, BTreeSet<Span>>>;

#[derive(Default)]
struct CallIndex {
    incoming: CallRelations,
    outgoing: CallRelations,
}

pub(crate) struct Entry {
    pub(crate) request: EditorRequest,
    symbols_only: bool,
    frontend_snapshot: Mutex<Option<nia_loader_query::SourceFrontendSnapshot>>,
    pub(crate) bindings: Bindings,
    references: OnceLock<HashMap<Site, Vec<Site>>>,
    pub(crate) coverage: Coverage,
    pub(crate) embedded_resources: std::collections::HashSet<nia_source::EmbeddedResource>,
    inactive: BTreeMap<String, Arc<[Span]>>,
    unchecked_bodies: BTreeMap<String, Arc<[Span]>>,
    consulted_sources: Option<Arc<BTreeSet<String>>>,
    sources: BTreeMap<String, IndexedSource>,
    symbols: Vec<(Site, WorkspaceDeclaration)>,
    implementations: Vec<(Site, Site)>,
    module_declarations: Vec<(String, Site)>,
    calls: Vec<CallEdge>,
}

struct IndexedSource {
    uri: Uri,
    fingerprint: SourceContentFingerprint,
    build_hook: bool,
    text: Option<Arc<str>>,
}

pub(crate) enum Coverage {
    Complete,
    Partial(Vec<ProgramDiagnostic>),
    Unavailable(String),
}

impl Coverage {
    pub(crate) fn source_errors(&self) -> &[ProgramDiagnostic] {
        match self {
            Self::Partial(errors) => errors,
            _ => &[],
        }
    }

    fn problem(&self) -> Option<&str> {
        match self {
            Self::Complete => None,
            Self::Partial(errors) => errors.first().map(|item| item.diagnostic.summary.as_str()),
            Self::Unavailable(error) => Some(error),
        }
    }
}

pub(crate) struct WorkspaceIndex {
    pub(crate) entries: Vec<Arc<Entry>>,
    pub(crate) files: BTreeMap<String, (Uri, Arc<str>)>,
    pub(crate) configuration: Arc<WorkspaceRequests>,
    toolchain_sources: PathBuf,
    symbol_packages: OnceLock<HashMap<String, Option<String>>>,
    implementations: BTreeMap<Site, BTreeSet<Site>>,
    pub(crate) module_declarations: BTreeMap<String, BTreeSet<Site>>,
    calls: OnceLock<CallIndex>,
}

#[derive(Clone, Eq, PartialEq)]
enum WorkspaceIndexKind {
    Complete,
    Symbols,
    References { target: Site, name: String },
}

#[derive(Clone)]
pub(crate) struct WorkspaceSnapshot {
    state: WorkspaceIndexState,
    kind: WorkspaceIndexKind,
    frontend_snapshot: Option<nia_loader_query::SourceFrontendSnapshot>,
    configuration: Arc<WorkspaceRequests>,
    folders: Vec<PathBuf>,
    anchor: Option<String>,
    overlays: BTreeMap<String, Arc<str>>,
}

#[derive(Clone)]
enum WorkspaceIndexState {
    Complete(Arc<WorkspaceIndex>),
    Interrupted(Vec<Arc<Entry>>),
}

impl WorkspaceIndexState {
    fn index(&self) -> Option<&Arc<WorkspaceIndex>> {
        match self {
            Self::Complete(index) => Some(index),
            Self::Interrupted(_) => None,
        }
    }

    fn entries(&self) -> &[Arc<Entry>] {
        match self {
            Self::Complete(index) => &index.entries,
            Self::Interrupted(entries) => entries,
        }
    }
}

struct WorkspaceDeclaration {
    name: String,
    kind: SymbolKind,
    container: String,
    range: Range,
}

impl WorkspaceDeclaration {
    fn container_name<'a>(&'a self, package: Option<&'a str>) -> Cow<'a, str> {
        match package {
            Some(package) if self.container.is_empty() => Cow::Borrowed(package),
            Some(package) => Cow::Owned(format!("{package}::{}", self.container)),
            None => Cow::Borrowed(&self.container),
        }
    }
}

enum EntryKind {
    Declared,
    BuildCandidate,
    Standalone,
}

impl Session {
    pub(crate) fn workspace_index(
        &mut self,
        path: &Path,
        documents: &Documents,
        folders: &[PathBuf],
        cancel: &Cancellation,
    ) -> Result<Arc<WorkspaceIndex>, String> {
        self.index_workspace(Some(path), documents, folders, cancel)
    }

    pub(crate) fn verify_workspace_configuration(
        &mut self,
        documents: &Documents,
        cancel: &Cancellation,
    ) -> Result<(), String> {
        cancel.check()?;
        let snapshot = self
            .workspace_index
            .as_ref()
            .ok_or("Workspace index is unavailable")?;
        let current = Projects::default().workspace_requests(
            snapshot.anchor.as_deref().map(Path::new),
            documents,
            &snapshot.folders,
            &self.toolchain,
            cancel,
        );
        cancel.check()?;
        let problem = match current {
            Ok(current) if current == *snapshot.configuration => return Ok(()),
            Ok(current) => current.unavailable_plans.first().map_or_else(
                || "Workspace build configuration changed during rename".to_owned(),
                |(package, error)| {
                    format!(
                        "Cannot verify rename in package `{}` ({error})",
                        normalized(package)
                    )
                },
            ),
            Err(error) => format!("Cannot verify workspace build configuration ({error})"),
        };
        self.invalidate_workspace_configuration();
        Err(problem)
    }

    pub(crate) fn index_workspace(
        &mut self,
        path: Option<&Path>,
        documents: &Documents,
        folders: &[PathBuf],
        cancel: &Cancellation,
    ) -> Result<Arc<WorkspaceIndex>, String> {
        self.index_workspace_with(
            path,
            documents,
            folders,
            cancel,
            WorkspaceIndexKind::Complete,
            |session, requests| {
                session.analyze_workspace_entries(
                    requests,
                    cancel,
                    WorkspaceAnalysis::Index,
                    |request, analysis| Entry::new(request, analysis, cancel, false).map(Arc::new),
                )
            },
        )
    }

    pub(crate) fn workspace_symbols(
        &mut self,
        documents: &Documents,
        folders: &[PathBuf],
        cancel: &Cancellation,
    ) -> Result<Arc<WorkspaceIndex>, String> {
        self.index_workspace_with(
            None,
            documents,
            folders,
            cancel,
            WorkspaceIndexKind::Symbols,
            |session, requests| {
                session.analyze_workspace_entries(
                    requests,
                    cancel,
                    WorkspaceAnalysis::Symbols,
                    |request, analysis| Entry::new(request, analysis, cancel, true).map(Arc::new),
                )
            },
        )
    }

    pub(crate) fn workspace_references(
        &mut self,
        path: &Path,
        documents: &Documents,
        folders: &[PathBuf],
        target: Site,
        name: &str,
        cancel: &Cancellation,
    ) -> Result<Arc<WorkspaceIndex>, String> {
        self.index_workspace_with(
            Some(path),
            documents,
            folders,
            cancel,
            WorkspaceIndexKind::References {
                target,
                name: name.to_owned(),
            },
            |session, requests| {
                session.analyze_workspace_entries(
                    requests,
                    cancel,
                    WorkspaceAnalysis::Index,
                    |request, analysis| Entry::new(request, analysis, cancel, false).map(Arc::new),
                )
            },
        )
    }

    fn index_workspace_with(
        &mut self,
        path: Option<&Path>,
        documents: &Documents,
        folders: &[PathBuf],
        cancel: &Cancellation,
        kind: WorkspaceIndexKind,
        mut analyze: impl FnMut(&mut Self, Vec<EditorRequest>) -> Vec<Result<Arc<Entry>, String>>,
    ) -> Result<Arc<WorkspaceIndex>, String> {
        cancel.check()?;
        self.install_documents(documents)?;
        // Open documents already contribute their packages and standalone entries.
        let path = path.filter(|path| !documents.contains_key(*path));
        let anchor = path.map(normalized);
        let overlays: BTreeMap<_, _> = documents
            .iter()
            .map(|(path, open)| (normalized(path), open.document.text.clone()))
            .collect();
        let previous = self.workspace_index.clone();
        if let Some(previous) = &previous {
            self.changed_disk_sources
                .extend(crate::analysis::changed_embedded_paths(
                    previous
                        .state
                        .entries()
                        .iter()
                        .flat_map(|entry| &entry.embedded_resources),
                ));
        }
        if let Some(previous) = &previous
            && let Some(index) = previous.state.index()
            && (previous.kind == kind || previous.kind == WorkspaceIndexKind::Complete)
            && previous.folders == folders
            && previous.anchor == anchor
            && previous.overlays == overlays
            && self.changed_disk_sources.is_empty()
        {
            return Ok(index.clone());
        }
        let mut changed = self.changed_disk_sources.clone();
        let mut previous_entries = HashMap::<_, Vec<_>>::new();
        if let Some(previous) = &previous {
            for (path, old) in &previous.overlays {
                let unchanged = overlays.get(path).map_or_else(
                    || {
                        nia_source::read_source_text(Path::new(path))
                            .is_ok_and(|disk| disk == **old)
                    },
                    |open| open == old,
                );
                if !unchanged {
                    changed.insert(path.clone());
                }
            }
            for (path, text) in &overlays {
                if !previous.overlays.contains_key(path)
                    && !previous
                        .state
                        .entries()
                        .iter()
                        .find_map(|entry| entry.sources.get(path))
                        .is_some_and(|indexed| {
                            indexed.fingerprint == source_content_fingerprint(text)
                        })
                {
                    changed.insert(path.clone());
                }
            }
            for entry in previous.state.entries() {
                if entry.symbols_only && kind == WorkspaceIndexKind::Complete {
                    continue;
                }
                previous_entries
                    .entry(entry.request.check.entry_path.as_str())
                    .or_default()
                    .push(entry);
            }
        }
        let workspace = Arc::new(nia_timing::time_stage(
            crate::timing_mode(),
            nia_timing::TimingLevel::Summary,
            "lsp.workspace_discovery",
            || {
                self.projects
                    .workspace_requests(path, documents, folders, &self.toolchain, cancel)
            },
        )?);
        self.workspace_entry_capacity = documents
            .len()
            .max(crate::analysis::MIN_RETAINED_COMPILATION_ENTRIES)
            .min(workspace_entry_parallelism());
        let mut entries: Vec<Arc<Entry>> = Vec::new();
        let mut shared_frontend_snapshot = previous
            .as_ref()
            .and_then(|snapshot| snapshot.frontend_snapshot.clone());
        let mut reused = 0;
        let mut analyzed = 0;
        let mut request_list = workspace
            .entries
            .iter()
            .map(|request| (request, EntryKind::Declared))
            .chain(
                workspace
                    .build_candidates
                    .iter()
                    .map(|request| (request, EntryKind::BuildCandidate)),
            )
            .chain(
                workspace
                    .standalone
                    .iter()
                    .map(|request| (request, EntryKind::Standalone)),
            )
            .collect::<Vec<_>>();
        if let WorkspaceIndexKind::References { name, .. } = &kind {
            let mut candidates = Vec::new();
            let mut scanned = 0;
            let mut scanned_directories = HashMap::new();
            for (request, entry_kind) in request_list {
                cancel.check()?;
                scanned += 1;
                let may_contain = request_may_reference(
                    request,
                    name,
                    documents,
                    &mut scanned_directories,
                    cancel,
                );
                if may_contain {
                    candidates.push((request, entry_kind));
                }
            }
            if crate::timing_mode().enabled() {
                nia_timing::emit_counter(
                    "lsp.reference_candidate_entries",
                    candidates.len() as u64,
                );
                nia_timing::emit_counter("lsp.reference_scanned_entries", scanned as u64);
            }
            request_list = candidates;
        }
        let mut requests = request_list.into_iter().peekable();
        let reusable = |request: &EditorRequest| {
            previous_entries
                .get(request.check.entry_path.as_str())
                .into_iter()
                .flatten()
                .copied()
                .find(|entry| {
                    entry.request == *request
                        && (kind == WorkspaceIndexKind::Symbols || !entry.symbols_only)
                        && entry.consulted_sources.is_some()
                        && changed.iter().all(|path| !entry.depends_on(path))
                })
        };
        let collected = (|| {
            let batch_size = match kind {
                WorkspaceIndexKind::Complete | WorkspaceIndexKind::References { .. } => {
                    workspace_entry_parallelism()
                }
                WorkspaceIndexKind::Symbols => std::thread::available_parallelism()
                    .map_or(1, usize::from)
                    .min(MAX_SYMBOL_INDEX_PARALLELISM),
            };
            while let Some((_, EntryKind::Declared)) = requests.peek() {
                cancel.check()?;
                let mut batch = Vec::new();
                let mut pending = Vec::new();
                while pending.len() < batch_size
                    && let Some((_, EntryKind::Declared)) = requests.peek()
                {
                    let (request, _) = requests.next().expect("declared request");
                    if let Some(entry) = reusable(request) {
                        reused += 1;
                        batch.push(Some(Arc::clone(entry)));
                    } else {
                        pending.push(request.clone());
                        batch.push(None);
                    }
                }
                analyzed += pending.len() as u64;
                let mut results = nia_timing::time_stage(
                    crate::timing_mode(),
                    nia_timing::TimingLevel::Summary,
                    "lsp.workspace_entry_analysis",
                    || analyze(self, pending),
                )
                .into_iter();
                let mut error = None;
                let first_entry = entries.len();
                for entry in batch {
                    match entry.map_or_else(|| results.next().expect("one result per request"), Ok)
                    {
                        Ok(entry) => entries.push(entry),
                        Err(reason) => {
                            error.get_or_insert(reason);
                        }
                    }
                }
                merge_frontend_snapshots(&mut shared_frontend_snapshot, &entries[first_entry..]);
                if let Some(error) = error {
                    return Err(error);
                }
            }
            loop {
                cancel.check()?;
                let Some((request, kind)) = requests.next() else {
                    break;
                };
                let path = request.check.entry_path.as_str();
                if let Some(source) = entries.iter().find_map(|entry| entry.sources.get(path))
                    && (matches!(kind, EntryKind::Standalone) || !source.build_hook)
                {
                    continue;
                }
                let entry = if let Some(entry) = reusable(request) {
                    reused += 1;
                    Arc::clone(entry)
                } else {
                    analyzed += 1;
                    analyze(self, vec![request.clone()])
                        .pop()
                        .expect("one result per request")?
                };
                entries.push(entry);
                merge_frontend_snapshots(
                    &mut shared_frontend_snapshot,
                    &entries[entries.len() - 1..],
                );
            }
            Ok(())
        })();
        if crate::timing_mode().enabled() {
            nia_timing::emit_counter("lsp.workspace_entries_reused", reused);
            nia_timing::emit_counter("lsp.workspace_entries_analyzed", analyzed);
        }
        let remaining = collected.is_err().then(|| {
            let mut retained: HashSet<_> = entries.iter().map(Arc::as_ptr).collect();
            requests
                .filter_map(|(request, _)| {
                    reusable(request)
                        .filter(|entry| retained.insert(Arc::as_ptr(entry)))
                        .cloned()
                })
                .collect::<Vec<_>>()
        });
        let merged = collected.and_then(|()| {
            if let Some(index) = previous
                .as_ref()
                .and_then(|previous| previous.state.index())
                && index.configuration.editable == workspace.editable
                && index.configuration.managed == workspace.managed
                && index.configuration.unavailable_plans == workspace.unavailable_plans
                && index.configuration.package_errors == workspace.package_errors
                && index.configuration.incomplete_inputs == workspace.incomplete_inputs
                && index.configuration.package_names == workspace.package_names
                && index.configuration.declared_entries == workspace.declared_entries
                && previous.as_ref().is_some_and(|snapshot| {
                    snapshot.kind == kind || snapshot.kind == WorkspaceIndexKind::Complete
                })
                && index.entries.len() == entries.len()
                && index
                    .entries
                    .iter()
                    .zip(&entries)
                    .all(|(old, new)| Arc::ptr_eq(old, new))
            {
                if crate::timing_mode().enabled() {
                    nia_timing::emit_counter("lsp.workspace_index_reused", 1);
                }
                cancel.check()?;
                return Ok(index.clone());
            }
            let mut index = WorkspaceIndex {
                entries: Vec::new(),
                files: BTreeMap::new(),
                configuration: workspace.clone(),
                toolchain_sources: PathBuf::from(normalized(self.toolchain.resource_root())),
                symbol_packages: OnceLock::new(),
                implementations: BTreeMap::new(),
                module_declarations: BTreeMap::new(),
                calls: OnceLock::new(),
            };
            let mut sources = HashMap::new();
            for entry in &entries {
                index.merge(entry, &mut sources, cancel)?;
            }
            cancel.check()?;
            index.entries = std::mem::take(&mut entries);
            Ok(Arc::new(index))
        });
        let release_symbol_compilation =
            kind == WorkspaceIndexKind::Symbols && documents.is_empty();
        let state = match &merged {
            Ok(index) => WorkspaceIndexState::Complete(index.clone()),
            Err(_) if cancel.check().is_err() => {
                // Keep current entries that the canceled scan had yet to reach.
                // Only retain requests from this scan's workspace plan.
                entries.extend(remaining.into_iter().flatten());
                if entries.is_empty() {
                    return merged;
                }
                WorkspaceIndexState::Interrupted(entries)
            }
            Err(_) => return merged,
        };
        self.workspace_index = Some(WorkspaceSnapshot {
            state,
            kind,
            frontend_snapshot: merged
                .is_err()
                .then_some(shared_frontend_snapshot.clone())
                .flatten(),
            configuration: workspace,
            folders: folders.to_vec(),
            anchor,
            overlays,
        });
        if merged.is_ok() && !release_symbol_compilation {
            let capacity = self.workspace_entry_capacity;
            if let Some(snapshot) = shared_frontend_snapshot {
                self.retain_workspace_frontend_facts(capacity, [snapshot]);
            }
        } else if merged.is_ok() && release_symbol_compilation {
            self.release_workspace_compilation_state();
        }
        self.changed_disk_sources.clear();
        merged
    }
}

fn request_may_reference(
    request: &EditorRequest,
    name: &str,
    documents: &Documents,
    scanned_directories: &mut HashMap<PathBuf, bool>,
    cancel: &Cancellation,
) -> bool {
    // This is a conservative lexical superset. Full compiler bindings are
    // still built for every candidate and decide whether a token is a use.
    let entry = Path::new(request.check.entry_path.as_str());
    if source_has_reference_name(entry, name, documents, cancel) {
        return true;
    }
    for (_, source) in request.check.module_map.all_entries() {
        let source = Path::new(source.as_str());
        if source_has_reference_name(source, name, documents, cancel) {
            return true;
        }
        let Some(directory) = source.parent() else {
            continue;
        };
        let directory = PathBuf::from(normalized(directory));
        let contains = *scanned_directories
            .entry(directory.clone())
            .or_insert_with(|| directory_has_reference_name(&directory, name, documents, cancel));
        if contains {
            return true;
        }
    }
    false
}

fn directory_has_reference_name(
    root: &Path,
    name: &str,
    documents: &Documents,
    cancel: &Cancellation,
) -> bool {
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        if cancel.check().is_err() {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return true;
        };
        for entry in entries {
            if cancel.check().is_err() {
                return true;
            }
            let Ok(entry) = entry else {
                return true;
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                return true;
            };
            if kind.is_symlink() {
                return true;
            } else if kind.is_dir() {
                if matches!(entry.file_name().to_str(), Some(".git" | ".hg" | ".svn")) {
                    continue;
                }
                directories.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|extension| extension == "nia")
                && source_has_reference_name(&path, name, documents, cancel)
            {
                return true;
            }
        }
    }
    false
}

fn source_has_reference_name(
    source: &Path,
    name: &str,
    documents: &Documents,
    cancel: &Cancellation,
) -> bool {
    if cancel.check().is_err() {
        return true;
    }
    let path = PathBuf::from(normalized(source));
    let text = documents
        .get(&path)
        .map(|document| document.document.text.clone())
        .or_else(|| nia_source::read_source_text(&path).ok().map(Arc::from));
    let Some(text) = text else {
        return true;
    };
    nia_lexer::tokenize(&text).into_iter().any(|token| {
        token.kind == nia_lexer::TokenKind::Ident && &text[token.span.start..token.span.end] == name
    })
}

impl Entry {
    fn take_frontend_snapshot(&self) -> Option<nia_loader_query::SourceFrontendSnapshot> {
        self.frontend_snapshot
            .lock()
            .expect("workspace frontend snapshot lock poisoned")
            .take()
    }

    fn new(
        request: EditorRequest,
        analysis: Result<Analysis, String>,
        cancel: &Cancellation,
        symbols_only: bool,
    ) -> Result<Self, String> {
        cancel.check()?;
        let analysis = match analysis {
            Ok(analysis) => analysis,
            Err(error) => {
                return Ok(Self {
                    request,
                    symbols_only,
                    frontend_snapshot: Mutex::new(None),
                    coverage: Coverage::Unavailable(error),
                    embedded_resources: Default::default(),
                    inactive: BTreeMap::new(),
                    unchecked_bodies: BTreeMap::new(),
                    bindings: Bindings::new(),
                    references: OnceLock::new(),
                    consulted_sources: None,
                    sources: BTreeMap::new(),
                    symbols: Vec::new(),
                    implementations: Vec::new(),
                    module_declarations: Vec::new(),
                    calls: Vec::new(),
                });
            }
        };
        let diagnostics: Vec<_> = analysis.errors().cloned().collect();
        let coverage = if let Some(error) = diagnostics
            .iter()
            .find(|item| item.diagnostic.category() == nia_diagnostic::DiagnosticCategory::Internal)
        {
            Coverage::Unavailable(error.diagnostic.summary.clone())
        } else if diagnostics.is_empty() {
            Coverage::Complete
        } else {
            Coverage::Partial(diagnostics)
        };
        let bindings = if symbols_only {
            Bindings::new()
        } else {
            bindings(&analysis, cancel)?
        };
        let mut symbols = Vec::new();
        for (source, span, name, kind, container) in analysis.workspace_declarations() {
            cancel.check()?;
            let file = analysis
                .files
                .get(source)
                .ok_or_else(|| format!("missing source for workspace symbol `{name}`"))?;
            symbols.push((
                Site {
                    source: Arc::from(source),
                    span,
                },
                WorkspaceDeclaration {
                    name,
                    kind,
                    container,
                    range: file.lines.range(&file.text, span),
                },
            ));
        }
        let mut implementations = Vec::new();
        for (symbol, source, span) in analysis.workspace_implementations() {
            cancel.check()?;
            if let Some(target) = symbol_site(&analysis, symbol) {
                implementations.push((
                    target,
                    Site {
                        source: Arc::from(source),
                        span,
                    },
                ));
            }
        }
        let module_declarations = analysis
            .module_declarations()
            .map(|(module, source, span)| {
                (
                    module.to_owned(),
                    Site {
                        source: Arc::from(source),
                        span,
                    },
                )
            })
            .collect();
        let frontend_snapshot = analysis.frontend_snapshot().ok();
        let mut calls = Vec::new();
        if !symbols_only {
            for (caller, callee, span) in analysis.workspace_calls() {
                cancel.check()?;
                if let (Some(caller), Some(callee)) = (
                    symbol_site(&analysis, caller),
                    symbol_site(&analysis, callee),
                ) {
                    calls.push(CallEdge {
                        caller,
                        callee,
                        span,
                    });
                }
            }
        }
        let inactive = if symbols_only {
            BTreeMap::new()
        } else {
            analysis
                .files
                .iter()
                .filter_map(|(source, file)| Some((source.clone(), file.inactive.clone()?)))
                .collect()
        };
        let unchecked_bodies = if symbols_only {
            BTreeMap::new()
        } else {
            analysis
                .files
                .iter()
                .filter_map(|(source, file)| Some((source.clone(), file.unchecked_bodies.clone()?)))
                .collect()
        };
        let mut sources = BTreeMap::new();
        for (source, file) in analysis.files {
            cancel.check()?;
            let build_hook = Path::new(&source)
                .file_name()
                .is_some_and(|name| name == "build.nia")
                && declares_build_hook_in(file.syntax());
            sources.insert(
                source,
                IndexedSource {
                    uri: file.uri,
                    fingerprint: source_content_fingerprint(&file.text),
                    build_hook,
                    text: (!symbols_only).then_some(file.text),
                },
            );
        }
        Ok(Self {
            request,
            symbols_only,
            frontend_snapshot: Mutex::new(frontend_snapshot),
            coverage,
            bindings,
            references: OnceLock::new(),
            inactive,
            unchecked_bodies,
            consulted_sources: Some(analysis.consulted_sources),
            embedded_resources: analysis.embedded_resources,
            symbols,
            implementations,
            module_declarations,
            calls,
            sources,
        })
    }

    fn reference_sites(&self, target: &Site, cancel: &Cancellation) -> Result<&[Site], String> {
        let references = if let Some(references) = self.references.get() {
            references
        } else {
            let mut references = HashMap::<Site, Vec<Site>>::new();
            for (source, occurrences) in &self.bindings {
                cancel.check()?;
                let source: Arc<str> = Arc::from(source.as_str());
                for (&span, candidates) in occurrences {
                    let site = Site {
                        source: source.clone(),
                        span,
                    };
                    for binding in candidates {
                        for target in binding.declaration.iter().chain(&binding.alias) {
                            let sites = references.entry(target.clone()).or_default();
                            // Bindings visit sites in source order. The same
                            // site can reach a target through several bindings.
                            if sites.last() != Some(&site) {
                                sites.push(site.clone());
                            }
                        }
                    }
                }
            }
            cancel.check()?;
            if crate::timing_mode().enabled() {
                nia_timing::emit_counter("lsp.workspace_reference_entries_indexed", 1);
            }
            self.references.get_or_init(|| references)
        };
        Ok(references.get(target).map_or(&[], Vec::as_slice))
    }

    pub(crate) fn depends_on(&self, source: &str) -> bool {
        self.sources.contains_key(source)
            || self
                .consulted_sources
                .as_ref()
                .is_some_and(|paths| paths.contains(source))
            || self
                .embedded_resources
                .iter()
                .any(|resource| crate::analysis::embedded_path(resource) == source)
    }

    pub(crate) fn inactive_at(&self, source: &str, span: Span) -> bool {
        self.inactive
            .get(source)
            .is_some_and(|ranges| inactive_at(ranges, span))
    }

    pub(crate) fn checks_binding_at(&self, source: &str, span: Span) -> bool {
        !self.inactive_at(source, span)
            && !self
                .unchecked_bodies
                .get(source)
                .is_some_and(|ranges| inactive_at(ranges, span))
    }

    pub(crate) fn observes_move(&self, from: &Path, to: &Path) -> bool {
        self.sources
            .keys()
            .chain(self.consulted_sources.iter().flat_map(|paths| paths.iter()))
            .any(|source| {
                let source = Path::new(source);
                source.starts_with(from) || source.starts_with(to)
            })
    }
}

fn merge_frontend_snapshots(
    shared: &mut Option<nia_loader_query::SourceFrontendSnapshot>,
    entries: &[Arc<Entry>],
) {
    for snapshot in entries
        .iter()
        .filter_map(|entry| entry.take_frontend_snapshot())
    {
        *shared = match shared.take() {
            Some(current) => {
                nia_loader_query::SourceFrontendSnapshot::combine_shared([current, snapshot])
            }
            None => Some(snapshot),
        };
    }
}

impl WorkspaceIndex {
    pub(crate) fn entry_may_reach(&self, entry: &Entry, source: &str) -> bool {
        let path = Path::new(source);
        if entry.depends_on(source) || path.starts_with(&self.toolchain_sources) {
            return true;
        }
        // A damaged entry may omit an import from the observed graph. Its
        // explicit roots bound which source trees could have been reached.
        std::iter::once(&entry.request.check.entry_path)
            .chain(
                entry
                    .request
                    .check
                    .module_map
                    .all_entries()
                    .map(|(_, root)| root),
            )
            .any(|root| {
                Path::new(root.as_str())
                    .parent()
                    .is_some_and(|directory| path.starts_with(directory))
            })
    }

    pub(crate) fn has_resolved_binding(&self, source: &str, span: Span) -> bool {
        self.entries.iter().any(|entry| {
            entry
                .bindings
                .get(source)
                .and_then(|bindings| bindings.get(&span))
                .is_some_and(|bindings| {
                    bindings
                        .iter()
                        .any(|binding| binding.declaration.is_some() || binding.alias.is_some())
                })
        })
    }

    pub(crate) fn call_relations(
        &self,
        item: &CallHierarchyItem,
        context: &CallHierarchyContext,
        incoming: bool,
        cancel: &Cancellation,
    ) -> Result<Vec<(CallHierarchyItem, Vec<Range>)>, String> {
        let path = crate::analysis::path(&item.uri).ok_or("Invalid callable URI")?;
        let source = normalized(&path);
        let (_, text) = self
            .files
            .get(&source)
            .ok_or("Callable source is outside the indexed workspace")?;
        let lines = Lines::new(text);
        let range = item.selection_range;
        let start = lines
            .offset(text, range.start)
            .ok_or("Invalid callable range")?;
        let end = lines
            .offset(text, range.end)
            .ok_or("Invalid callable range")?;
        if text.get(start..end) != Some(&item.name) {
            return Err("Callable selection changed".into());
        }
        let target = Site {
            source: source.into(),
            span: Span::new(start, end),
        };
        let calls = if let Some(calls) = self.calls.get() {
            calls
        } else {
            let mut calls = CallIndex::default();
            for entry in &self.entries {
                for edge in &entry.calls {
                    cancel.check()?;
                    calls
                        .incoming
                        .entry(edge.callee.clone())
                        .or_default()
                        .entry(edge.caller.clone())
                        .or_default()
                        .insert(edge.span);
                    calls
                        .outgoing
                        .entry(edge.caller.clone())
                        .or_default()
                        .entry(edge.callee.clone())
                        .or_default()
                        .insert(edge.span);
                }
            }
            self.calls.get_or_init(|| calls)
        };
        let related = if incoming {
            &calls.incoming
        } else {
            &calls.outgoing
        };
        let mut snapshots = HashMap::new();
        let mut results = Vec::new();
        for (site, spans) in related.get(&target).into_iter().flatten() {
            cancel.check()?;
            let Some((uri, other_text)) = self.files.get(site.source.as_ref()) else {
                continue;
            };
            let (other_lines, parsed) =
                snapshots.entry(site.source.as_ref()).or_insert_with(|| {
                    (
                        Lines::new(other_text),
                        nia_syntax::parse(other_text, None).ok(),
                    )
                });
            let Some(other) = parsed
                .as_ref()
                .and_then(|parsed| CallableDeclaration::in_tree(&parsed.tree, site.span))
                .and_then(|callable| callable.hierarchy_item(other_lines, uri, site.span, context))
            else {
                continue;
            };
            let (caller_lines, caller_text) = if incoming {
                (&*other_lines, other_text)
            } else {
                (&lines, text)
            };
            let ranges = spans
                .iter()
                .map(|&span| caller_lines.range(caller_text, span))
                .collect();
            results.push((other, ranges));
        }
        Ok(results)
    }

    fn merge<'a>(
        &mut self,
        entry: &'a Entry,
        fingerprints: &mut HashMap<&'a str, SourceContentFingerprint>,
        cancel: &Cancellation,
    ) -> Result<(), String> {
        for (source, indexed) in &entry.sources {
            cancel.check()?;
            if *fingerprints.entry(source).or_insert(indexed.fingerprint) != indexed.fingerprint {
                return Err(format!(
                    "Source changed during workspace analysis ({source})"
                ));
            }
            let Some(text) = &indexed.text else {
                continue;
            };
            match self.files.entry(source.clone()) {
                std::collections::btree_map::Entry::Occupied(current) => {
                    if current.get().1 != *text {
                        return Err(format!(
                            "Source changed during workspace analysis ({source})"
                        ));
                    }
                }
                std::collections::btree_map::Entry::Vacant(current) => {
                    current.insert((indexed.uri.clone(), Arc::clone(text)));
                }
            }
        }
        for (module, site) in &entry.module_declarations {
            self.module_declarations
                .entry(module.clone())
                .or_default()
                .insert(site.clone());
        }
        for (target, site) in &entry.implementations {
            self.implementations
                .entry(target.clone())
                .or_default()
                .insert(site.clone());
        }
        Ok(())
    }

    fn symbol_packages(
        &self,
        cancel: &Cancellation,
    ) -> Result<&HashMap<String, Option<String>>, String> {
        if let Some(packages) = self.symbol_packages.get() {
            return Ok(packages);
        }
        let mut packages = HashMap::new();
        for source in self.entries.iter().flat_map(|entry| entry.sources.keys()) {
            cancel.check()?;
            let path = Path::new(source);
            if !packages.contains_key(source) && self.editable_source(path) {
                let package = path
                    .ancestors()
                    .find_map(|directory| self.configuration.package_names.get(directory));
                packages.insert(source.clone(), package.cloned());
            }
        }
        cancel.check()?;
        Ok(self.symbol_packages.get_or_init(|| packages))
    }

    pub(crate) fn implementations(
        &self,
        analysis: &Analysis,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Result<Vec<Location>, String> {
        let Some(file) = analysis.file(path) else {
            return Ok(Vec::new());
        };
        if self
            .files
            .get(&normalized(path))
            .is_some_and(|(_, text)| *text != file.text)
        {
            return Err("Source changed during implementation lookup".into());
        }
        let Some(target) = analysis
            .reference_symbol(path, position)
            .and_then(|symbol| symbol_site(analysis, symbol))
        else {
            return Ok(Vec::new());
        };
        let mut lines = HashMap::new();
        let mut locations = Vec::new();
        for site in self.implementations.get(&target).into_iter().flatten() {
            cancel.check()?;
            if let Some((uri, text)) = self.files.get(site.source.as_ref()) {
                let lines = lines
                    .entry(site.source.as_ref())
                    .or_insert_with(|| Lines::new(text));
                locations.push(Location::new(uri.clone(), lines.range(text, site.span)));
            }
        }
        Ok(locations)
    }

    pub(crate) fn symbols(
        &self,
        query: &str,
        cancel: &Cancellation,
    ) -> Result<Vec<FlatSymbol>, String> {
        let query = query.trim().to_lowercase();
        let qualified = query.contains("::");
        let packages = self.symbol_packages(cancel)?;
        let mut matches = Vec::new();
        let mut seen = HashSet::new();
        for (entry, (site, declaration)) in self
            .entries
            .iter()
            .flat_map(|entry| entry.symbols.iter().map(move |symbol| (entry, symbol)))
        {
            cancel.check()?;
            let Some(package) = packages.get(site.source.as_ref()) else {
                continue;
            };
            // The name is fixed by the source range. A qualified search also
            // uses the first entry's module path, which can differ by entry.
            if qualified && !seen.insert(site) {
                continue;
            }
            let name = declaration.name.to_lowercase();
            let candidate = if qualified {
                format!(
                    "{}::{name}",
                    declaration
                        .container_name(package.as_deref())
                        .to_lowercase()
                )
            } else {
                name
            };
            if let Some(offset) = candidate.find(&query)
                && (qualified || seen.insert(site))
            {
                matches.push((
                    candidate != query,
                    offset,
                    &declaration.name,
                    site,
                    declaration,
                    package,
                    &entry.sources[site.source.as_ref()].uri,
                ));
            }
        }
        matches.sort_unstable_by_key(|&(mismatch, offset, name, site, ..)| {
            (mismatch, offset, name, site)
        });
        matches
            .into_iter()
            .map(|(_, _, _, _, declaration, package, uri)| {
                cancel.check()?;
                let container = declaration.container_name(package.as_deref());
                Ok(FlatSymbol {
                    name: declaration.name.clone(),
                    kind: declaration.kind,
                    location: Location::new(uri.clone(), declaration.range),
                    container_name: (!container.is_empty()).then(|| container.into_owned()),
                })
            })
            .collect()
    }

    pub(crate) fn reference_coverage_warning(&self, source: &str) -> Option<String> {
        let problem =
            if let Some((package, error)) = self.configuration.package_errors.first_key_value() {
                format!("{}: {error}", normalized(package))
            } else if let Some((package, error)) = self.configuration_problem_for(source) {
                format!("`{}`. {error}", normalized(package))
            } else {
                let (entry, error) = self
                    .entries
                    .iter()
                    .filter(|entry| self.entry_may_reach(entry, source))
                    .find_map(|entry| Some((entry, entry.coverage.problem()?)))?;
                format!("{}. {error}", entry.request)
            };
        Some(format!(
            "Workspace references may be incomplete for {problem}"
        ))
    }

    pub(crate) fn configuration_problem_for(&self, source: &str) -> Option<(&PathBuf, &String)> {
        let path = Path::new(source);
        self.configuration
            .package_errors
            .iter()
            .chain(
                self.configuration
                    .unavailable_plans
                    .iter()
                    .map(|(root, error)| (root, error)),
            )
            .find(|(root, _)| {
                path.starts_with(root)
                    || self
                        .configuration
                        .incomplete_inputs
                        .get(*root)
                        .is_some_and(|inputs| inputs.iter().any(|input| path.starts_with(input)))
                    || self.entries.iter().any(|entry| {
                        Path::new(entry.request.check.entry_path.as_str()).starts_with(root)
                            && self.entry_may_reach(entry, source)
                    })
            })
    }

    pub(crate) fn contains_build_state(&self, path: &Path) -> bool {
        self.configuration
            .managed
            .iter()
            .any(|directory| directory.starts_with(path) && directory.exists())
    }

    pub(crate) fn editable_source(&self, path: &Path) -> bool {
        if self.managed_source(path) {
            return false;
        }
        let Some(root) = self
            .configuration
            .editable
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())
        else {
            return false;
        };
        path.ancestors()
            .skip(1)
            .take_while(|ancestor| *ancestor != root)
            .all(|ancestor| !ancestor.join("nia.toml").is_file())
    }

    pub(crate) fn managed_source(&self, path: &Path) -> bool {
        self.configuration
            .managed
            .iter()
            .any(|directory| path.starts_with(directory))
    }

    pub(crate) fn references(
        &self,
        analysis: &Analysis,
        path: &Path,
        position: Position,
        include_declaration: bool,
        cancel: &Cancellation,
    ) -> Result<Vec<Location>, String> {
        let Some(file) = analysis.file(path) else {
            return Ok(Vec::new());
        };
        if self
            .files
            .get(&normalized(path))
            .is_some_and(|(_, text)| *text != file.text)
        {
            return Err("Source changed during reference lookup".into());
        }
        let Some(offset) = file.lines.offset(&file.text, position) else {
            return Ok(Vec::new());
        };
        let Some((symbol, _)) = analysis.rename_symbol_at(file, offset) else {
            return Ok(Vec::new());
        };
        let Some(target) = symbol_site(analysis, symbol) else {
            return Ok(Vec::new());
        };
        let mut sites: BTreeSet<&Site> = BTreeSet::new();
        for entry in &self.entries {
            cancel.check()?;
            sites.extend(entry.reference_sites(&target, cancel)?);
        }
        let mut results = Vec::new();
        let mut lines = HashMap::new();
        for site in sites {
            cancel.check()?;
            if !include_declaration && site == &target {
                continue;
            }
            if let Some((uri, text)) = self.files.get(site.source.as_ref()) {
                let lines = lines
                    .entry(site.source.as_ref())
                    .or_insert_with(|| Lines::new(text));
                results.push(Location::new(uri.clone(), lines.range(text, site.span)));
            }
        }
        Ok(results)
    }
}

pub(crate) fn symbol_site(analysis: &Analysis, symbol: Symbol) -> Option<Site> {
    let (source, span) = analysis.definitions.get(&symbol)?;
    Some(Site {
        source: Arc::from(source.as_str()),
        span: *span,
    })
}

pub(crate) fn bindings(analysis: &Analysis, cancel: &Cancellation) -> Result<Bindings, String> {
    let sources: HashMap<_, Arc<str>> = analysis
        .files
        .keys()
        .map(|source| (source, Arc::from(source.as_str())))
        .collect();
    let declaration = |symbol| {
        let (source, span) = analysis.definitions.get(&symbol)?;
        Some(Site {
            source: sources.get(source)?.clone(),
            span: *span,
        })
    };
    let mut result = Bindings::new();
    for (source, file) in &analysis.files {
        cancel.check()?;
        let mut occurrences = BTreeMap::<Span, BTreeSet<Binding>>::new();
        for (span, symbol, alias) in analysis.rename_occurrences(file) {
            if inactive_at(file.inactive.as_deref().unwrap_or_default(), span) {
                continue;
            }
            occurrences.entry(span).or_default().insert(Binding {
                declaration: declaration(symbol),
                alias: alias.and_then(declaration),
            });
        }
        result.insert(source.clone(), occurrences);
    }
    Ok(result)
}

fn inactive_at(ranges: &[Span], span: Span) -> bool {
    // The compiler prunes a subtree before visiting its children.
    let index = ranges.partition_point(|range| range.start <= span.start);
    index > 0 && span.end <= ranges[index - 1].end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{OpenDocument, uri};
    use crate::document::Document;
    use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
    use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

    #[test]
    fn workspace_frontend_facts_survive_when_fewer_documents_are_open() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        let root = test_dir("lsp-workspace-entry-capacity");
        std::fs::write(
            root.join("nia.toml"),
            concat!(
                "[package]\nname = \"capacity\"\nversion = \"0.1.0\"\n",
                "[[executable]]\nname = \"first\"\npath = \"first.nia\"\n",
                "[[executable]]\nname = \"second\"\npath = \"second.nia\"\n",
                "[[executable]]\nname = \"third\"\npath = \"third.nia\"\n",
            ),
        )
        .unwrap();
        for name in ["first", "second", "third"] {
            std::fs::write(
                root.join(format!("{name}.nia")),
                format!("pub fun {name}() i32 {{ 42 }}\n"),
            )
            .unwrap();
        }
        let path = root.join("first.nia");
        let text = std::fs::read_to_string(&path).unwrap();
        let documents = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri(&path).unwrap(),
                document: Document::new(1, text),
            },
        )]);
        let mut session = Session::new(Arc::new(toolchain));
        let cancel = Cancellation::default();

        let index = session
            .index_workspace(None, &documents, &[], &cancel)
            .unwrap();

        assert_eq!(index.entries.len(), 3);
        assert!(
            index
                .entries
                .iter()
                .all(|entry| { entry.frontend_snapshot.lock().unwrap().is_none() })
        );
        assert_eq!(session.workspace_entry_capacity, 1);
        assert_eq!(session.retained_compilation_entries(), 1);
        assert!(session.has_cached_frontend_facts());
        session.install_documents(&documents).unwrap();
        assert_eq!(session.retained_compilation_entries(), 1);
    }

    #[test]
    fn canceled_workspace_scan_reuses_current_completed_entries() {
        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        let root = test_dir("lsp-canceled-workspace-scan");
        std::fs::write(
            root.join("nia.toml"),
            concat!(
                "[package]\nname = \"scan\"\nversion = \"0.1.0\"\n",
                "[[executable]]\nname = \"first\"\npath = \"first.nia\"\n",
                "[[executable]]\nname = \"second\"\npath = \"second.nia\"\n",
                "[[executable]]\nname = \"third\"\npath = \"third.nia\"\n",
            ),
        )
        .unwrap();
        let mut documents: Documents = [
            ("first.nia", "firstName"),
            ("second.nia", "secondName"),
            ("third.nia", "thirdName"),
        ]
        .into_iter()
        .map(|(filename, name)| {
            let path = root.join(filename);
            let text = format!("pub fun {name}() i32 {{ 42 }}\n");
            std::fs::write(&path, &text).unwrap();
            let uri = uri(&path).unwrap();
            (
                path,
                OpenDocument {
                    uri,
                    document: Document::new(1, text),
                },
            )
        })
        .collect();
        let mut session = Session::new(Arc::new(toolchain));
        for edit_before_retry in [false, true] {
            session.reload();
            let cancel = Cancellation::default();
            let mut analyzed = 0;
            let interrupted = session.index_workspace_with(
                None,
                &documents,
                &[],
                &cancel,
                WorkspaceIndexKind::Complete,
                |session, requests| {
                    requests
                        .into_iter()
                        .map(|request| {
                            analyzed += 1;
                            if analyzed == 2 {
                                cancel.cancel();
                            }
                            let analysis = session.analyze_request(request.clone(), &cancel);
                            Entry::new(request, analysis, &cancel, false).map(Arc::new)
                        })
                        .collect()
                },
            );
            assert!(interrupted.is_err());
            let WorkspaceIndexState::Interrupted(entries) =
                &session.workspace_index.as_ref().unwrap().state
            else {
                panic!("canceled scan must retain completed entries");
            };
            let [first] = entries.as_slice() else {
                panic!("only the first entry completed");
            };
            assert!(
                session
                    .workspace_index
                    .as_ref()
                    .unwrap()
                    .frontend_snapshot
                    .is_some()
            );
            let first = first.clone();
            if edit_before_retry {
                documents.get_mut(&root.join("first.nia")).unwrap().document =
                    Document::new(2, "pub fun editedName() i32 { 42 }\n".into());
            }
            let retry = Cancellation::default();
            let index = session
                .index_workspace(None, &documents, &[], &retry)
                .unwrap();
            assert_eq!(index.entries.len(), 3);
            assert_eq!(Arc::ptr_eq(&first, &index.entries[0]), !edit_before_retry);
            let expected = if edit_before_retry {
                "editedName"
            } else {
                "firstName"
            };
            assert_eq!(index.symbols(expected, &retry).unwrap().len(), 1);
            assert_eq!(index.symbols("secondName", &retry).unwrap().len(), 1);
        }

        let cancel = Cancellation::default();
        let original = session
            .index_workspace(None, &documents, &[], &cancel)
            .unwrap();
        documents
            .get_mut(&root.join("second.nia"))
            .unwrap()
            .document = Document::new(2, "pub fun updatedSecondName() i32 { 42 }\n".into());
        let interrupted = session.index_workspace_with(
            None,
            &documents,
            &[],
            &cancel,
            WorkspaceIndexKind::Complete,
            |_, requests| {
                let [request] = requests.as_slice() else {
                    panic!("only the changed entry requires analysis");
                };
                assert_eq!(
                    request.check.entry_path.as_str(),
                    normalized(&root.join("second.nia"))
                );
                cancel.cancel();
                vec![Err(cancel.check().unwrap_err())]
            },
        );
        assert!(interrupted.is_err());
        let retry = Cancellation::default();
        let index = session
            .index_workspace(None, &documents, &[], &retry)
            .unwrap();
        assert!(Arc::ptr_eq(&original.entries[0], &index.entries[0]));
        assert!(!Arc::ptr_eq(&original.entries[1], &index.entries[1]));
        assert!(Arc::ptr_eq(&original.entries[2], &index.entries[2]));
        assert_eq!(index.symbols("updatedSecondName", &retry).unwrap().len(), 1);
    }
}
