// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, at, never, select, unbounded};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem,
    CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    Diagnostic, DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams, Position,
    PublishDiagnosticsParams, SelectionRangeParams, SemanticTokens, SemanticTokensDelta,
    SemanticTokensDeltaParams, SemanticTokensFullOptions, SemanticTokensParams,
    SemanticTokensRangeParams, Uri,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{
    analysis::{self, Analysis, Documents, EditorProjection, OpenDocument, Session},
    document::Document,
    highlight::{self, Resolved},
    rename::Rename,
    watch::Watcher,
    workspace::{CallHierarchyContext, Cancellation},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

const DIAGNOSTIC_DEBOUNCE: Duration = Duration::from_millis(20);
const WATCH_REQUEST: &str = "nia-watch-files";
const SEMANTIC_FULL: &str = "textDocument/semanticTokens/full";
const SEMANTIC_DELTA: &str = "textDocument/semanticTokens/full/delta";
const SEMANTIC_RANGE: &str = "textDocument/semanticTokens/range";
const SEMANTIC_REFRESH: &str = "workspace/semanticTokens/refresh";
const COMPLETION: &str = "textDocument/completion";
const COMPLETION_RESOLVE: &str = "completionItem/resolve";
const SIGNATURE_HELP: &str = "textDocument/signatureHelp";
const DEFINITION: &str = "textDocument/definition";
const TYPE_DEFINITION: &str = "textDocument/typeDefinition";
const HOVER: &str = "textDocument/hover";
const DOCUMENT_HIGHLIGHT: &str = "textDocument/documentHighlight";
const INLAY_HINT: &str = "textDocument/inlayHint";
const CALL_PREPARE: &str = "textDocument/prepareCallHierarchy";
const CALL_INCOMING: &str = "callHierarchy/incomingCalls";
const CALL_OUTGOING: &str = "callHierarchy/outgoingCalls";
const CODE_ACTION: &str = "textDocument/codeAction";
const FORMATTING: &str = "textDocument/formatting";
const RANGE_FORMATTING: &str = "textDocument/rangeFormatting";
const SELECTION_RANGE: &str = "textDocument/selectionRange";
const RENAME: &str = "textDocument/rename";
const PREPARE_RENAME: &str = "textDocument/prepareRename";
const REFERENCES: &str = "textDocument/references";
const WORKSPACE_SYMBOL: &str = "workspace/symbol";
const IMPLEMENTATION: &str = "textDocument/implementation";
const WILL_RENAME_FILES: &str = "workspace/willRenameFiles";

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Initialize {
    capabilities: lsp_types::ClientCapabilities,
    workspace_folders: Option<Vec<lsp_types::WorkspaceFolder>>,
    // Clients predating workspace folders supply their project through rootUri.
    root_uri: Option<Uri>,
}

pub(crate) fn run(toolchain: nia_toolchain::ToolchainLayout) -> Result<(), Error> {
    let (connection, io) = crate::transport::stdio()?;
    let (id, params) = connection.initialize_start()?;
    let params = decode::<Initialize>(params)?;
    let folders: Vec<_> = params.workspace_folders.map_or_else(
        || {
            params
                .root_uri
                .into_iter()
                .filter_map(|uri| analysis::path(&uri))
                .collect()
        },
        |folders| {
            folders
                .into_iter()
                .filter_map(|folder| analysis::path(&folder.uri))
                .collect()
        },
    );
    let workspace = params.capabilities.workspace.unwrap_or_default();
    let file_operations = workspace.file_operations.unwrap_or_default();
    let mut file_rename = serde_json::Map::new();
    let rename_filters = json!({ "filters": [
        { "scheme": "file", "pattern": { "glob": "**/*.nia" } },
        { "scheme": "file", "pattern": { "glob": "**", "matches": "folder" } }
    ] });
    if file_operations.will_rename.unwrap_or_default() {
        file_rename.insert("willRename".into(), rename_filters.clone());
    }
    if file_operations.did_rename.unwrap_or_default() {
        file_rename.insert("didRename".into(), rename_filters);
    }
    let edit = workspace.workspace_edit.unwrap_or_default();
    let versioned_edits = edit.document_changes.unwrap_or_default();
    let resource_rename = versioned_edits
        && edit.resource_operations.is_some_and(|operations| {
            operations.contains(&lsp_types::ResourceOperationKind::Rename)
        });
    let watch_files = workspace
        .did_change_watched_files
        .and_then(|watched| watched.dynamic_registration)
        .unwrap_or_default();
    let semantic_refresh = workspace
        .semantic_tokens
        .and_then(|semantic| semantic.refresh_support)
        .unwrap_or_default();
    let client = params.capabilities.text_document.unwrap_or_default();
    let completion_presentation = Arc::new(crate::completion::Presentation::for_client(
        client
            .completion
            .as_ref()
            .and_then(|completion| completion.completion_item.clone()),
    ));
    let semantic_delta = client.semantic_tokens.is_some_and(|tokens| {
        matches!(
            tokens.requests.full,
            Some(SemanticTokensFullOptions::Delta { delta: Some(true) })
        )
    });
    let code_actions = client
        .code_action
        .and_then(|actions| actions.code_action_literal_support)
        .is_some();
    let hierarchical_symbols = client
        .document_symbol
        .and_then(|symbols| symbols.hierarchical_document_symbol_support)
        .unwrap_or_default();
    let folding = client.folding_range.unwrap_or_default();
    connection.initialize_finish(
        id,
        json!({
            "capabilities": {
                "positionEncoding": "utf-16",
                "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": true } },
                "definitionProvider": true,
                "typeDefinitionProvider": true,
                "implementationProvider": true,
                "referencesProvider": true,
                "documentHighlightProvider": true,
                "renameProvider": { "prepareProvider": true },
                "workspace": {
                    "workspaceFolders": { "supported": true, "changeNotifications": true },
                    "fileOperations": file_rename
                },
                "hoverProvider": true,
                "inlayHintProvider": true,
                "callHierarchyProvider": true,
                "documentSymbolProvider": true,
                "workspaceSymbolProvider": true,
                "foldingRangeProvider": true,
                "selectionRangeProvider": true,
                "documentFormattingProvider": true,
                "documentRangeFormattingProvider": true,
                "codeActionProvider": if code_actions { json!({ "codeActionKinds": ["quickfix", "source.organizeImports"] }) } else { json!(false) },
                "semanticTokensProvider": { "legend": highlight::legend(), "full": { "delta": true }, "range": true },
                "completionProvider": {
                    "triggerCharacters": [":", "."],
                    "resolveProvider": true,
                    "completionItem": { "labelDetailsSupport": true }
                },
                "signatureHelpProvider": { "triggerCharacters": ["(", ","], "retriggerCharacters": [","] }
            },
            "serverInfo": { "name": "nia-lsp", "version": nia_compat::COMPILER_VERSION },
        }),
    )?;
    if watch_files {
        connection.sender.send(
            Request::new(
                RequestId::from(WATCH_REQUEST.to_owned()),
                "client/registerCapability".to_owned(),
                json!({ "registrations": [{
                    "id": "nia-watch-files",
                    "method": "workspace/didChangeWatchedFiles",
                    "registerOptions": { "watchers": [
                        { "globPattern": "**/*.nia" },
                        { "globPattern": "**/nia.toml" },
                        { "globPattern": "**/nia.lock" },
                        { "globPattern": "**/build-plan.bin" }
                    ]}
                }]}),
            )
            .into(),
        )?;
    }
    let (work_tx, work_rx) = unbounded();
    let (workspace_tx, workspace_rx) = unbounded();
    let (syntax_tx, syntax_rx) = unbounded();
    let (reply_tx, reply_rx) = unbounded();
    let toolchain = Arc::new(toolchain);
    let editor = toolchain.clone();
    let reply = reply_tx.clone();
    let worker = thread::spawn(move || analyze(editor, Lane::Editor, work_rx, reply));
    let workspace_reply = reply_tx.clone();
    let workspace_toolchain = Arc::clone(&toolchain);
    let workspace_worker = thread::spawn(move || {
        analyze(
            workspace_toolchain,
            Lane::Workspace,
            workspace_rx,
            workspace_reply,
        );
    });
    let syntax_worker =
        thread::spawn(move || analyze(toolchain, Lane::Syntax, syntax_rx, reply_tx));
    let mut server = Server {
        structure: StructureOptions {
            hierarchical_symbols,
            fold_limit: folding.range_limit.map(|limit| limit as usize),
            line_folding_only: folding.line_folding_only.unwrap_or_default(),
        },
        semantic_refresh,
        semantic_delta,
        folders,
        versioned_edits,
        resource_rename,
        completion_presentation,
        watcher: if watch_files {
            None
        } else {
            Some(Watcher::start()?)
        },
        ..Server::default()
    };
    let result = server.serve(
        &connection,
        [&work_tx, &workspace_tx, &syntax_tx],
        &reply_rx,
    );
    server.cancel_active();
    if let Some(watcher) = server.watcher.take() {
        watcher.stop();
    }
    drop(connection);
    drop(work_tx);
    drop(workspace_tx);
    drop(syntax_tx);
    worker.join().map_err(|_| "Nia analysis thread panicked")?;
    workspace_worker
        .join()
        .map_err(|_| "Nia workspace thread panicked")?;
    syntax_worker
        .join()
        .map_err(|_| "Nia syntax thread panicked")?;
    io.join(result.is_ok())?;
    result
}

// Keep analysis dispatch allocation-free when timing is disabled.
#[allow(clippy::large_enum_variant)]
enum WorkerMessage {
    Analyze(Work),
    ReleaseAnalysis,
}

#[derive(Clone, Copy, Default)]
struct StructureOptions {
    hierarchical_symbols: bool,
    fold_limit: Option<usize>,
    line_folding_only: bool,
}

fn syntax_request(method: &str) -> bool {
    matches!(
        method,
        FORMATTING
            | RANGE_FORMATTING
            | SELECTION_RANGE
            | "textDocument/documentSymbol"
            | "textDocument/foldingRange"
    )
}

fn workspace_retry(method: &str) -> bool {
    matches!(method, REFERENCES | RENAME)
}

fn disk_change_retry(method: &str) -> bool {
    workspace_retry(method)
        || matches!(
            method,
            DEFINITION | TYPE_DEFINITION | HOVER | DOCUMENT_HIGHLIGHT
        )
}

impl StructureOptions {
    fn query(&self, open: &OpenDocument, request: Request) -> Response {
        if matches!(request.method.as_str(), FORMATTING | RANGE_FORMATTING) {
            let params = if request.method == FORMATTING {
                decode::<lsp_types::DocumentFormattingParams>(request.params)
                    .map(|params| (params.options, None))
            } else {
                decode::<lsp_types::DocumentRangeFormattingParams>(request.params)
                    .map(|params| (params.options, Some(params.range)))
            };
            return match params {
                Ok((options, range)) => match open.document.format(options, range) {
                    Ok(edits) => Response::new_ok(request.id, edits),
                    Err(error) => {
                        Response::new_err(request.id, ErrorCode::RequestFailed as i32, error)
                    }
                },
                Err(error) => Response::new_err(
                    request.id,
                    ErrorCode::InvalidParams as i32,
                    error.to_string(),
                ),
            };
        }
        if request.method == SELECTION_RANGE {
            let selection = decode::<SelectionRangeParams>(request.params)
                .map_err(|error| error.to_string())
                .and_then(|params| {
                    open.document
                        .selection_ranges(&params.positions)
                        .ok_or_else(|| "Selection position is outside the document".to_owned())
                });
            return match selection {
                Ok(ranges) => Response::new_ok(request.id, ranges),
                Err(error) => Response::new_err(request.id, ErrorCode::InvalidParams as i32, error),
            };
        }
        let value = match request.method.as_str() {
            "textDocument/documentSymbol" => {
                json!(open.document.symbols(&open.uri, self.hierarchical_symbols))
            }
            "textDocument/foldingRange" => {
                json!(
                    open.document
                        .folding_ranges(self.line_folding_only, self.fold_limit)
                )
            }
            _ => unreachable!("document syntax request"),
        };
        Response::new_ok(request.id, value)
    }
}

struct Work {
    structure: StructureOptions,
    dispatched_at: Option<Instant>,
    diagnostics_pending: bool,
    revision: u64,
    disk_changes: DiskChanges,
    documents: Arc<Documents>,
    unavailable: Option<Arc<BTreeSet<PathBuf>>>,
    path: PathBuf,
    request: Option<Request>,
    folders: Vec<PathBuf>,
    versioned_edits: bool,
    resource_rename: bool,
    completion: Arc<crate::completion::Presentation>,
    cancel: Cancellation,
}

#[derive(Clone, Default)]
enum DiskChanges {
    #[default]
    None,
    Sources(Arc<BTreeSet<PathBuf>>),
    Configuration,
}

impl DiskChanges {
    fn merge(&mut self, changes: &Self) {
        match (self, changes) {
            (_, Self::None) | (Self::Configuration, _) => {}
            (Self::Sources(pending), Self::Sources(paths)) => {
                Arc::make_mut(pending).extend(paths.iter().cloned());
            }
            (pending, changes) => *pending = changes.clone(),
        }
    }
}

struct Reply {
    lane: Lane,
    revision: u64,
    path: PathBuf,
    publication: Option<Publication>,
    response: Option<QueryResponse>,
    reference_coverage: Option<String>,
    configuration_changed: bool,
}

enum QueryResponse {
    Value(Response),
    Semantic(Request),
}

impl QueryResponse {
    fn into_id(self) -> RequestId {
        match self {
            Self::Value(response) => response.id,
            Self::Semantic(request) => request.id,
        }
    }
}

struct Publication {
    inputs: Option<Vec<Arc<BTreeSet<String>>>>,
    diagnostics: Option<Result<Vec<Diagnostic>, String>>,
    highlights: Option<Arc<Resolved>>,
    disk_sources: Option<nia_source::SourceDatabase>,
}

struct CurrentAnalysis {
    inputs: Option<Vec<Arc<BTreeSet<String>>>>,
    revision: u64,
    source_revision: u64,
    path: PathBuf,
    analysis: Result<Arc<Analysis>, String>,
    highlights: Option<Arc<Resolved>>,
}

fn install_analysis_sources(
    session: &mut Session,
    work: &Work,
    cached: &mut Option<Arc<CurrentAnalysis>>,
) -> Result<(), String> {
    if let Some(current) = cached.as_ref()
        && current.revision == work.revision
        && current.source_revision == session.source_revision()
    {
        session.refresh_embedded_inputs();
        if current.source_revision == session.source_revision() {
            return Ok(());
        }
    }
    let installed = session.install_analysis_sources(&work.documents, Some(&work.cancel));
    if cached
        .take_if(|current| current.source_revision != session.source_revision())
        .is_some()
        && crate::timing_mode().enabled()
    {
        nia_timing::emit_counter("lsp.retired_editor_projections", 1);
    }
    installed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Editor,
    Workspace,
    Syntax,
}

impl Lane {
    fn for_request(request: &Request) -> Self {
        if syntax_request(&request.method) {
            Self::Syntax
        } else if matches!(
            request.method.as_str(),
            REFERENCES
                | RENAME
                | WORKSPACE_SYMBOL
                | IMPLEMENTATION
                | WILL_RENAME_FILES
                | CALL_INCOMING
                | CALL_OUTGOING
        ) {
            Self::Workspace
        } else {
            Self::Editor
        }
    }
}

fn analyze(
    toolchain: Arc<nia_toolchain::ToolchainLayout>,
    lane: Lane,
    queue: Receiver<WorkerMessage>,
    output: Sender<Reply>,
) {
    let mut worker = AnalysisWorker::new(&toolchain);
    for message in queue {
        let WorkerMessage::Analyze(work) = message else {
            worker.cached = None;
            worker.completion_probe = None;
            worker.session.reload();
            nia_alloc::collect_unused();
            continue;
        };
        let path = work.path.clone();
        let revision = work.revision;
        let request = work.request.as_ref().map(|request| request.id.clone());
        let reply =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.analyze(lane, work)))
                .unwrap_or_else(|_| {
                    // A partially updated query cache cannot serve the next request.
                    worker = AnalysisWorker::new(&toolchain);
                    let error = "Internal error during language server analysis";
                    Reply {
                        lane,
                        revision,
                        path,
                        publication: (lane == Lane::Editor).then(|| Publication {
                            inputs: None,
                            diagnostics: Some(Err(error.into())),
                            highlights: None,
                            disk_sources: None,
                        }),
                        response: request.map(|id| {
                            QueryResponse::Value(Response::new_err(
                                id,
                                ErrorCode::InternalError as i32,
                                error.into(),
                            ))
                        }),
                        reference_coverage: None,
                        configuration_changed: false,
                    }
                });
        if output.send(reply).is_err() {
            break;
        }
    }
}

struct AnalysisWorker {
    session: Session,
    completion_probe: Option<Session>,
    cached: Option<Arc<CurrentAnalysis>>,
}

impl AnalysisWorker {
    fn new(toolchain: &Arc<nia_toolchain::ToolchainLayout>) -> Self {
        Self {
            session: Session::new(toolchain.clone()),
            completion_probe: None,
            cached: None,
        }
    }

    fn analyze(&mut self, lane: Lane, mut work: Work) -> Reply {
        let Self {
            session,
            completion_probe,
            cached,
        } = self;
        if let Some(dispatched_at) = work.dispatched_at {
            nia_timing::emit_timing("lsp.diagnostics.worker_wait", dispatched_at.elapsed());
        }
        match std::mem::take(&mut work.disk_changes) {
            DiskChanges::None => {}
            DiskChanges::Sources(paths) => {
                let revision = session.source_revision();
                session.reload_changed_sources(&paths);
                if session.source_revision() != revision {
                    *cached = None;
                }
                *completion_probe = None;
            }
            DiskChanges::Configuration => {
                *cached = None;
                *completion_probe = None;
                session.reload();
            }
        }
        if work.cancel.check().is_err() {
            let response = work.request.map(|request| {
                Response::new_err(
                    request.id,
                    ErrorCode::RequestCanceled as i32,
                    "Request canceled".into(),
                )
            });
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: response.map(QueryResponse::Value),
                reference_coverage: None,
                configuration_changed: false,
            };
        }
        if lane == Lane::Syntax {
            let request = work.request.take().expect("syntax request");
            let response = work.structure.query(&work.documents[&work.path], request);
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: Some(QueryResponse::Value(response)),
                reference_coverage: None,
                configuration_changed: false,
            };
        }
        if let Some(request) = &work.request
            && matches!(
                request.method.as_str(),
                WORKSPACE_SYMBOL | WILL_RENAME_FILES | CALL_INCOMING | CALL_OUTGOING
            )
        {
            let request = work.request.take().expect("workspace request");
            let response = workspace_query(session, &work, request);
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: Some(QueryResponse::Value(response)),
                reference_coverage: None,
                configuration_changed: session.take_configuration_change(),
            };
        }
        let doc = &work.documents[&work.path].document;
        let completion = work
            .request
            .as_ref()
            .filter(|request| work.unavailable.is_none() && request.method == COMPLETION)
            .and_then(|request| decode::<lsp_types::CompletionParams>(request.params.clone()).ok())
            .and_then(|params| {
                let position = params.text_document_position.position;
                Some((position, doc.lines.offset(&doc.text, position)?))
            });
        let member = completion
            .and_then(|(_, offset)| crate::editing::MemberCompletion::at(&doc.text, offset));
        let uncached_member = member.as_ref().filter(|_| {
            cached.as_ref().is_none_or(|cached| {
                cached.revision != work.revision
                    || cached.source_revision != session.source_revision()
                    || cached.path != work.path
            })
        });
        // A member probe installs its own edited snapshot. Defer touching the
        // diagnostic database until a request actually needs it.
        if let Some(member) = uncached_member
            && let Some(result) =
                probe_members(session, completion_probe, &work, member, &work.completion)
        {
            let request = work.request.take().expect("completion request");
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: Some(QueryResponse::Value(Response::new_ok(request.id, result))),
                reference_coverage: None,
                configuration_changed: false,
            };
        }
        let installed = install_analysis_sources(session, &work, cached);
        let cached_for_path = cached.as_ref().filter(|cached| {
            cached.revision == work.revision
                && cached.source_revision == session.source_revision()
                && cached.path == work.path
        });
        let local_analysis = lane == Lane::Editor
            && work.request.as_ref().is_none_or(|request| {
                matches!(
                    request.method.as_str(),
                    SEMANTIC_FULL
                        | SEMANTIC_DELTA
                        | SEMANTIC_RANGE
                        | DEFINITION
                        | TYPE_DEFINITION
                        | HOVER
                        | DOCUMENT_HIGHLIGHT
                        | INLAY_HINT
                        | SIGNATURE_HELP
                )
            });
        let current_analysis = cached_for_path
            .and_then(|current| current.analysis.as_deref().ok())
            .filter(|analysis| analysis.indexes_source(&work.path));
        if installed.is_ok()
            && work.unavailable.is_none()
            && current_analysis.is_none()
            && let Some(request) = work.request.as_ref().filter(|r| r.method == DEFINITION)
            && let Ok(params) =
                decode::<lsp_types::TextDocumentPositionParams>(request.params.clone())
            && let Some((location, source)) = session.method_definition(
                &work.documents,
                &work.path,
                params.position,
                &work.cancel,
            )
        {
            let location = session.generated_location(|_| Some(source), &work.documents, location);
            let request = work.request.take().expect("definition request");
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: Some(QueryResponse::Value(Response::new_ok(request.id, location))),
                reference_coverage: None,
                configuration_changed: session.take_configuration_change(),
            };
        }
        if installed.is_ok()
            && work.unavailable.is_none()
            && let Some(request) = work.request.as_ref().filter(|r| r.method == SIGNATURE_HELP)
            && let Ok(params) = decode::<lsp_types::SignatureHelpParams>(request.params.clone())
        {
            let position = params.text_document_position_params.position;
            let signature = current_analysis
                .and_then(|analysis| analysis.signature_help(&work.path, position))
                .or_else(|| {
                    completion_probe
                        .get_or_insert_with(|| session.isolated())
                        .signature_help_at_call(&work.documents, &work.path, position, &work.cancel)
                });
            if let Some(signature) = signature {
                let request = work.request.take().expect("signature help request");
                return Reply {
                    lane,
                    revision: work.revision,
                    path: work.path,
                    publication: None,
                    response: Some(QueryResponse::Value(Response::new_ok(
                        request.id, signature,
                    ))),
                    reference_coverage: None,
                    configuration_changed: session.take_configuration_change(),
                };
            }
        }
        if installed.is_ok()
            && (uncached_member.is_none() || current_analysis.is_some())
            && (cached_for_path.is_none()
                || current_analysis.is_some_and(|analysis| !analysis.supports_navigation()))
            && let Some((position, _)) = completion
            && let Some(response) = complete_declarations(
                session,
                completion_probe,
                &work,
                position,
                &work.completion,
                current_analysis,
                member.as_ref(),
            )
        {
            let request = work.request.take().expect("completion request");
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: None,
                response: Some(QueryResponse::Value(Response::new_ok(request.id, response))),
                reference_coverage: None,
                configuration_changed: false,
            };
        }
        let reusable = cached_for_path.filter(|current| match &current.analysis {
            Ok(analysis) if work.request.is_some() => {
                analysis.indexes_source(&work.path)
                    && (local_analysis || analysis.supports_navigation())
            }
            _ => true,
        });
        let publish_diagnostics = work.diagnostics_pending || cached_for_path.is_none();
        let reused = reusable.is_some();
        let current = if let Some(current) = reusable {
            Arc::clone(current)
        } else {
            let previous = cached
                .as_ref()
                .filter(|_| lane == Lane::Editor)
                .and_then(|cached| Some((cached.source_revision, cached.analysis.as_ref().ok()?)));
            let mut inputs = Some(Vec::new());
            let analysis = installed.and_then(|()| {
                if let Some(name) = work
                    .request
                    .as_ref()
                    .filter(|_| work.unavailable.is_none())
                    .and_then(|request| workspace_callable_name(request, doc))
                    && let Some(declaration) = session.project_callable_declaration(
                        &work.path,
                        name,
                        &work.cancel,
                        cached_for_path.and_then(|cached| {
                            Some((cached.source_revision, cached.analysis.as_ref().ok()?))
                        }),
                    )
                {
                    inputs = None;
                    return Ok(declaration);
                }
                session.project_editor(
                    &work.path,
                    &work.cancel,
                    match &work.request {
                        None if lane == Lane::Editor => EditorProjection::Diagnostics,
                        _ if local_analysis => EditorProjection::Document,
                        _ => EditorProjection::Full,
                    },
                    previous,
                    |result| match result {
                        Ok(analysis) => {
                            if let Some(inputs) = &mut inputs {
                                inputs.push(analysis.consulted_sources.clone());
                            }
                        }
                        Err(_) => inputs = None,
                    },
                )
            });
            let highlights = analysis.as_ref().ok().and_then(|analysis| {
                (lane == Lane::Editor
                    && analysis.indexes_source(&work.path)
                    && work.cancel.check().is_ok())
                .then(|| Arc::new(analysis.semantic_highlights(&work.path)))
            });
            let current = Arc::new(CurrentAnalysis {
                inputs: analysis.is_ok().then_some(inputs).flatten(),
                revision: work.revision,
                source_revision: session.source_revision(),
                path: work.path.clone(),
                analysis,
                highlights,
            });
            if work.cancel.check().is_ok()
                && (current.analysis.is_ok()
                    || !cached_for_path.is_some_and(|cached| cached.analysis.is_ok()))
            {
                *cached = Some(current.clone());
            }
            current
        };
        let CurrentAnalysis {
            analysis,
            highlights,
            ..
        } = current.as_ref();
        if let Some(missing) = work
            .unavailable
            .as_deref()
            .into_iter()
            .flatten()
            .find(|path| {
                current.inputs.as_ref().is_none_or(|graphs| {
                    let source = analysis::normalized(path);
                    graphs.iter().any(|graph| graph.contains(&source))
                })
            })
        {
            return Reply {
                lane,
                revision: work.revision,
                path: work.path,
                publication: Some(Publication {
                    inputs: current.inputs.clone(),
                    diagnostics: Some(Ok(Vec::new())),
                    highlights: None,
                    disk_sources: None,
                }),
                response: work.request.map(|request| {
                    QueryResponse::Value(missing_input_response(request.id, missing))
                }),
                reference_coverage: None,
                configuration_changed: session.take_configuration_change(),
            };
        }
        let document = &work.documents[&work.path].document;
        let publication = (lane == Lane::Editor
            && (publish_diagnostics || !reused && highlights.is_some()))
        .then(|| {
            nia_timing::time_stage(
                crate::timing_mode(),
                nia_timing::TimingLevel::Summary,
                "lsp.diagnostics.prepare",
                || Publication {
                    inputs: current.inputs.clone(),
                    diagnostics: publish_diagnostics.then(|| {
                        analysis
                            .as_ref()
                            .map(|analysis| analysis.diagnostics(&work.path, document))
                            .map_err(Clone::clone)
                    }),
                    highlights: highlights.clone(),
                    disk_sources: analysis
                        .as_ref()
                        .ok()
                        .map(|analysis| analysis.disk_sources()),
                },
            )
        });
        let mut reference_coverage = None;
        let semantic = work.request.take_if(|request| {
            matches!(
                request.method.as_str(),
                SEMANTIC_FULL | SEMANTIC_DELTA | SEMANTIC_RANGE
            )
        });
        let response = work
            .request
            .take()
            .map(|request| {
                if work.cancel.check().is_err() {
                    return Response::new_err(
                        request.id,
                        ErrorCode::RequestCanceled as i32,
                        "Request canceled".into(),
                    );
                }
                match analysis {
                    Ok(analysis) if request.method == RENAME => {
                        let params = match decode::<lsp_types::RenameParams>(request.params) {
                            Ok(params) => params,
                            Err(error) => {
                                return Response::new_err(
                                    request.id,
                                    ErrorCode::InvalidParams as i32,
                                    error.to_string(),
                                );
                            }
                        };
                        let result = session.rename(
                            analysis,
                            &work.documents,
                            Rename {
                                path: &work.path,
                                position: params.text_document_position.position,
                                new_name: &params.new_name,
                                folders: &work.folders,
                                versioned: work.versioned_edits,
                                resource_rename: work.resource_rename,
                            },
                            &work.cancel,
                        );
                        match result {
                            Ok(edit) => Response::new_ok(request.id, edit),
                            Err(error) => Response::new_err(
                                request.id,
                                ErrorCode::RequestFailed as i32,
                                error,
                            ),
                        }
                    }
                    Ok(analysis) if request.method == IMPLEMENTATION => {
                        let params =
                            match decode::<lsp_types::TextDocumentPositionParams>(request.params) {
                                Ok(params) => params,
                                Err(error) => {
                                    return Response::new_err(
                                        request.id,
                                        ErrorCode::InvalidParams as i32,
                                        error.to_string(),
                                    );
                                }
                            };
                        let result = session
                            .workspace_index(
                                &work.path,
                                &work.documents,
                                &work.folders,
                                &work.cancel,
                            )
                            .and_then(|index| {
                                let locations = index.implementations(
                                    analysis,
                                    &work.path,
                                    params.position,
                                    &work.cancel,
                                )?;
                                session.generated_workspace_locations(
                                    &index,
                                    &work.documents,
                                    locations,
                                    &work.cancel,
                                )
                            });
                        match result {
                            Ok(locations) => Response::new_ok(request.id, locations),
                            Err(error) => Response::new_err(
                                request.id,
                                ErrorCode::RequestFailed as i32,
                                error,
                            ),
                        }
                    }
                    Ok(analysis) if request.method == REFERENCES => {
                        match decode::<lsp_types::ReferenceParams>(request.params) {
                            Ok(params) => {
                                let position = params.text_document_position.position;
                                let include_declaration = params.context.include_declaration;
                                let Some(symbol) = analysis
                                    .reference_symbol(&work.path, position)
                                    .filter(|&symbol| analysis.rename_workspace_symbol(symbol))
                                else {
                                    return Response::new_ok(
                                        request.id,
                                        analysis.references(
                                            &work.path,
                                            position,
                                            include_declaration,
                                        ),
                                    );
                                };
                                let Some(target) = crate::workspace::symbol_site(analysis, symbol)
                                else {
                                    return Response::new_ok(
                                        request.id,
                                        Vec::<lsp_types::Location>::new(),
                                    );
                                };
                                let Some((source, name_span)) = analysis.declaration_source(symbol)
                                else {
                                    return Response::new_ok(
                                        request.id,
                                        Vec::<lsp_types::Location>::new(),
                                    );
                                };
                                let Some(name) = source.get(name_span.start..name_span.end) else {
                                    return Response::new_err(
                                        request.id,
                                        ErrorCode::RequestFailed as i32,
                                        "The reference target has an invalid source span".into(),
                                    );
                                };
                                let result = session
                                    .workspace_references(
                                        &work.path,
                                        &work.documents,
                                        &work.folders,
                                        target.clone(),
                                        name,
                                        &work.cancel,
                                    )
                                    .and_then(|index| {
                                        let references = index.references(
                                            analysis,
                                            &work.path,
                                            position,
                                            include_declaration,
                                            &work.cancel,
                                        )?;
                                        reference_coverage =
                                            index.reference_coverage_warning(&target.source);
                                        session.generated_workspace_locations(
                                            &index,
                                            &work.documents,
                                            references,
                                            &work.cancel,
                                        )
                                    });
                                match result {
                                    Ok(references) => Response::new_ok(request.id, references),
                                    Err(error) => Response::new_err(
                                        request.id,
                                        ErrorCode::RequestFailed as i32,
                                        error,
                                    ),
                                }
                            }
                            Err(error) => Response::new_err(
                                request.id,
                                ErrorCode::InvalidParams as i32,
                                error.to_string(),
                            ),
                        }
                    }
                    Ok(analysis) => {
                        let probe = matches!(request.method.as_str(), COMPLETION | CODE_ACTION)
                            .then(|| completion_probe.get_or_insert_with(|| session.isolated()));
                        query(analysis, &work, request, session, probe)
                    }
                    Err(error) => Response::new_err(
                        request.id,
                        ErrorCode::RequestFailed as i32,
                        error.clone(),
                    ),
                }
            })
            .map(QueryResponse::Value)
            .or_else(|| semantic.map(QueryResponse::Semantic));
        Reply {
            lane,
            revision: work.revision,
            path: work.path,
            publication,
            response,
            reference_coverage,
            configuration_changed: session.take_configuration_change(),
        }
    }
}

fn complete_declarations(
    session: &mut Session,
    probe: &mut Option<Session>,
    work: &Work,
    position: Position,
    presentation: &crate::completion::Presentation,
    analysis: Option<&Analysis>,
    member: Option<&crate::editing::MemberCompletion>,
) -> Option<lsp_types::CompletionResponse> {
    if let Some(analysis) = analysis {
        let probe = probe.get_or_insert_with(|| session.isolated());
        let items = probe.complete_bound(
            analysis,
            &work.documents,
            &work.path,
            position,
            &work.cancel,
        )?;
        if items.is_empty() {
            return None;
        }
        Some(lsp_types::CompletionResponse::Array(
            presentation.items(items),
        ))
    } else if let Some(member) = member {
        probe_members(session, probe, work, member, presentation)
    } else {
        let items = session
            .complete_installed_names(&work.path, position, &work.cancel)
            .ok()
            .flatten()?;
        Some(lsp_types::CompletionResponse::Array(
            presentation.items(items),
        ))
    }
}

fn probe_members(
    session: &Session,
    probe: &mut Option<Session>,
    work: &Work,
    member: &crate::editing::MemberCompletion,
    presentation: &crate::completion::Presentation,
) -> Option<lsp_types::CompletionResponse> {
    let probe = probe.get_or_insert_with(|| session.isolated());
    let items = probe.complete_members(&work.documents, &work.path, member, None, &work.cancel)?;
    Some(lsp_types::CompletionResponse::List(
        lsp_types::CompletionList {
            is_incomplete: true,
            items: presentation.items(items),
        },
    ))
}

fn workspace_callable_name(request: &Request, doc: &Document) -> Option<nia_span::Span> {
    if !matches!(request.method.as_str(), REFERENCES | RENAME) {
        return None;
    }
    let params: lsp_types::TextDocumentPositionParams = decode(request.params.clone()).ok()?;
    let offset = doc.lines.offset(&doc.text, params.position)?;
    let name = crate::editing::name_span(&doc.text, offset);
    let syntax = doc.syntax()?;
    if !syntax.errors.is_empty() {
        return None;
    }
    let declaration = crate::editing::CallableDeclaration::in_tree(&syntax.tree, name)?;
    // The full projection binds an implementation method's name to its
    // trait declaration. A declaration-only projection has no such mapping.
    (!declaration.is_trait_implementation()).then_some(name)
}

fn workspace_query(session: &mut Session, work: &Work, request: Request) -> Response {
    if matches!(request.method.as_str(), CALL_INCOMING | CALL_OUTGOING) {
        return expand_calls(session, work, request);
    }
    let result = if request.method == WILL_RENAME_FILES {
        decode::<lsp_types::RenameFilesParams>(request.params).map(|params| {
            session
                .will_rename_files(
                    params.files,
                    &work.documents,
                    &work.folders,
                    work.versioned_edits,
                    &work.cancel,
                )
                .map(|edit| json!(edit))
        })
    } else {
        decode::<lsp_types::WorkspaceSymbolParams>(request.params).map(|params| {
            session
                .workspace_symbols(&work.documents, &work.folders, &work.cancel)
                .and_then(|index| index.symbols(&params.query, &work.cancel))
                .map(|symbols| json!(symbols))
        })
    };
    match result {
        Ok(Ok(result)) => Response::new_ok(request.id, result),
        Ok(Err(error)) => Response::new_err(request.id, ErrorCode::RequestFailed as i32, error),
        Err(error) => Response::new_err(
            request.id,
            ErrorCode::InvalidParams as i32,
            error.to_string(),
        ),
    }
}

fn expand_calls(session: &mut Session, work: &Work, request: Request) -> Response {
    let incoming = request.method == CALL_INCOMING;
    let params = if incoming {
        decode::<CallHierarchyIncomingCallsParams>(request.params).map(|params| params.item)
    } else {
        decode::<CallHierarchyOutgoingCallsParams>(request.params).map(|params| params.item)
    };
    let (item, context) = match params.and_then(|mut item: CallHierarchyItem| {
        let context = decode::<CallHierarchyContext>(item.data.take().unwrap_or_default())?;
        Ok((item, context))
    }) {
        Ok(value) => value,
        Err(error) => {
            return Response::new_err(
                request.id,
                ErrorCode::InvalidParams as i32,
                error.to_string(),
            );
        }
    };
    if context.revision != work.revision {
        return Response::new_err(
            request.id,
            ErrorCode::ContentModified as i32,
            "Document changed since the call hierarchy was prepared".into(),
        );
    }
    let Some(anchor) = analysis::path(&context.anchor) else {
        return Response::new_err(
            request.id,
            ErrorCode::InvalidParams as i32,
            "Invalid call hierarchy anchor".into(),
        );
    };
    let calls = session
        .workspace_index(&anchor, &work.documents, &work.folders, &work.cancel)
        .and_then(|index| index.call_relations(&item, &context, incoming, &work.cancel));
    match calls {
        Ok(calls) if incoming => Response::new_ok(
            request.id,
            calls
                .into_iter()
                .map(|(from, from_ranges)| CallHierarchyIncomingCall { from, from_ranges })
                .collect::<Vec<_>>(),
        ),
        Ok(calls) => Response::new_ok(
            request.id,
            calls
                .into_iter()
                .map(|(to, from_ranges)| CallHierarchyOutgoingCall { to, from_ranges })
                .collect::<Vec<_>>(),
        ),
        Err(error) => Response::new_err(request.id, ErrorCode::RequestFailed as i32, error),
    }
}

fn query(
    analysis: &Analysis,
    work: &Work,
    request: Request,
    session: &mut Session,
    probe: Option<&mut Session>,
) -> Response {
    let path = &work.path;
    let Request { id, method, params } = request;
    let result = match method.as_str() {
        DEFINITION | TYPE_DEFINITION => decode::<lsp_types::TextDocumentPositionParams>(params)
            .map(|params| {
                let locations = nia_query::with_cancellation(Some(work.cancel.token()), || {
                    Ok(if method == DEFINITION {
                        analysis
                            .definition(path, params.position)
                            .map(|location| vec![location])
                    } else {
                        analysis.type_definition(path, params.position)
                    })
                })
                .ok()
                .flatten();
                json!(locations.map(|locations| {
                    let mut projected: Vec<_> = locations
                        .into_iter()
                        .map(|location| {
                            session.generated_location(
                                |source| analysis.source_text(source),
                                &work.documents,
                                location,
                            )
                        })
                        .collect();
                    if projected.len() == 1 {
                        lsp_types::GotoDefinitionResponse::Scalar(projected.pop().unwrap())
                    } else {
                        lsp_types::GotoDefinitionResponse::Array(projected)
                    }
                }))
            }),
        HOVER => decode::<lsp_types::TextDocumentPositionParams>(params).map(|params| {
            json!(
                nia_query::with_cancellation(Some(work.cancel.token()), || {
                    Ok(analysis.hover(path, params.position))
                })
                .ok()
                .flatten()
            )
        }),
        DOCUMENT_HIGHLIGHT => decode::<lsp_types::TextDocumentPositionParams>(params)
            .map(|params| json!(analysis.document_highlights(path, params.position))),
        PREPARE_RENAME => decode::<lsp_types::TextDocumentPositionParams>(params).map(|params| {
            json!(analysis.prepare_rename(path, params.position, work.resource_rename))
        }),
        COMPLETION => decode::<lsp_types::CompletionParams>(params).map(|params| {
            let items = probe.expect("completion probe").complete(
                analysis,
                &work.documents,
                path,
                params.text_document_position.position,
                &work.cancel,
            );
            json!(items.map(|items| work.completion.items(items)))
        }),
        INLAY_HINT => decode::<lsp_types::InlayHintParams>(params)
            .map(|params| json!(analysis.inlay_hints(path, params.range, &work.cancel))),
        CALL_PREPARE => decode::<CallHierarchyPrepareParams>(params).map(|params| {
            let item = analysis.prepare_call_hierarchy(
                path,
                params.text_document_position_params.position,
                work.revision,
            );
            json!(item.into_iter().collect::<Vec<_>>())
        }),
        CODE_ACTION => decode::<lsp_types::CodeActionParams>(params).map(|params| {
            json!(probe.expect("code action probe").code_actions(
                analysis,
                &work.documents,
                path,
                &params,
                work.versioned_edits,
                &work.cancel,
            ))
        }),
        SIGNATURE_HELP => decode::<lsp_types::SignatureHelpParams>(params).map(|params| {
            json!(analysis.signature_help(path, params.text_document_position_params.position))
        }),
        _ => return Response::new_err(id, ErrorCode::MethodNotFound as i32, method),
    };
    match result {
        Ok(value) => Response::new_ok(id, value),
        Err(error) => Response::new_err(id, ErrorCode::InvalidParams as i32, error.to_string()),
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> serde_json::Result<T> {
    serde_json::from_value(value)
}

#[derive(Default)]
struct Server {
    folders: Vec<PathBuf>,
    versioned_edits: bool,
    resource_rename: bool,
    completion_presentation: Arc<crate::completion::Presentation>,
    structure: StructureOptions,
    semantic_refresh: bool,
    semantic_delta: bool,
    token_results: HashMap<PathBuf, SemanticTokens>,
    token_sequence: u64,
    highlights: HashMap<PathBuf, Arc<Resolved>>,
    syntax_sent: BTreeSet<PathBuf>,
    refresh_needed: bool,
    refresh_request: Option<RequestId>,
    refresh_sequence: u64,
    documents: Arc<Documents>,
    dirty: BTreeSet<PathBuf>,
    diagnostic_inputs: HashMap<PathBuf, Vec<Arc<BTreeSet<String>>>>,
    edited: Option<PathBuf>,
    // Latest client version for each buffer missing an applicable edit.
    missing_text: BTreeMap<PathBuf, i32>,
    diagnostics_after: Option<Instant>,
    pending: VecDeque<(PathBuf, u64, Request)>,
    editor: Option<Active>,
    workspace: Option<Active>,
    syntax: Option<Active>,
    revision: u64,
    editor_disk_changes: DiskChanges,
    workspace_disk_changes: DiskChanges,
    release_analysis: bool,
    watcher: Option<Watcher>,
}

struct Active {
    request: Option<RequestId>,
    // Positional requests that can be retried while their cursor stays valid.
    retry: Option<Request>,
    syntax_only: bool,
    path: PathBuf,
    valid_through: u64,
    client_canceled: bool,
    cancel: Cancellation,
}

impl Server {
    fn semantic_tokens(&mut self, path: &std::path::Path, request: Request) -> Response {
        let params = match request.method.as_str() {
            SEMANTIC_RANGE => decode::<SemanticTokensRangeParams>(request.params)
                .map(|params| (Some(params.range), None)),
            SEMANTIC_DELTA => decode::<SemanticTokensDeltaParams>(request.params)
                .map(|params| (None, Some(params.previous_result_id))),
            _ => decode::<SemanticTokensParams>(request.params).map(|_| (None, None)),
        };
        let (range, previous) = match params {
            Ok(params) => params,
            Err(error) => {
                return Response::new_err(
                    request.id,
                    ErrorCode::InvalidParams as i32,
                    error.to_string(),
                );
            }
        };
        let doc = &self.documents[path].document;
        let span = if let Some(range) = range {
            let start = doc.lines.offset(&doc.text, range.start);
            let end = doc.lines.offset(&doc.text, range.end);
            match (start, end) {
                (Some(start), Some(end)) if start <= end => Some(nia_span::Span::new(start, end)),
                _ => {
                    return Response::new_err(
                        request.id,
                        ErrorCode::InvalidParams as i32,
                        "Invalid semantic tokens range".into(),
                    );
                }
            }
        } else {
            None
        };
        let resolved = self.highlights.get(path);
        if resolved.is_none() && self.semantic_refresh {
            self.syntax_sent.insert(path.to_owned());
        }
        let mut tokens = doc.semantic_tokens(resolved.map(Arc::as_ref), span);
        if span.is_some() || !self.semantic_delta {
            return Response::new_ok(request.id, tokens);
        }
        self.token_sequence += 1;
        let result_id = self.token_sequence.to_string();
        let edits = previous.and_then(|previous| {
            let base = self.token_results.get(path)?;
            if base.result_id.as_deref()? != previous {
                return None;
            }
            highlight::token_edits(&base.data, &tokens.data)
        });
        tokens.result_id = Some(result_id.clone());
        let response = if let Some(edits) = edits {
            Response::new_ok(
                request.id,
                SemanticTokensDelta {
                    result_id: Some(result_id),
                    edits,
                },
            )
        } else {
            Response::new_ok(request.id, &tokens)
        };
        self.token_results.insert(path.to_owned(), tokens);
        response
    }

    fn serve(
        &mut self,
        connection: &Connection,
        workers: [&Sender<WorkerMessage>; 3],
        replies: &Receiver<Reply>,
    ) -> Result<(), Error> {
        let watch_request = RequestId::from(WATCH_REQUEST.to_owned());
        loop {
            let disk_changes = self
                .watcher
                .as_ref()
                .map_or_else(never, |watcher| watcher.changes().clone());
            let diagnostics_ready = self
                .diagnostics_after
                .filter(|_| self.editor.is_none() && !self.dirty.is_empty())
                .map_or_else(never, at);
            select! {
                recv(connection.receiver) -> message => match message? {
                    Message::Request(request) => {
                        if request.method == "shutdown" {
                            self.cancel_active();
                            finish_shutdown(connection, request)?;
                            break;
                        }
                        self.request(connection, request)?;
                    }
                    Message::Notification(notification) => {
                        if notification.method == "exit" {
                            return Err("received exit before shutdown".into());
                        }
                        self.notification(connection, notification)?;
                    }
                    Message::Response(response) => {
                        if self.refresh_request.as_ref() == Some(&response.id) {
                            self.refresh_request = None;
                        }
                        if response.id == watch_request
                            && response.response_result.is_err() && self.watcher.is_none()
                        {
                            let watcher = Watcher::start()?;
                            for (path, inputs) in &self.diagnostic_inputs {
                                watcher.update(path, inputs.clone(), None);
                            }
                            self.watcher = Some(watcher);
                        }
                    }
                },
                recv(replies) -> reply => {
                    self.reply(connection, reply?)?;
                },
                recv(diagnostics_ready) -> _ => {},
                recv(disk_changes) -> paths => {
                    let mut paths = paths?;
                    paths.retain(|path| !self.documents.contains_key(path));
                    if !paths.is_empty() {
                        self.disk_changed(DiskChanges::Sources(Arc::new(paths)));
                    }
                },
            }
            let diagnostics = self
                .diagnostics_after
                .is_some_and(|deadline| deadline <= Instant::now());
            self.schedule(connection, workers, diagnostics)?;
            self.refresh_highlights(connection)?;
        }
        Ok(())
    }

    fn request(&mut self, connection: &Connection, request: Request) -> Result<(), Error> {
        if request.method == "initialize" {
            connection.sender.send(
                Response::new_err(
                    request.id,
                    ErrorCode::InvalidRequest as i32,
                    "The language server is already initialized".into(),
                )
                .into(),
            )?;
            return Ok(());
        }
        if request.method == COMPLETION_RESOLVE {
            let response = decode::<Value>(request.params)
                .and_then(|mut value| {
                    let item = decode::<lsp_types::CompletionItem>(value.clone())?;
                    if let Some(documentation) =
                        self.completion_presentation.resolve_documentation(&item)
                    {
                        value["documentation"] = serde_json::to_value(documentation)
                            .expect("completion documentation is serializable");
                    }
                    Ok(value)
                })
                .map_or_else(
                    |error| {
                        Response::new_err(
                            request.id.clone(),
                            ErrorCode::InvalidParams as i32,
                            error.to_string(),
                        )
                    },
                    |item| Response::new_ok(request.id.clone(), item),
                );
            connection.sender.send(response.into())?;
            return Ok(());
        }
        if matches!(
            request.method.as_str(),
            WORKSPACE_SYMBOL | WILL_RENAME_FILES | CALL_INCOMING | CALL_OUTGOING
        ) {
            if let Some((missing, _)) = self.missing_text.first_key_value() {
                connection
                    .sender
                    .send(missing_input_response(request.id, missing).into())?;
                return Ok(());
            }
            self.pending
                .push_back((PathBuf::new(), self.revision, request));
            return Ok(());
        }
        if !matches!(
            request.method.as_str(),
            DEFINITION
                | TYPE_DEFINITION
                | IMPLEMENTATION
                | REFERENCES
                | DOCUMENT_HIGHLIGHT
                | RENAME
                | PREPARE_RENAME
                | HOVER
                | COMPLETION
                | INLAY_HINT
                | CALL_PREPARE
                | CODE_ACTION
                | FORMATTING
                | RANGE_FORMATTING
                | SELECTION_RANGE
                | SIGNATURE_HELP
                | "textDocument/documentSymbol"
                | "textDocument/foldingRange"
                | SEMANTIC_FULL
                | SEMANTIC_DELTA
                | SEMANTIC_RANGE
        ) {
            connection.sender.send(
                Response::new_err(request.id, ErrorCode::MethodNotFound as i32, request.method)
                    .into(),
            )?;
            return Ok(());
        }
        let path = request
            .params
            .pointer("/textDocument/uri")
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<Uri>().ok())
            .and_then(|uri| analysis::path(&uri));
        let Some(path) = path.filter(|path| self.documents.contains_key(path)) else {
            connection.sender.send(
                Response::new_err(
                    request.id,
                    ErrorCode::InvalidParams as i32,
                    "Nia source document is not open".into(),
                )
                .into(),
            )?;
            return Ok(());
        };
        if let Some(missing) = self.unavailable_input(&path, &request) {
            connection
                .sender
                .send(missing_input_response(request.id, missing).into())?;
            return Ok(());
        }
        if let Some(active) = &self.editor
            && active.request.is_none()
            && (matches!(request.method.as_str(), COMPLETION | SIGNATURE_HELP)
                || (active.path != path
                    && matches!(
                        request.method.as_str(),
                        DEFINITION | TYPE_DEFINITION | HOVER
                    )))
        {
            active.cancel.cancel();
        }
        if matches!(
            request.method.as_str(),
            SEMANTIC_FULL | SEMANTIC_DELTA | SEMANTIC_RANGE
        ) {
            if self.highlights.contains_key(&path)
                || self.semantic_refresh && self.dirty.contains(&path)
            {
                connection
                    .sender
                    .send(self.semantic_tokens(&path, request).into())?;
            } else {
                self.pending.push_back((path, self.revision, request));
            }
            return Ok(());
        }
        self.pending.push_back((path, self.revision, request));
        Ok(())
    }

    fn notification(
        &mut self,
        connection: &Connection,
        notification: Notification,
    ) -> Result<(), Error> {
        let result = match notification.method.as_str() {
            "textDocument/didOpen" => {
                decode::<DidOpenTextDocumentParams>(notification.params).map(|params| {
                    let document = params.text_document;
                    if let Some(path) = analysis::path(&document.uri) {
                        self.missing_text.remove(&path);
                        Arc::make_mut(&mut self.documents).insert(
                            path.clone(),
                            OpenDocument {
                                uri: document.uri,
                                document: Document::new(document.version, document.text),
                            },
                        );
                        self.token_results.remove(&path);
                        self.invalidate_edit(&path);
                    }
                })
            }
            "textDocument/didChange" => {
                match decode::<DidChangeTextDocumentParams>(notification.params) {
                    Ok(params) => {
                        self.change_document(connection, params)?;
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            "textDocument/didSave" => {
                decode::<DidSaveTextDocumentParams>(notification.params).map(|params| {
                    if let Some(path) = analysis::path(&params.text_document.uri) {
                        if let Some(text) = params.text
                            && let Some(version) = self.missing_text.remove(&path)
                            && let Some(open) = Arc::make_mut(&mut self.documents).get_mut(&path)
                        {
                            open.document = Document::new(version, text);
                        }
                        self.disk_changed(DiskChanges::Sources(Arc::new(BTreeSet::from([path]))));
                    }
                })
            }
            "workspace/didRenameFiles" => {
                match decode::<lsp_types::RenameFilesParams>(notification.params) {
                    Ok(params) => {
                        self.did_rename_files(connection, params)?;
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            "workspace/didChangeWatchedFiles" => {
                decode::<DidChangeWatchedFilesParams>(notification.params).map(|params| {
                    let mut sources = BTreeSet::new();
                    for event in &params.changes {
                        let Some(path) = analysis::path(&event.uri) else {
                            continue;
                        };
                        if path.file_name().is_some_and(|name| {
                            name == "nia.toml" || name == "nia.lock" || name == "build-plan.bin"
                        }) {
                            self.disk_changed(DiskChanges::Configuration);
                            return;
                        }
                        if path.extension().is_some_and(|extension| extension == "nia") {
                            if event.typ != lsp_types::FileChangeType::CHANGED {
                                self.disk_changed(DiskChanges::Configuration);
                                return;
                            }
                            sources.insert(path);
                        }
                    }
                    if !sources.is_empty() {
                        self.disk_changed(DiskChanges::Sources(Arc::new(sources)));
                    }
                })
            }
            "textDocument/didClose" => {
                match decode::<DidCloseTextDocumentParams>(notification.params) {
                    Ok(params) => {
                        let uri = params.text_document.uri;
                        if let Some(path) = analysis::path(&uri)
                            && self.documents.contains_key(&path)
                        {
                            Arc::make_mut(&mut self.documents).remove(&path);
                            if let Some(watcher) = &self.watcher {
                                watcher.update(&path, Vec::new(), None);
                            }
                            self.missing_text.remove(&path);
                            self.token_results.remove(&path);
                            publish(connection, uri, None, Vec::new())?;
                            self.invalidate();
                            self.release_analysis |= self.documents.is_empty();
                        }
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            "workspace/didChangeWorkspaceFolders" => decode::<
                lsp_types::DidChangeWorkspaceFoldersParams,
            >(notification.params)
            .map(|params| {
                for folder in params.event.removed {
                    if let Some(path) = analysis::path(&folder.uri) {
                        self.folders.retain(|folder| *folder != path);
                    }
                }
                self.folders.extend(
                    params
                        .event
                        .added
                        .into_iter()
                        .filter_map(|folder| analysis::path(&folder.uri)),
                );
                self.invalidate();
                self.token_results.clear();
                self.release_analysis = true;
            }),
            "$/cancelRequest" => match decode::<Cancel>(notification.params) {
                Ok(params) => {
                    for active in [&mut self.editor, &mut self.workspace, &mut self.syntax]
                        .into_iter()
                        .flatten()
                    {
                        if active.request.as_ref() == Some(&params.id) {
                            active.client_canceled = true;
                            active.cancel.cancel();
                        }
                    }
                    if let Some(index) = self
                        .pending
                        .iter()
                        .position(|(_, _, request)| request.id == params.id)
                    {
                        self.pending.remove(index);
                        connection.sender.send(
                            Response::new_err(
                                params.id,
                                ErrorCode::RequestCanceled as i32,
                                "Request canceled".into(),
                            )
                            .into(),
                        )?;
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            },
            _ => Ok(()),
        };
        if let Err(error) = result {
            eprintln!("{}: {error}", notification.method);
        }
        Ok(())
    }

    fn change_document(
        &mut self,
        connection: &Connection,
        params: DidChangeTextDocumentParams,
    ) -> Result<(), Error> {
        let Some(path) = analysis::path(&params.text_document.uri) else {
            return Ok(());
        };
        let Some(open) = self.documents.get(&path) else {
            return Ok(());
        };
        let version = params.text_document.version;
        let missing = self.missing_text.get(&path).copied();
        if version <= missing.unwrap_or(open.document.version) {
            return Ok(());
        }
        let mut changes = params.content_changes;
        // A complete replacement supersedes every preceding range, even
        // when the client puts it in the middle of a notification.
        let replacement = changes.iter().rposition(|change| change.range.is_none());
        if let Some(index) = replacement {
            changes.drain(..index);
        }
        if (missing.is_none() || replacement.is_some())
            && let Some(current) = open.document.changed(version, changes)
        {
            Arc::make_mut(&mut self.documents)
                .get_mut(&path)
                .expect("open document")
                .document = current;
            self.missing_text.remove(&path);
            if missing.is_some() {
                self.invalidate();
            } else {
                self.invalidate_edit(&path);
            }
            return Ok(());
        }
        self.missing_text.insert(path.clone(), version);
        self.invalidate_edit(&path);
        if missing.is_none() {
            let source = analysis::normalized(&path);
            for (document, open) in self.documents.iter() {
                if self.document_depends_on(document, &source) {
                    publish(connection, open.uri.clone(), None, Vec::new())?;
                }
            }
            connection.sender.send(Notification::new("window/showMessage".into(), json!({
                "type": 2,
                "message": format!("An edit to {} could not be applied. Save or reopen the file to resume analysis.", analysis::normalized(&path)),
            })).into())?;
        }
        Ok(())
    }

    fn invalidate(&mut self) {
        self.invalidate_with_retry(workspace_retry);
    }

    fn invalidate_with_retry(&mut self, retry: fn(&str) -> bool) {
        self.edited = None;
        self.diagnostic_inputs.clear();
        let previous = self.revision;
        self.revision += 1;
        for (path, revision, request) in &mut self.pending {
            if *revision == previous && self.documents.contains_key(path) && retry(&request.method)
            {
                *revision = self.revision;
            }
        }
        for active in [&mut self.editor, &mut self.workspace, &mut self.syntax]
            .into_iter()
            .flatten()
        {
            if active.valid_through == previous
                && self.documents.contains_key(&active.path)
                && let Some(request) = &active.retry
                && retry(&request.method)
            {
                active.valid_through = self.revision;
            }
            active.cancel.cancel();
        }
        self.dirty.clear();
        self.dirty.extend(
            self.documents
                .keys()
                .filter(|path| !self.missing_text.contains_key(*path))
                .cloned(),
        );
        self.diagnostics_after =
            (!self.dirty.is_empty()).then(|| Instant::now() + DIAGNOSTIC_DEBOUNCE);
        self.highlights.clear();
        self.syntax_sent.clear();
        self.refresh_needed = false;
    }

    fn invalidate_edit(&mut self, path: &std::path::Path) {
        let previous = self.revision;
        self.revision += 1;
        for (origin, revision, request) in &mut self.pending {
            if *revision == previous
                && origin != path
                && (syntax_request(&request.method) || workspace_retry(&request.method))
            {
                *revision = self.revision;
            }
        }
        for active in [&mut self.editor, &mut self.workspace, &mut self.syntax]
            .into_iter()
            .flatten()
        {
            if active.valid_through == previous
                && active.path != path
                && (active.syntax_only
                    || active
                        .retry
                        .as_ref()
                        .is_some_and(|request| workspace_retry(&request.method)))
            {
                active.valid_through = self.revision;
                if active.syntax_only {
                    continue;
                }
            }
            active.cancel.cancel();
        }
        let source = analysis::normalized(path);
        for open in self.documents.keys() {
            if self.document_depends_on(open, &source) {
                if self.missing_dependency(open).is_none() {
                    self.dirty.insert(open.clone());
                } else {
                    self.dirty.remove(open);
                }
                self.highlights.remove(open);
                self.syntax_sent.remove(open);
            }
        }
        self.edited = Some(path.to_owned());
        self.diagnostics_after = Some(Instant::now() + DIAGNOSTIC_DEBOUNCE);
    }

    fn document_depends_on(&self, document: &std::path::Path, source: &str) -> bool {
        document == std::path::Path::new(source)
            || self
                .diagnostic_inputs
                .get(document)
                .is_none_or(|graphs| graphs.iter().any(|inputs| inputs.contains(source)))
    }

    fn missing_dependency(&self, document: &std::path::Path) -> Option<&PathBuf> {
        self.missing_text.keys().find(|source| {
            *source == document
                || self.diagnostic_inputs.get(document).is_some_and(|graphs| {
                    let source = analysis::normalized(source);
                    graphs.iter().any(|inputs| inputs.contains(&source))
                })
        })
    }

    fn unavailable_input(&self, path: &std::path::Path, request: &Request) -> Option<&PathBuf> {
        if Lane::for_request(request) == Lane::Workspace {
            self.missing_text.first_key_value().map(|(path, _)| path)
        } else if syntax_request(&request.method) {
            self.missing_text.get_key_value(path).map(|(path, _)| path)
        } else {
            self.missing_dependency(path)
        }
    }

    fn cancel_active(&self) {
        for active in [&self.editor, &self.workspace, &self.syntax]
            .into_iter()
            .flatten()
        {
            active.cancel.cancel();
        }
    }

    fn disk_changed(&mut self, changes: DiskChanges) {
        self.editor_disk_changes.merge(&changes);
        self.workspace_disk_changes.merge(&changes);
        self.invalidate_with_retry(disk_change_retry);
        self.refresh_needed = self.semantic_refresh && !self.documents.is_empty();
    }

    fn did_rename_files(
        &mut self,
        connection: &Connection,
        params: lsp_types::RenameFilesParams,
    ) -> Result<(), Error> {
        let moves: Vec<_> = crate::rename::file_moves(params.files)
            .into_iter()
            .collect();
        let relocated: Vec<_> = self
            .documents
            .keys()
            .filter_map(|old| {
                let new = crate::rewrite::relocated(&analysis::normalized(old), &moves)?;
                let uri = analysis::uri(&new)?;
                (old != &new).then(|| (old.clone(), new, uri))
            })
            .collect();
        let mut moved = Vec::new();
        for (old, new, uri) in relocated {
            if let Some(mut open) = Arc::make_mut(&mut self.documents).remove(&old) {
                if let Some(watcher) = &self.watcher {
                    watcher.update(&old, Vec::new(), None);
                }
                let missing = self.missing_text.remove(&old);
                self.token_results.remove(&old);
                publish(connection, open.uri, None, Vec::new())?;
                open.uri = uri;
                moved.push((new, open, missing));
            }
        }
        for (path, open, missing) in moved {
            // A client may have opened the destination before sending its file notification.
            if let std::collections::btree_map::Entry::Vacant(slot) =
                Arc::make_mut(&mut self.documents).entry(path)
            {
                if let Some(version) = missing {
                    self.missing_text.insert(slot.key().clone(), version);
                }
                slot.insert(open);
            }
        }
        self.disk_changed(DiskChanges::Configuration);
        Ok(())
    }

    fn refresh_highlights(&mut self, connection: &Connection) -> Result<(), Error> {
        if self.refresh_needed && self.refresh_request.is_none() {
            self.refresh_sequence += 1;
            let id = RequestId::from(format!("nia-semantic-refresh-{}", self.refresh_sequence));
            connection
                .sender
                .send(Request::new(id.clone(), SEMANTIC_REFRESH.to_owned(), ()).into())?;
            self.refresh_request = Some(id);
            self.refresh_needed = false;
        }
        Ok(())
    }

    fn schedule(
        &mut self,
        connection: &Connection,
        [editor, workspace, syntax]: [&Sender<WorkerMessage>; 3],
        diagnostics: bool,
    ) -> Result<(), Error> {
        if std::mem::take(&mut self.release_analysis) {
            self.editor_disk_changes = DiskChanges::None;
            self.workspace_disk_changes = DiskChanges::None;
            editor.send(WorkerMessage::ReleaseAnalysis)?;
            workspace.send(WorkerMessage::ReleaseAnalysis)?;
        }
        let unavailable = (!self.missing_text.is_empty())
            .then(|| Arc::new(self.missing_text.keys().cloned().collect()));
        for (lane, active, worker, disk_changes) in [
            (
                Lane::Editor,
                &mut self.editor,
                editor,
                Some(&mut self.editor_disk_changes),
            ),
            (
                Lane::Workspace,
                &mut self.workspace,
                workspace,
                Some(&mut self.workspace_disk_changes),
            ),
            (Lane::Syntax, &mut self.syntax, syntax, None),
        ] {
            if active.is_some() {
                continue;
            }
            let work = loop {
                if let Some(index) = self
                    .pending
                    .iter()
                    .position(|(_, _, request)| Lane::for_request(request) == lane)
                {
                    let (path, revision, request) =
                        self.pending.remove(index).expect("pending request");
                    if revision == self.revision {
                        if lane == Lane::Workspace
                            && let Some((missing, _)) = self.missing_text.first_key_value()
                        {
                            connection
                                .sender
                                .send(missing_input_response(request.id, missing).into())?;
                            continue;
                        }
                        break Some((path, Some(request)));
                    }
                    connection.sender.send(
                        Response::new_err(
                            request.id,
                            ErrorCode::ContentModified as i32,
                            "Document changed before analysis".into(),
                        )
                        .into(),
                    )?;
                } else if diagnostics
                    && lane == Lane::Editor
                    && let Some(path) = self
                        .edited
                        .take()
                        .filter(|path| self.dirty.contains(path))
                        .or_else(|| self.dirty.first().cloned())
                {
                    break Some((path, None));
                } else {
                    break None;
                }
            };
            let Some((path, request)) = work else {
                continue;
            };
            let dispatched_at = if request.is_none() && crate::timing_mode().enabled() {
                let now = Instant::now();
                if let Some(deadline) = self.diagnostics_after {
                    nia_timing::emit_timing("lsp.diagnostics.debounce", DIAGNOSTIC_DEBOUNCE);
                    nia_timing::emit_timing(
                        "lsp.diagnostics.ready_wait",
                        now.saturating_duration_since(deadline),
                    );
                }
                Some(now)
            } else {
                None
            };
            let cancel = Cancellation::default();
            *active = Some(Active {
                request: request.as_ref().map(|request| request.id.clone()),
                retry: request
                    .as_ref()
                    .filter(|request| disk_change_retry(&request.method))
                    .cloned(),
                syntax_only: request
                    .as_ref()
                    .is_some_and(|request| syntax_request(&request.method)),
                path: path.clone(),
                valid_through: self.revision,
                client_canceled: false,
                cancel: cancel.clone(),
            });
            worker.send(WorkerMessage::Analyze(Work {
                structure: self.structure,
                dispatched_at,
                diagnostics_pending: self.dirty.contains(&path),
                revision: self.revision,
                disk_changes: disk_changes.map(std::mem::take).unwrap_or_default(),
                documents: Arc::clone(&self.documents),
                unavailable: unavailable.clone(),
                path,
                request,
                folders: self.folders.clone(),
                versioned_edits: self.versioned_edits,
                resource_rename: self.resource_rename,
                completion: Arc::clone(&self.completion_presentation),
                cancel,
            }))?;
        }
        Ok(())
    }

    fn reply(&mut self, connection: &Connection, reply: Reply) -> Result<(), Error> {
        let active = match reply.lane {
            Lane::Editor => self.editor.take(),
            Lane::Workspace => self.workspace.take(),
            Lane::Syntax => self.syntax.take(),
        };
        let canceled = active
            .as_ref()
            .is_some_and(|active| active.cancel.check().is_err());
        if reply.lane == Lane::Editor
            && canceled
            && reply.revision == self.revision
            && active
                .as_ref()
                .is_some_and(|active| active.request.is_none())
            && self.documents.contains_key(&reply.path)
        {
            self.dirty.insert(reply.path.clone());
        }
        if reply.lane == Lane::Editor
            && !canceled
            && reply.revision == self.revision
            && let Some(open) = self.documents.get(&reply.path)
            && let Some(publication) = reply.publication
        {
            if self.syntax_sent.remove(&reply.path)
                && publication.highlights.as_ref().map_or_else(
                    || matches!(&publication.diagnostics, Some(Ok(_))),
                    |highlights| open.document.has_refinements(highlights),
                )
            {
                self.refresh_needed = true;
            }
            if let Some(highlights) = publication.highlights {
                self.highlights.insert(reply.path.clone(), highlights);
            }
            if let Some(diagnostics) = publication.diagnostics {
                self.dirty.remove(&reply.path);
                if let Some(inputs) = publication.inputs {
                    if let Some(watcher) = &self.watcher {
                        watcher.update(&reply.path, inputs.clone(), publication.disk_sources);
                    }
                    self.diagnostic_inputs.insert(reply.path.clone(), inputs);
                } else {
                    self.diagnostic_inputs.remove(&reply.path);
                }
                let diagnostics = diagnostics.unwrap_or_else(|error| {
                    vec![Diagnostic {
                        source: Some("nia-lsp".into()),
                        severity: Some(lsp_types::DiagnosticSeverity::ERROR),
                        message: error,
                        ..Diagnostic::default()
                    }]
                });
                nia_timing::time_stage(
                    crate::timing_mode(),
                    nia_timing::TimingLevel::Summary,
                    "lsp.diagnostics.enqueue_notification",
                    || {
                        publish(
                            connection,
                            open.uri.clone(),
                            Some(open.document.version),
                            diagnostics,
                        )
                    },
                )?;
            }
        }
        if let Some(response) = reply.response {
            let current_origin = active
                .as_ref()
                .filter(|active| active.valid_through == self.revision);
            let client_canceled = active.as_ref().is_some_and(|active| active.client_canceled);
            // Only invalidations that preserved the request's cursor advance
            // valid_through. Recompute those requests with the new inputs.
            if reply.revision != self.revision
                && !client_canceled
                && let Some(request) = current_origin.and_then(|active| active.retry.as_ref())
                && !reply.configuration_changed
            {
                self.pending
                    .push_front((reply.path, self.revision, request.clone()));
                return Ok(());
            }
            let current_syntax = current_origin.is_some_and(|active| active.syntax_only);
            let code = if client_canceled {
                Some((ErrorCode::RequestCanceled, "Request canceled"))
            } else if reply.revision != self.revision && !current_syntax {
                Some((
                    ErrorCode::ContentModified,
                    "Document changed during analysis",
                ))
            } else if canceled {
                Some((ErrorCode::RequestCanceled, "Request canceled"))
            } else {
                None
            };
            let response = if let Some((code, message)) = code {
                Response::new_err(response.into_id(), code as i32, message.into())
            } else {
                if let Some(message) = reply.reference_coverage {
                    connection.sender.send(
                        Notification::new(
                            "window/logMessage".into(),
                            lsp_types::LogMessageParams {
                                typ: lsp_types::MessageType::WARNING,
                                message,
                            },
                        )
                        .into(),
                    )?;
                }
                match response {
                    QueryResponse::Value(response) => response,
                    QueryResponse::Semantic(request) => self.semantic_tokens(&reply.path, request),
                }
            };
            connection.sender.send(response.into())?;
        }
        if reply.configuration_changed {
            self.disk_changed(DiskChanges::Configuration);
        }
        Ok(())
    }
}

fn missing_input_response(id: RequestId, path: &std::path::Path) -> Response {
    Response::new_err(
        id,
        ErrorCode::ContentModified as i32,
        format!(
            "Waiting for the current text of {}",
            analysis::normalized(path)
        ),
    )
}

fn finish_shutdown(connection: &Connection, request: Request) -> Result<(), Error> {
    connection
        .sender
        .send(Response::new_ok(request.id, ()).into())?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match connection.receiver.recv_deadline(deadline)? {
            Message::Notification(notification) if notification.method == "exit" => return Ok(()),
            Message::Request(request) => connection.sender.send(
                Response::new_err(
                    request.id,
                    ErrorCode::InvalidRequest as i32,
                    "Nia language server is shutting down".into(),
                )
                .into(),
            )?,
            Message::Notification(_) | Message::Response(_) => {}
        }
    }
}

#[derive(serde::Deserialize)]
struct Cancel {
    id: RequestId,
}

fn publish(
    connection: &Connection,
    uri: Uri,
    version: Option<i32>,
    diagnostics: Vec<Diagnostic>,
) -> Result<(), Error> {
    connection.sender.send(
        Notification::new(
            "textDocument/publishDiagnostics".into(),
            PublishDiagnosticsParams::new(uri, diagnostics, version),
        )
        .into(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_schedule_the_edited_file_before_its_callers() {
        let mut server = Server::default();
        let root = std::env::current_dir().unwrap();
        let caller = root.join("a.nia");
        let unrelated = root.join("b.nia");
        let edited = root.join("z.nia");
        for (path, sources) in [
            (
                &caller,
                vec![analysis::normalized(&caller), analysis::normalized(&edited)],
            ),
            (&unrelated, vec![analysis::normalized(&unrelated)]),
            (&edited, vec![analysis::normalized(&edited)]),
        ] {
            Arc::make_mut(&mut server.documents).insert(
                path.clone(),
                OpenDocument {
                    uri: analysis::uri(path).unwrap(),
                    document: Document::new(1, String::new()),
                },
            );
            server
                .diagnostic_inputs
                .insert(path.clone(), vec![Arc::new(sources.into_iter().collect())]);
        }
        server.invalidate_edit(&edited);
        assert_eq!(server.dirty, BTreeSet::from([caller, edited.clone()]));
        let (connection, _client) = Connection::memory();
        let (editor, jobs) = unbounded();
        let (workspace, _) = unbounded();
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(work) = jobs.try_recv().unwrap() else {
            panic!("expected analysis");
        };
        assert_eq!(work.path, edited);
    }

    #[test]
    fn navigation_interrupts_diagnostics_for_another_document() {
        let (connection, _) = Connection::memory();
        let (editor, jobs) = unbounded();
        let (workspace, _) = unbounded();
        let mut server = Server::default();
        let root = std::env::current_dir().unwrap();
        let active_uri = analysis::uri(&root.join("active.nia")).unwrap();
        let other_uri = analysis::uri(&root.join("other.nia")).unwrap();
        let active_path = analysis::path(&active_uri).unwrap();
        let other_path = analysis::path(&other_uri).unwrap();
        for (path, uri) in [(&active_path, active_uri), (&other_path, other_uri.clone())] {
            Arc::make_mut(&mut server.documents).insert(
                path.clone(),
                OpenDocument {
                    uri,
                    document: Document::new(1, String::new()),
                },
            );
        }
        server.dirty.insert(active_path.clone());
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(background) = jobs.try_recv().unwrap() else {
            panic!("expected diagnostic analysis");
        };
        server
            .request(
                &connection,
                Request::new(
                    1.into(),
                    DEFINITION.into(),
                    json!({"textDocument": {"uri": other_uri}}),
                ),
            )
            .unwrap();
        assert!(background.cancel.check().is_err());
        server
            .reply(
                &connection,
                Reply {
                    lane: Lane::Editor,
                    revision: background.revision,
                    path: background.path,
                    publication: None,
                    response: None,
                    reference_coverage: None,
                    configuration_changed: false,
                },
            )
            .unwrap();
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(next) = jobs.try_recv().unwrap() else {
            panic!("expected definition analysis");
        };
        assert_eq!(next.path, other_path);
        assert_eq!(next.request.unwrap().method, DEFINITION);
        assert!(server.dirty.contains(&active_path));
    }

    #[test]
    fn cached_hover_does_not_republish_diagnostics() {
        use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
        use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = Arc::new(
            ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
                std::env::current_exe().unwrap(),
                workspace_root().join("lib"),
            ))
            .unwrap(),
        );
        let root = test_dir("lsp-hover-publication");
        let path = root.join("root.nia");
        let uri = analysis::uri(&path).unwrap();
        let documents = Arc::new(Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri.clone(),
                document: Document::new(1, "fun read() i32 { missing }".into()),
            },
        )]));
        let mut worker = AnalysisWorker::new(&toolchain);
        // The first job publishes diagnostics without preparing hover or
        // highlighting. The first hover indexes the checked snapshot.
        for (id, pending) in [(0, true), (1, false), (2, false), (3, true)] {
            let reply = worker.analyze(
                Lane::Editor,
                Work {
                    structure: StructureOptions::default(),
                    dispatched_at: None,
                    diagnostics_pending: pending,
                    revision: 1,
                    disk_changes: DiskChanges::None,
                    documents: documents.clone(),
                    unavailable: None,
                    path: path.clone(),
                    request: (id != 0).then(|| Request::new(
                        id.into(),
                        HOVER.into(),
                        json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 4}}),
                    )),
                    folders: Vec::new(),
                    versioned_edits: false,
                    resource_rename: false,
                    completion: Arc::default(),
                    cancel: Cancellation::default(),
                },
            );
            let publication = reply.publication.as_ref();
            let diagnostics = publication.and_then(|publication| publication.diagnostics.as_ref());
            assert_eq!(diagnostics.is_some(), pending);
            if let Some(diagnostics) = diagnostics {
                assert!(!diagnostics.as_ref().unwrap().is_empty());
            }
            if id == 0 {
                assert!(publication.unwrap().highlights.is_none());
                assert!(reply.response.is_none());
                assert!(
                    !worker
                        .cached
                        .as_ref()
                        .unwrap()
                        .analysis
                        .as_ref()
                        .unwrap()
                        .indexes_source(&path)
                );
                continue;
            }
            if id == 1 {
                assert!(publication.unwrap().highlights.is_some());
            }
            let Some(QueryResponse::Value(response)) = reply.response else {
                panic!("expected a hover response");
            };
            assert!(!response.response_result.unwrap().is_null());
        }
    }

    #[test]
    fn a_worker_replies_after_unwinding_and_analyzes_the_next_document() {
        use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
        use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        let root = test_dir("lsp-worker-recovery");
        let path = root.join("root.nia");
        let uri = analysis::uri(&path).unwrap();
        let (queue, work) = unbounded();
        let (output, replies) = unbounded();
        let mut documents = Arc::new(Documents::new());
        for revision in [1, 2] {
            // Omit the required document from the first internal task.
            queue
                .send(WorkerMessage::Analyze(Work {
                    structure: StructureOptions::default(),
                    dispatched_at: None,
                    diagnostics_pending: true,
                    revision,
                    disk_changes: DiskChanges::None,
                    documents: documents.clone(),
                    unavailable: None,
                    path: path.clone(),
                    request: (revision == 1)
                        .then(|| Request::new(1.into(), DEFINITION.into(), Value::Null)),
                    folders: Vec::new(),
                    versioned_edits: false,
                    resource_rename: false,
                    completion: Arc::default(),
                    cancel: Cancellation::default(),
                }))
                .unwrap();
            Arc::make_mut(&mut documents).insert(
                path.clone(),
                OpenDocument {
                    uri: uri.clone(),
                    document: Document::new(2, "pub fun sample() i32 { 2 }".into()),
                },
            );
        }
        drop(queue);
        analyze(Arc::new(toolchain), Lane::Editor, work, output);
        let failed = replies.recv().unwrap();
        let Some(QueryResponse::Value(response)) = failed.response else {
            panic!("expected an error response");
        };
        assert_eq!(response.id, 1.into());
        assert_eq!(
            response.response_result.unwrap_err().code,
            ErrorCode::InternalError as i32
        );
        assert!(failed.publication.unwrap().diagnostics.unwrap().is_err());
        let recovered = replies.recv().unwrap();
        assert_eq!(recovered.revision, 2);
        assert!(
            recovered
                .publication
                .unwrap()
                .diagnostics
                .unwrap()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn changed_sources_release_the_cached_projection_before_reanalysis() {
        use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
        use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        let root = test_dir("lsp-release-projection");
        let path = root.join("root.nia");
        let uri = analysis::uri(&path).unwrap();
        let mut work = Work {
            structure: StructureOptions::default(),
            dispatched_at: None,
            diagnostics_pending: true,
            revision: 1,
            disk_changes: DiskChanges::None,
            documents: Arc::default(),
            unavailable: None,
            path: path.clone(),
            request: None,
            folders: Vec::new(),
            versioned_edits: false,
            resource_rename: false,
            completion: Arc::default(),
            cancel: Cancellation::default(),
        };
        let mut session = Session::new(Arc::new(toolchain));
        let original = "fun sample() i32 { 1 }\n";
        Arc::make_mut(&mut work.documents).insert(
            path.clone(),
            OpenDocument {
                uri,
                document: Document::new(1, original.into()),
            },
        );
        let mut cached = None;
        install_analysis_sources(&mut session, &work, &mut cached).unwrap();
        let snapshot = session
            .project_editor(
                &path,
                &work.cancel,
                EditorProjection::Document,
                None,
                |_| {},
            )
            .unwrap();
        let old_projection = Arc::downgrade(&snapshot);
        cached = Some(Arc::new(CurrentAnalysis {
            inputs: None,
            revision: work.revision,
            source_revision: session.source_revision(),
            path: path.clone(),
            analysis: Ok(snapshot),
            highlights: None,
        }));

        work.revision += 1;
        Arc::make_mut(&mut work.documents)
            .get_mut(&path)
            .unwrap()
            .document = Document::new(2, original.into());
        install_analysis_sources(&mut session, &work, &mut cached).unwrap();
        assert!(old_projection.upgrade().is_some());

        work.revision += 1;
        let edited = "fun sample() i32 { 2 }\n";
        Arc::make_mut(&mut work.documents)
            .get_mut(&path)
            .unwrap()
            .document = Document::new(3, edited.into());
        install_analysis_sources(&mut session, &work, &mut cached).unwrap();
        assert!(cached.is_none());
        assert!(old_projection.upgrade().is_none());
        let current = session
            .project_editor(
                &path,
                &work.cancel,
                EditorProjection::Document,
                None,
                |_| {},
            )
            .unwrap();
        assert_eq!(current.source_text(&path).as_deref(), Some(edited));
    }

    #[test]
    fn invalid_range_requires_a_newer_complete_document() {
        let (connection, client) = Connection::memory();
        let mut server = Server::default();
        let uri = analysis::uri(&std::env::current_dir().unwrap().join("buffer.nia")).unwrap();
        let path = analysis::path(&uri).unwrap();
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didOpen".into(),
                    json!({"textDocument":{"uri":uri,"version":1,"languageId":"nia","text":"abc"}}),
                ),
            )
            .unwrap();
        let change = |server: &mut Server, version, changes| {
            server.notification(&connection, Notification::new("textDocument/didChange".into(),
                json!({"textDocument":{"uri":uri,"version":version},"contentChanges":changes}))).unwrap();
        };
        let range = |line| json!({"range":{"start":{"line":line,"character":0},"end":{"line":line,"character":1}},"text":"x"});
        change(&mut server, 2, json!([range(99)]));
        assert!(server.dirty.is_empty());
        assert!(client.receiver.try_iter().any(
            |msg| matches!(msg, Message::Notification(n) if n.method == "window/showMessage")
        ));
        change(&mut server, 3, json!([range(0)]));
        change(&mut server, 2, json!([{"text":"old"}]));
        assert_eq!(server.missing_text.get(&path), Some(&3));
        change(&mut server, 4, json!([range(99), {"text":"new"}, range(0)]));
        assert_eq!(server.documents[&path].document.text.as_ref(), "xew");
        assert!(server.missing_text.is_empty());
        assert!(server.dirty.contains(&path));
        change(&mut server, 5, json!([range(99)]));
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didSave".into(),
                    json!({"textDocument":{"uri":uri},"text":"saved"}),
                ),
            )
            .unwrap();
        assert!(server.missing_text.is_empty());
        assert_eq!(server.documents[&path].document.text.as_ref(), "saved");
    }

    #[test]
    fn exit_before_shutdown_returns_an_error() {
        let (server, client) = Connection::memory();
        let (work, _requests) = unbounded();
        let (_results, replies) = unbounded();
        client
            .sender
            .send(Notification::new("exit".into(), ()).into())
            .unwrap();
        let error = Server::default()
            .serve(&server, [&work, &work, &work], &replies)
            .unwrap_err();
        assert!(error.to_string().contains("exit before shutdown"));
    }

    #[test]
    fn shutdown_waits_for_exit_after_an_outstanding_refresh_response() {
        let (server, client) = Connection::memory();
        client
            .sender
            .send(Response::new_ok("nia-semantic-refresh-1".to_owned().into(), ()).into())
            .unwrap();
        client
            .sender
            .send(Notification::new("exit".into(), ()).into())
            .unwrap();
        finish_shutdown(&server, Request::new(1.into(), "shutdown".into(), ())).unwrap();
        let Message::Response(response) = client.receiver.try_recv().unwrap() else {
            panic!("expected a shutdown response");
        };
        assert_eq!(response.id, 1.into());
        assert!(response.response_result.is_ok());
    }

    #[test]
    fn published_build_plan_invalidates_disk_analysis() {
        let (connection, _client) = Connection::memory();
        let mut server = Server::default();
        let path = std::env::current_dir()
            .unwrap()
            .join("build/out/build-plan.bin");
        let uri = analysis::uri(&path).unwrap();
        server
            .notification(
                &connection,
                Notification::new(
                    "workspace/didChangeWatchedFiles".into(),
                    json!({"changes": [{"uri": uri, "type": 2}]}),
                ),
            )
            .unwrap();
        assert!(matches!(
            server.editor_disk_changes,
            DiskChanges::Configuration
        ));
        assert!(matches!(
            server.workspace_disk_changes,
            DiskChanges::Configuration
        ));
    }

    #[test]
    fn watching_module_creation_and_deletion_refreshes_graph_membership() {
        use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
        use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = Arc::new(
            ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
                std::env::current_exe().unwrap(),
                workspace_root().join("lib"),
            ))
            .unwrap(),
        );
        let root = test_dir("lsp-watch-module-lifecycle");
        let path = root.join("root.nia");
        let child = root.join("child.nia");
        let text = "module child;\nfun read() i32 { child::value() }\n";
        std::fs::write(&path, text).unwrap();
        let mut server = Server::default();
        Arc::make_mut(&mut server.documents).insert(
            path.clone(),
            OpenDocument {
                uri: analysis::uri(&path).unwrap(),
                document: Document::new(1, text.into()),
            },
        );
        let mut worker = AnalysisWorker::new(&toolchain);
        let (connection, _client) = Connection::memory();
        let (editor, jobs) = unbounded();
        let (workspace, _) = unbounded();
        for (event, contents, broken) in [
            (1, Some("pub fun value() i32 { 1 }"), false),
            (2, Some("pub fun other() i32 { 2 }"), true),
            (3, None, true),
            (1, Some("pub fun value() i32 { 3 }"), false),
        ] {
            match contents {
                Some(text) => std::fs::write(&child, text).unwrap(),
                None => std::fs::remove_file(&child).unwrap(),
            }
            server
                .notification(
                    &connection,
                    Notification::new(
                        "workspace/didChangeWatchedFiles".into(),
                        json!({"changes":[{"uri":analysis::uri(&child), "type":event}]}),
                    ),
                )
                .unwrap();
            assert_eq!(
                matches!(server.editor_disk_changes, DiskChanges::Sources(_)),
                event == 2
            );
            server
                .schedule(&connection, [&editor, &workspace, &editor], true)
                .unwrap();
            let WorkerMessage::Analyze(work) = jobs.try_recv().unwrap() else {
                panic!("expected diagnostics")
            };
            let result = worker.analyze(Lane::Editor, work);
            let diagnostics = result
                .publication
                .as_ref()
                .unwrap()
                .diagnostics
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap();
            let fresh = Session::new(toolchain.clone())
                .analyze(&server.documents, &path)
                .unwrap();
            assert_eq!(!diagnostics.is_empty(), broken);
            assert_eq!(
                *diagnostics,
                fresh.diagnostics(&path, &server.documents[&path].document)
            );
            server.reply(&connection, result).unwrap();
        }
    }

    #[test]
    fn closing_the_last_document_releases_analysis_and_discards_inflight_results() {
        let (connection, client) = Connection::memory();
        let (editor, editor_work) = unbounded();
        let (workspace, workspace_work) = unbounded();
        let mut server = Server::default();
        let path = std::env::current_dir().unwrap().join("root.nia");
        let uri = analysis::uri(&path).unwrap();
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didOpen".into(),
                    json!({
                        "textDocument": {"uri": uri, "version": 1, "languageId": "nia", "text": ""}
                    }),
                ),
            )
            .unwrap();
        let path = analysis::path(&uri).unwrap();
        server.pending.push_back((
            path.clone(),
            server.revision,
            Request::new(1.into(), COMPLETION.into(), ()),
        ));
        server
            .schedule(&connection, [&editor, &workspace, &editor], false)
            .unwrap();
        let WorkerMessage::Analyze(active) = editor_work.try_recv().unwrap() else {
            panic!("expected editor analysis");
        };
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didClose".into(),
                    json!({
                        "textDocument": {"uri": uri}
                    }),
                ),
            )
            .unwrap();
        assert!(active.cancel.check().is_err());
        assert!(matches!(
            client.receiver.try_recv().unwrap(),
            Message::Notification(_)
        ));
        server
            .schedule(&connection, [&editor, &workspace, &editor], false)
            .unwrap();
        for work in [&editor_work, &workspace_work] {
            assert!(matches!(
                work.try_recv().unwrap(),
                WorkerMessage::ReleaseAnalysis
            ));
        }
        server
            .reply(
                &connection,
                Reply {
                    lane: Lane::Editor,
                    revision: active.revision,
                    path,
                    publication: Some(Publication {
                        inputs: None,
                        diagnostics: Some(Ok(Vec::new())),
                        highlights: None,
                        disk_sources: None,
                    }),
                    response: Some(QueryResponse::Value(Response::new_ok(1.into(), ()))),
                    reference_coverage: None,
                    configuration_changed: false,
                },
            )
            .unwrap();
        let Message::Response(response) = client.receiver.try_recv().unwrap() else {
            panic!("expected failure for the closed document");
        };
        assert_eq!(response.id, 1.into());
        assert_eq!(
            response.response_result.unwrap_err().code,
            ErrorCode::ContentModified as i32
        );
        assert!(server.highlights.is_empty());
    }

    #[test]
    fn member_completion_replies_before_full_analysis() {
        use nia_test_support::{TestWorkload, acquire_test_resources, test_dir, workspace_root};
        use nia_toolchain::{ToolchainLayout, ToolchainLayoutRequest};

        let _resources = acquire_test_resources(TestWorkload::Compiler);
        let toolchain = ToolchainLayout::resolve(ToolchainLayoutRequest::explicit(
            std::env::current_exe().unwrap(),
            workspace_root().join("lib"),
        ))
        .unwrap();
        let root = test_dir("lsp-early-member");
        let path = root.join("root.nia");
        let uri = analysis::uri(&path).unwrap();
        let source = "struct Shape { height: i32 }\nfun read(shape: &Shape) i32 { shape.he }\n";
        let offset = source.find("he }").unwrap() + 2;
        let document = Document::new(1, source.into());
        let position = document.lines.position(&document.text, offset);
        let documents = Documents::from([(
            path.clone(),
            OpenDocument {
                uri: uri.clone(),
                document,
            },
        )]);
        let mut previous = documents.clone();
        previous.get_mut(&path).unwrap().document =
            Document::new(0, source.replace("shape.he", "shape.height"));
        let mut worker = AnalysisWorker::new(&Arc::new(toolchain));
        worker.session.analyze(&previous, &path).unwrap();
        let source_revision = worker.session.source_revision();
        let reply = worker.analyze(
            Lane::Editor,
            Work {
                structure: StructureOptions::default(),
                dispatched_at: None,
                diagnostics_pending: true,
                revision: 1,
                disk_changes: DiskChanges::None,
                documents: Arc::new(documents),
                unavailable: None,
                path,
                request: Some(Request::new(
                    1.into(),
                    COMPLETION.into(),
                    json!({"textDocument": {"uri": uri}, "position": position}),
                )),
                folders: Vec::new(),
                versioned_edits: false,
                resource_rename: false,
                completion: Arc::default(),
                cancel: Cancellation::default(),
            },
        );
        assert_eq!(worker.session.source_revision(), source_revision);
        assert!(reply.publication.is_none());
        let Some(QueryResponse::Value(response)) = reply.response else {
            panic!("expected member completion response");
        };
        let list: lsp_types::CompletionList = decode(response.response_result.unwrap()).unwrap();
        assert!(list.is_incomplete);
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].label, "height");
    }

    #[test]
    fn completion_reschedules_interrupted_diagnostics_for_the_same_revision() {
        let (connection, client) = Connection::memory();
        let (editor, editor_work) = unbounded();
        let (workspace, _) = unbounded();
        let mut server = Server::default();
        let uri = analysis::uri(&std::env::current_dir().unwrap().join("root.nia")).unwrap();
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didOpen".into(),
                    json!({
                        "textDocument": {"uri": uri, "version": 1, "languageId": "nia", "text": ""}
                    }),
                ),
            )
            .unwrap();
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(diagnosing) = editor_work.try_recv().unwrap() else {
            panic!("expected background diagnostics");
        };
        assert!(diagnosing.request.is_none());

        server
            .request(
                &connection,
                Request::new(
                    1.into(),
                    COMPLETION.into(),
                    json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}}),
                ),
            )
            .unwrap();
        assert!(diagnosing.cancel.check().is_err());
        server
            .reply(
                &connection,
                Reply {
                    lane: Lane::Editor,
                    revision: diagnosing.revision,
                    path: diagnosing.path,
                    publication: None,
                    response: None,
                    reference_coverage: None,
                    configuration_changed: false,
                },
            )
            .unwrap();
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(completing) = editor_work.try_recv().unwrap() else {
            panic!("expected completion work");
        };
        assert_eq!(completing.request.unwrap().id, 1.into());
        server
            .reply(
                &connection,
                Reply {
                    lane: Lane::Editor,
                    revision: completing.revision,
                    path: completing.path.clone(),
                    publication: None,
                    response: Some(QueryResponse::Value(Response::new_ok(
                        1.into(),
                        Vec::<Value>::new(),
                    ))),
                    reference_coverage: None,
                    configuration_changed: false,
                },
            )
            .unwrap();
        assert!(matches!(
            client.receiver.try_recv().unwrap(),
            Message::Response(_)
        ));
        assert!(client.receiver.is_empty());
        assert!(server.highlights.is_empty());
        server
            .schedule(&connection, [&editor, &workspace, &editor], true)
            .unwrap();
        let WorkerMessage::Analyze(retry) = editor_work.try_recv().unwrap() else {
            panic!("expected diagnostics to be rescheduled");
        };
        assert!(retry.request.is_none());
        assert_eq!(retry.path, completing.path);
        assert_eq!(retry.revision, completing.revision);
        assert!(retry.cancel.check().is_ok());
    }

    fn finished_request(mut work: Work, lane: Lane) -> Reply {
        let request = work.request.take().unwrap();
        Reply {
            lane,
            revision: work.revision,
            path: work.path,
            publication: None,
            response: Some(QueryResponse::Value(Response::new_ok(
                request.id,
                work.revision,
            ))),
            reference_coverage: None,
            configuration_changed: false,
        }
    }

    #[test]
    fn workspace_edits_recheck_changed_inputs_while_the_cursor_is_current() {
        let root = std::env::current_dir().unwrap();
        let origin = root.join("origin.nia");
        let other = root.join("consumer.nia");
        for method in [REFERENCES, RENAME] {
            for outcome in [
                "success",
                "cursor edited",
                "canceled",
                "configuration changed",
            ] {
                let (connection, client) = Connection::memory();
                let (editor, _) = unbounded();
                let (workspace, jobs) = unbounded();
                let mut server = Server::default();
                Arc::make_mut(&mut server.documents).insert(
                    origin.clone(),
                    OpenDocument {
                        uri: analysis::uri(&origin).unwrap(),
                        document: Document::new(1, String::new()),
                    },
                );
                server.pending.push_back((
                    origin.clone(),
                    0,
                    Request::new(1.into(), method.into(), ()),
                ));
                server.invalidate_edit(&other);
                server
                    .schedule(&connection, [&editor, &workspace, &editor], false)
                    .unwrap();
                let WorkerMessage::Analyze(first) = jobs.try_recv().unwrap() else {
                    panic!("expected request")
                };
                assert_eq!(first.revision, 1);
                server.invalidate_edit(&other);
                server.invalidate_edit(&other);
                assert!(first.cancel.check().is_err());
                match outcome {
                    "cursor edited" => server.invalidate_edit(&origin),
                    "configuration changed" => server.invalidate(),
                    "canceled" => server
                        .notification(
                            &connection,
                            Notification::new("$/cancelRequest".into(), json!({"id": 1})),
                        )
                        .unwrap(),
                    _ => {}
                }
                server
                    .reply(&connection, finished_request(first, Lane::Workspace))
                    .unwrap();
                if matches!(outcome, "success" | "configuration changed") {
                    assert!(client.receiver.is_empty());
                    server
                        .schedule(&connection, [&editor, &workspace, &editor], false)
                        .unwrap();
                    let WorkerMessage::Analyze(retry) = jobs.try_recv().unwrap() else {
                        panic!("expected retry")
                    };
                    let expected_revision = if outcome == "configuration changed" {
                        4
                    } else {
                        3
                    };
                    assert_eq!(retry.revision, expected_revision);
                    assert!(retry.cancel.check().is_ok());
                    server
                        .reply(&connection, finished_request(retry, Lane::Workspace))
                        .unwrap();
                }
                let Message::Response(response) = client.receiver.try_recv().unwrap() else {
                    panic!("expected response")
                };
                assert_eq!(response.id, 1.into());
                match outcome {
                    "success" => assert_eq!(response.response_result.unwrap(), json!(3)),
                    "configuration changed" => {
                        assert_eq!(response.response_result.unwrap(), json!(4))
                    }
                    "canceled" => assert_eq!(
                        response.response_result.unwrap_err().code,
                        ErrorCode::RequestCanceled as i32
                    ),
                    "cursor edited" => assert_eq!(
                        response.response_result.unwrap_err().code,
                        ErrorCode::ContentModified as i32
                    ),
                    _ => unreachable!(),
                }
                assert!(client.receiver.is_empty());
                assert!(server.pending.is_empty());
            }
        }
    }

    #[test]
    fn definition_retries_after_disk_changes_while_the_cursor_is_current() {
        let path = std::env::current_dir().unwrap().join("origin.nia");
        let uri = analysis::uri(&path).unwrap();
        for edit_origin in [false, true] {
            let (connection, client) = Connection::memory();
            let (editor, jobs) = unbounded();
            let (workspace, _) = unbounded();
            let mut server = Server::default();
            Arc::make_mut(&mut server.documents).insert(
                path.clone(),
                OpenDocument {
                    uri: uri.clone(),
                    document: Document::new(1, String::new()),
                },
            );
            server.pending.push_back((
                path.clone(),
                0,
                Request::new(1.into(), DEFINITION.into(), ()),
            ));
            server
                .schedule(&connection, [&editor, &workspace, &editor], false)
                .unwrap();
            let WorkerMessage::Analyze(first) = jobs.try_recv().unwrap() else {
                panic!("expected definition request");
            };
            server.disk_changed(DiskChanges::Configuration);
            if edit_origin {
                server.invalidate_edit(&path);
            }
            assert!(first.cancel.check().is_err());
            server
                .reply(&connection, finished_request(first, Lane::Editor))
                .unwrap();
            if !edit_origin {
                assert!(client.receiver.is_empty());
                server
                    .schedule(&connection, [&editor, &workspace, &editor], false)
                    .unwrap();
                let WorkerMessage::Analyze(retry) = jobs.try_recv().unwrap() else {
                    panic!("expected definition retry");
                };
                server
                    .reply(&connection, finished_request(retry, Lane::Editor))
                    .unwrap();
            }
            let Message::Response(response) = client.receiver.try_recv().unwrap() else {
                panic!("expected definition response");
            };
            if edit_origin {
                assert_eq!(
                    response.response_result.unwrap_err().code,
                    ErrorCode::ContentModified as i32
                );
            } else {
                assert_eq!(response.response_result.unwrap(), json!(1));
            }
        }
    }

    #[test]
    fn dispatched_documents_keep_their_version_across_edits_and_close() {
        let (connection, _client) = Connection::memory();
        let (editor, jobs) = unbounded();
        let (workspace, _) = unbounded();
        let mut server = Server::default();
        let uri = analysis::uri(&std::env::current_dir().unwrap().join("snapshot.nia")).unwrap();
        let path = analysis::path(&uri).unwrap();
        server.notification(&connection, Notification::new("textDocument/didOpen".into(),
            json!({"textDocument":{"uri":uri,"version":1,"languageId":"nia","text":"a\r\nb"}}))).unwrap();
        server
            .request(
                &connection,
                Request::new(
                    1.into(),
                    FORMATTING.into(),
                    json!({"textDocument":{"uri":uri}}),
                ),
            )
            .unwrap();
        server
            .schedule(&connection, [&editor, &workspace, &editor], false)
            .unwrap();
        let WorkerMessage::Analyze(work) = jobs.recv().unwrap() else {
            panic!("expected formatting request")
        };
        assert!(Arc::ptr_eq(&work.documents, &server.documents));
        for version in [1, 2] {
            server.notification(&connection, Notification::new("textDocument/didChange".into(),
                json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":"edited"}]}))).unwrap();
            assert_eq!(
                Arc::ptr_eq(&work.documents, &server.documents),
                version == 1
            );
        }
        let edited = Arc::clone(&server.documents);
        server
            .notification(
                &connection,
                Notification::new(
                    "textDocument/didClose".into(),
                    json!({"textDocument":{"uri":uri}}),
                ),
            )
            .unwrap();
        assert!(server.documents.is_empty());
        let old = &work.documents[&path].document;
        assert_eq!(
            (old.version, old.text.as_ref(), old.lines.line_start(1)),
            (1, "a\r\nb", 3)
        );
        let new = &edited[&path].document;
        assert_eq!(
            (new.version, new.text.as_ref(), new.lines.next_line_start(0)),
            (2, "edited", None)
        );
    }

    #[test]
    fn syntax_requests_use_the_worker_snapshot_of_their_document() {
        let path = std::env::current_dir().unwrap().join("sample.nia");
        let uri = analysis::uri(&path).unwrap();
        let path = analysis::path(&uri).unwrap();
        let other = path.with_file_name("other.nia");
        let (connection, client) = Connection::memory();
        let (syntax, jobs) = unbounded();
        let (editor, semantic_jobs) = unbounded();
        let (workspace, _) = unbounded();
        let mut server = Server::default();
        Arc::make_mut(&mut server.documents).insert(
            path.clone(),
            OpenDocument {
                uri: uri.clone(),
                document: Document::new(1, "fun f() i32 { 1 }".into()),
            },
        );
        server.dirty.insert(path.clone());
        server
            .schedule(&connection, [&editor, &workspace, &syntax], true)
            .unwrap();
        let WorkerMessage::Analyze(diagnostics) = semantic_jobs.try_recv().unwrap() else {
            panic!("expected diagnostic analysis");
        };
        for method in [
            FORMATTING,
            RANGE_FORMATTING,
            SELECTION_RANGE,
            "textDocument/documentSymbol",
            "textDocument/foldingRange",
        ] {
            server
                .request(
                    &connection,
                    Request::new(1.into(), method.into(), json!({"textDocument":{"uri":uri}})),
                )
                .unwrap();
            assert!(client.receiver.is_empty());
            server.invalidate_edit(&other);
            server
                .schedule(&connection, [&editor, &workspace, &syntax], false)
                .unwrap();
            let WorkerMessage::Analyze(work) = jobs.try_recv().unwrap() else {
                panic!("expected document request")
            };
            server.invalidate_edit(&other);
            assert!(work.cancel.check().is_ok());
            let revision = work.revision;
            server
                .reply(&connection, finished_request(work, Lane::Syntax))
                .unwrap();
            let Message::Response(response) = client.receiver.try_recv().unwrap() else {
                panic!("expected response")
            };
            assert_eq!(response.response_result.unwrap(), json!(revision));
        }
        assert!(server.editor.is_some());
        assert!(diagnostics.cancel.check().is_err());
        assert!(semantic_jobs.is_empty());
    }

    #[test]
    fn workspace_cancellation_leaves_the_editor_lane_available() {
        let (server_connection, client) = Connection::memory();
        let (editor, editor_work) = unbounded();
        let (workspace, workspace_work) = unbounded();
        let mut server = Server::default();
        let path = PathBuf::from("root.nia");
        let references = Request::new(1.into(), REFERENCES.into(), ());
        server.pending.push_back((path.clone(), 0, references));
        server
            .schedule(&server_connection, [&editor, &workspace, &editor], false)
            .unwrap();
        let WorkerMessage::Analyze(scanning) = workspace_work.try_recv().unwrap() else {
            panic!("expected workspace analysis");
        };

        server
            .notification(
                &server_connection,
                Notification::new("$/cancelRequest".into(), json!({"id": 1})),
            )
            .unwrap();
        assert!(scanning.cancel.check().is_err());
        let completion = Request::new(2.into(), COMPLETION.into(), ());
        server.pending.push_back((path.clone(), 0, completion));
        server
            .schedule(&server_connection, [&editor, &workspace, &editor], false)
            .unwrap();
        let WorkerMessage::Analyze(completing) = editor_work.try_recv().unwrap() else {
            panic!("expected completion analysis");
        };
        assert!(completing.cancel.check().is_ok());

        server
            .reply(
                &server_connection,
                Reply {
                    lane: Lane::Workspace,
                    revision: 0,
                    path,
                    publication: None,
                    response: Some(QueryResponse::Value(Response::new_ok(1.into(), ()))),
                    reference_coverage: None,
                    configuration_changed: false,
                },
            )
            .unwrap();
        let Message::Response(response) = client.receiver.try_recv().unwrap() else {
            panic!("expected a canceled response");
        };
        assert_eq!(
            response.response_result.unwrap_err().code,
            ErrorCode::RequestCanceled as i32
        );
        assert!(server.editor.is_some());
    }
}
