//! The rmcp SDK surface: a thin framing shell over [`McpServer`].
//!
//! The domain server is stateful (`&mut self`: the runtime is a
//! single-owner pipeline, the board is shared state) and the
//! hand-rolled transport served strictly sequentially; a mutex
//! preserves exactly that execution contract under the SDK's
//! concurrent dispatch. A poisoned lock is recovered rather than
//! propagated: the panic that poisoned it has already been
//! reported by the panicking call, and the domain state behind
//! the lock is the runtime + a rebuildable board.
//!
//! Era posture (fleet standardization, D-113): modern only.
//! `supported_protocol_versions` pins 2026-07-28, so
//! `server/discover` advertises exactly one version and the SDK
//! validates every request's `_meta` against it. Legacy-era
//! contact never reaches this handler — the era guard
//! ([`crate::guard`]) refuses `initialize` at the byte level.
//!
//! Result shapes preserve the hand-rolled modern path
//! (PHLOWGARD-MAPPING A8/A9): tool payloads are carried as
//! ASCII-escaped JSON text built by [`crate::json_ascii::dumps`]
//! (GAP-3 option (i): the wire bytes the rose↔phlow seam was
//! built against), plus `structuredContent`, `isError`, and
//! `_meta` serverInfo; list/discover results carry the catalog's
//! caching hints (`ttlMs`, `cacheScope: "public"`).
//!
//! The Tasks extension (SEP-2663, [`crate::tasks`]) is
//! advertised in the server capabilities. A client that declares
//! it in its own capabilities gets the one task-capable tool
//! (`phlow_run`) as a durable task: the call returns a
//! `CreateTaskResult` and the run executes on a worker thread
//! through the same domain dispatch; `tasks/get` polls it,
//! `tasks/update` carries the operator's approval decision when
//! the approval hold is armed, and `tasks/cancel` cancels
//! cooperatively. A client that does not declare the extension
//! keeps the synchronous behaviour exactly.
//!
//! The task-progress convention ([`crate::progress`],
//! `ai.qompass/task-progress` rev `"1"`) rides on the Tasks
//! surface: advertised beside it in `get_info`, negotiated per
//! request from the client's capabilities, carried live in the
//! `_meta` of `notifications/tasks` for sessions that
//! negotiated it and as the floor in the `_meta` of every
//! negotiated `tasks/get`. Sessions that do not negotiate it
//! observe byte-identical behaviour: no payload anywhere.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    ContentBlock, CreateTaskResult, DiscoverResult, ErrorCode, ErrorData, GetTaskParams,
    GetTaskResult, Implementation, ListResourcesResult, ListToolsResult, MetaObject,
    NotificationMetaObject, PaginatedRequestParams, ProtocolVersion, ReadResourceRequestParams,
    ReadResourceResult, RequestMetaObject, ResourceContents, ServerCapabilities,
    ServerConfig as RmcpServerConfig, ServerNotification, TaskPayload, TaskStatus,
    TaskStatusNotification, TaskStatusNotificationParams, UpdateTaskParams,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;

use crate::json_ascii::{DumpsError, dumps};
use crate::progress::{ClientProgressSettings, EventDraft};
use crate::protocol::{
    CACHE_SCOPE, CACHE_TTL_MS, INSTRUCTIONS, INTERNAL_ERROR, INVALID_PARAMS, META_SERVER_INFO,
    SERVER_NAME, SERVER_VERSION, rmcp_tools,
};
use crate::schema::validate_arguments;
use crate::server::{CallOutcome, McpRuntime, McpServer};
use crate::tasks::{
    HeldCall, TASK_CAPABLE_TOOL, TASKS_MAX, TaskStore, TaskStoreFull, UpdateOutcome,
};

/// The rmcp handler over a shared domain server. The runtime
/// must be `Send`: the SDK serves from spawned tasks, and the
/// mutex below is what keeps the single-owner domain dispatch
/// sequential across them.
pub struct PhlowHandler<R: McpRuntime + Send + 'static> {
    server: Arc<Mutex<McpServer<R>>>,
    /// The Tasks extension's task store (SEP-2663): task records
    /// live here, apart from the domain server's mutex, so
    /// `tasks/get` never waits on a running dispatch.
    tasks: Arc<TaskStore>,
    /// Whether task-mode runs are held at the operator-approval
    /// gate (`input_required`) until the operator decides through
    /// `tasks/update`. An operator-side posture, set at serve
    /// time; never client-controlled.
    require_task_approval: bool,
    /// Whether the decision-receipt extension is offered in
    /// `get_info`: cached at construction, because the receipt
    /// signer is operator configuration fixed before the handler
    /// is built (every `set_receipt_issuer` call site precedes
    /// construction) -- and because `get_info` must never take
    /// the domain mutex: the SDK calls it to validate every
    /// `tasks/*` dispatch, while a task worker holds that mutex
    /// across the whole runtime run, so a locking `get_info`
    /// deadlocks `tasks/get` polling against an in-flight run.
    receipts_offered: bool,
    /// Live progress delivery (`crate::progress`): one session
    /// per task that negotiated the extension at creation, keyed
    /// by task id. This map is the handler's own state, apart
    /// from both the domain mutex and the task store: flushing
    /// takes this lock and then the store's, in that order only,
    /// and `get_info` never touches it (the deadlock lesson
    /// above applies to every lock, not just the domain one).
    progress_live: Arc<Mutex<HashMap<String, LiveProgress>>>,
}

/// One task's live-progress session: where to send
/// `notifications/tasks`, what the client asked for, and how
/// far delivery has got. The runtime handle is the serve
/// loop's, captured at creation so worker threads (which run
/// outside the async runtime) can hand sends back to it.
struct LiveProgress {
    /// The creating session's peer.
    peer: Peer<RoleServer>,
    /// The client's negotiated settings (kind filter, floor).
    settings: ClientProgressSettings,
    /// The serve runtime's handle, for worker-thread sends.
    handle: tokio::runtime::Handle,
    /// Highest progress sequence offered to this session.
    sent_seq: u64,
    /// The task status the session last saw in a notification.
    last_status: TaskStatus,
    /// When the session last got a notification (`None`: never).
    last_sent_at: Option<Instant>,
}

impl<R: McpRuntime + Send + 'static> PhlowHandler<R> {
    /// Wrap a built domain server for SDK serving, with the
    /// operator-approval hold on task-mode runs disarmed.
    pub fn new(server: Arc<Mutex<McpServer<R>>>) -> PhlowHandler<R> {
        PhlowHandler::with_task_approval(server, false)
    }

    /// Wrap a built domain server for SDK serving, with the
    /// operator-approval hold on task-mode runs armed or not.
    pub fn with_task_approval(
        server: Arc<Mutex<McpServer<R>>>,
        require_task_approval: bool,
    ) -> PhlowHandler<R> {
        let receipts_offered = {
            let server = server
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            server.receipt_issuer().is_some()
        };
        PhlowHandler {
            server,
            tasks: Arc::new(TaskStore::new()),
            require_task_approval,
            receipts_offered,
            progress_live: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Execute one released task call on a worker thread: the
    /// ordinary domain dispatch under the server mutex (the
    /// single-owner contract is unchanged — the mutex serializes
    /// the worker against synchronous calls), with the outcome
    /// landed in the task store as the task's terminal state.
    fn spawn_task_worker(&self, task_id: String, call: HeldCall) {
        let server = Arc::clone(&self.server);
        let store = Arc::clone(&self.tasks);
        let live = Arc::clone(&self.progress_live);
        std::thread::spawn(move || {
            if !store.begin_execution(&task_id) {
                // The task reached a terminal state without
                // executing (a pre-dispatch cancel, the working
                // deadline): the transition still flushes live.
                flush_progress_live(&store, &live, &task_id);
                return;
            }
            // The one progress event the worker itself owns:
            // the run has begun executing. (The run's finer
            // phases live inside the runtime, which exposes no
            // progress hook in this revision of the convention.)
            store.emit_progress(&task_id, EventDraft::phase("run", None, None));
            flush_progress_live(&store, &live, &task_id);
            let outcome = {
                let mut server = server
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                server.call_tool_with_passport(
                    &call.name,
                    &call.args,
                    call.caller.as_deref(),
                    call.passport.as_deref(),
                    call.nonce.as_deref(),
                )
            };
            store.finish(&task_id, outcome_to_task_payload(outcome));
            flush_progress_live(&store, &live, &task_id);
        });
    }

    /// The task-mode `tools/call`: create the task, then either
    /// hold it at the operator-approval gate or release it to a
    /// worker, and answer with the `CreateTaskResult` seed state.
    ///
    /// Refusal parity: the catalog and schema refusals the
    /// synchronous dispatch produces are produced here first,
    /// synchronously — a task is only created for a call that
    /// would execute. (The worker's dispatch re-validates, as it
    /// does for every call.)
    fn call_tool_as_task(
        &self,
        name: String,
        args: Value,
        caller: Option<String>,
        passport: Option<String>,
        nonce: Option<String>,
        progress: Option<(ClientProgressSettings, Peer<RoleServer>)>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(spec) = crate::protocol::tool_spec(&name) else {
            return Err(refusal_error(
                INVALID_PARAMS,
                "Unknown Phlow tool".to_string(),
            ));
        };
        if let Err(reason) = validate_arguments(&args, &spec.input_schema) {
            return Err(refusal_error(INVALID_PARAMS, reason.to_string()));
        }
        let call = HeldCall {
            name,
            args,
            caller,
            passport,
            nonce,
        };
        let task_text = call
            .args
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let held = self.require_task_approval.then(|| call.clone());
        let task = match self.tasks.create(held, &task_text) {
            Ok(task) => task,
            Err(TaskStoreFull) => {
                return Err(ErrorData::internal_error(
                    format!(
                        "phlow task store is full ({TASKS_MAX} records); \
                         retry after a terminal task expires"
                    ),
                    None,
                ));
            }
        };
        if let Some((settings, peer)) = progress {
            let session = LiveProgress {
                peer,
                settings,
                handle: tokio::runtime::Handle::current(),
                sent_seq: 0,
                last_status: task.status,
                last_sent_at: None,
            };
            self.progress_live
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(task.task_id.clone(), session);
        }
        if !self.require_task_approval {
            self.spawn_task_worker(task.task_id.clone(), call);
        }
        Ok(CallToolResponse::Task(
            CreateTaskResult::new(task).with_meta(server_info_meta()),
        ))
    }
}

/// Offer a task's current state to its live-progress session,
/// if it has one (`crate::progress`): a `notifications/tasks`
/// whose `_meta` carries the progress delta since the
/// session's previous notification (possibly empty, when the
/// notification is a pure status transition). Delivery is
/// coalesced to the session's negotiated floor — the server's
/// own floor beneath it — except that a terminal transition
/// always flushes: it is the live channel's last word on the
/// task, and the session is dropped with it. Nothing here ever
/// blocks a producer or a poller: composition happens under
/// the live map's lock (held only for map and store reads,
/// never across the domain mutex or an await), and the send
/// itself is handed to the serve runtime as a fire-and-forget
/// task — live delivery is an enhancement, never the record,
/// and a failed send loses nothing the floor channel does not
/// carry.
fn flush_progress_live(
    tasks: &Arc<TaskStore>,
    live: &Arc<Mutex<HashMap<String, LiveProgress>>>,
    task_id: &str,
) {
    let composed = {
        let mut sessions = live.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = sessions.get_mut(task_id) else {
            return;
        };
        let Some(detailed) = tasks.snapshot(task_id) else {
            // Unknown or TTL-swept: the session is over.
            sessions.remove(task_id);
            return;
        };
        let Some(delta) = tasks.progress_delta(task_id, session.sent_seq, &session.settings) else {
            sessions.remove(task_id);
            return;
        };
        let status = detailed.status();
        if status == session.last_status && delta.included == 0 {
            // Nothing to say. Still advance the cursors past
            // kind-filtered events, so they are not rescanned
            // on every flush.
            session.sent_seq = delta.offered_seq;
            tasks.mark_progress_live_sent(task_id, delta.offered_seq);
            return;
        }
        let terminal = status.is_terminal();
        let interval_elapsed = session.last_sent_at.is_none_or(|sent_at| {
            sent_at.elapsed() >= Duration::from_millis(session.settings.live_interval_ms())
        });
        if !terminal && !interval_elapsed {
            // Coalesced: the delta rides a later flush (or the
            // floor channel, which is authoritative).
            return;
        }
        let mut meta = NotificationMetaObject::new();
        meta.0
            .insert(crate::progress::EXTENSION_ID.to_owned(), delta.payload);
        let params = TaskStatusNotificationParams::new(detailed).with_meta(meta);
        let notification =
            ServerNotification::TaskStatusNotification(TaskStatusNotification::new(params));
        session.sent_seq = delta.offered_seq;
        session.last_status = status;
        session.last_sent_at = Some(Instant::now());
        tasks.mark_progress_live_sent(task_id, delta.offered_seq);
        let peer = session.peer.clone();
        let handle = session.handle.clone();
        if terminal {
            sessions.remove(task_id);
        }
        (peer, handle, notification)
    };
    let (peer, handle, notification) = composed;
    handle.spawn(async move {
        let _ = peer.send_notification(notification).await;
    });
}

/// Convert a domain outcome to the wire tool result: tool
/// payloads become `CallToolResult`s (ASCII-escaped text +
/// `structuredContent` + serverInfo `_meta`); dispatch refusals
/// and non-JSON runtime payloads become protocol errors. This is
/// the one conversion both the synchronous path and the task
/// worker's terminal payload go through, so a task's completed
/// result is the result the synchronous call would have returned.
fn outcome_to_response(outcome: CallOutcome) -> Result<CallToolResult, ErrorData> {
    match outcome {
        CallOutcome::Refusal { code, message } => Err(refusal_error(code, message)),
        CallOutcome::Result { result, is_error } => {
            let text = match dumps(&result) {
                Ok(text) => text,
                Err(DumpsError::NonFiniteFloat) => {
                    return Err(ErrorData::internal_error(
                        "Runtime returned non-JSON data",
                        None,
                    ));
                }
            };
            let mut call_result = if is_error {
                CallToolResult::error(vec![ContentBlock::text(text)])
            } else {
                CallToolResult::success(vec![ContentBlock::text(text)])
            };
            call_result.structured_content = Some(result);
            call_result.meta = Some(server_info_meta());
            Ok(call_result)
        }
    }
}

/// Convert a finished task call's outcome to its terminal task
/// payload: an executed call completes with its wire result
/// inlined; a dispatch refusal (or a payload that cannot be
/// carried) fails the task with that JSON-RPC error — the
/// extension's rule that terminal `failed` carries the error
/// that caused it.
fn outcome_to_task_payload(outcome: CallOutcome) -> TaskPayload {
    match outcome_to_response(outcome) {
        Ok(result) => {
            let value = serde_json::to_value(&result).expect("a CallToolResult serializes");
            match value {
                Value::Object(object) => TaskPayload::Completed { result: object },
                _ => TaskPayload::Failed {
                    error: crate::tasks::error_object(
                        INTERNAL_ERROR,
                        "Runtime returned a non-object result",
                    ),
                },
            }
        }
        Err(error) => TaskPayload::Failed {
            error: crate::tasks::error_object(error.code.0, &error.message),
        },
    }
}

/// The `_meta` every modern result carries: this server's identity
/// (PHLOWGARD-MAPPING A9 — the same name/version in discover,
/// list, and call results).
fn server_info_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert(
        META_SERVER_INFO.to_owned(),
        serde_json::json!({"name": SERVER_NAME, "version": SERVER_VERSION}),
    );
    meta
}

/// The caller's attention identity in a request's `_meta`: the
/// clientInfo name. This is the modern branch of the hand-rolled
/// server's `caller_identity`, and it is the specification
/// (PHLOWGARD-MAPPING B4): no `_meta` clientInfo → no identity →
/// attention tools fail closed in the domain dispatch.
fn caller_name(meta: &RequestMetaObject) -> Option<String> {
    meta.client_info().map(|info| info.name)
}

/// A string-valued `_meta` field, or `None` if absent or not a
/// string. The SemFW passport carriage (hand-off H1) rides here:
/// the token under `io.phlow/passport`, the freshness nonce
/// under `io.phlow/passportNonce`. Absence is not an error at
/// this layer — the domain dispatch decides (a configured
/// passport gate fails closed on a missing token).
fn meta_string(meta: &RequestMetaObject, key: &str) -> Option<String> {
    meta.0
        .0
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

/// Map a domain refusal to the SDK's error carriage, preserving
/// the refusal's code and message verbatim.
fn refusal_error(code: i32, message: String) -> ErrorData {
    match code {
        INVALID_PARAMS => ErrorData::invalid_params(message, None),
        INTERNAL_ERROR => ErrorData::internal_error(message, None),
        other => ErrorData::new(ErrorCode(other), message, None),
    }
}

impl<R: McpRuntime + Send + 'static> ServerHandler for PhlowHandler<R> {
    /// Modern era only: `server/discover` advertises exactly this
    /// one version and the SDK validates every request's `_meta`
    /// against it.
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    fn get_info(&self) -> RmcpServerConfig {
        // The decision-receipt extension is advertised only when
        // the operator configured a receipt signer: advertisement
        // is the offer, the client's per-request capabilities are
        // the negotiation, and an unconfigured server offers
        // nothing (see crate::receipt). The task-progress
        // extension (crate::progress) is advertised on both arms,
        // always beside the Tasks extension it rides on — never
        // alone. (The SDK's typestate builder takes extensions
        // before tools.) The Tasks extension (SEP-2663) lives in
        // the capabilities' extensions map too: `server/discover`
        // advertises it to every client, and only clients that
        // declare it back ever receive a task. This stays
        // lock-free (the cached bool and compiled-in constants
        // only): the SDK re-enters `get_info` per `tasks/*`
        // dispatch, and a locking `get_info` deadlocks polling
        // against an in-flight run. The MCP Apps board
        // (SEP-1865, crate::app) rides the same map: its UI
        // extension is inserted unconditionally and resources
        // are enabled alongside tools.
        let mut extensions = crate::progress::advertised_extensions();
        if self.receipts_offered {
            extensions.extend(crate::receipt::advertised_extensions());
        }
        extensions.insert(
            crate::app::UI_EXTENSION_ID.to_string(),
            crate::app::extension_settings(),
        );
        let capabilities = ServerCapabilities::builder()
            .enable_extensions_with(extensions)
            .enable_tools()
            .enable_resources()
            .enable_tasks()
            .build();
        RmcpServerConfig::new(capabilities)
            .with_server_info(Implementation::new(SERVER_NAME, SERVER_VERSION))
            .with_instructions(INSTRUCTIONS)
    }

    /// Discover, with the catalog's caching hints restored: the
    /// SDK's default `from_server_info` reports `ttlMs: 0` /
    /// `cacheScope: "private"`, where the hand-rolled server
    /// reported the catalog constants (A9).
    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        let result = DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        )
        .with_ttl_ms(CACHE_TTL_MS)
        .with_cache_scope(CacheScope::Public);
        debug_assert_eq!(CACHE_SCOPE, "public");
        Ok(result)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::with_all_items(rmcp_tools());
        result.ttl_ms = Some(CACHE_TTL_MS);
        result.cache_scope = Some(CacheScope::Public);
        result.meta = Some(server_info_meta());
        Ok(result)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult {
            resources: vec![crate::app::board_resource()],
            ..Default::default()
        })
    }

    /// Render the Apps board at read time from the server's live
    /// state. Any other URI is a typed refusal (`-32602`, naming
    /// the URI); a URI-less read never reaches here — the era
    /// guard refuses it first (see `crate::guard`).
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, ErrorData> {
        if request.uri != crate::app::BOARD_URI {
            return Err(ErrorData::invalid_params(
                format!("unknown resource: {}", request.uri),
                None,
            ));
        }
        let payload = {
            let mut server = self
                .server
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            server.workflow_board()
        };
        let html = crate::app::render_board(&payload);
        Ok(
            ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                uri: crate::app::BOARD_URI.to_string(),
                mime_type: Some(crate::app::APP_MIME_TYPE.to_string()),
                text: html,
                meta: Some(crate::app::resource_ui_meta()),
            }])
            .into(),
        )
    }

    /// Tool failures stay MCP `isError` results (never RPC
    /// errors), with the hand-rolled payloads: ASCII-escaped JSON
    /// text (json_ascii bytes, GAP-3 (i)) + `structuredContent`.
    /// Dispatch refusals (unknown tool, schema-invalid arguments)
    /// stay protocol errors with their original codes/messages.
    ///
    /// The one branch: a client that negotiated the Tasks
    /// extension calling the task-capable tool gets a task
    /// ([`PhlowHandler::call_tool_as_task`]). Every other call —
    /// every tool, from every client that did not negotiate —
    /// takes the synchronous path below, unchanged.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| serde_json::json!({}));
        let caller = caller_name(&context.meta);
        let passport = meta_string(&context.meta, crate::passport::META_PASSPORT);
        let nonce = meta_string(&context.meta, crate::passport::META_PASSPORT_NONCE);
        let receipts_negotiated = crate::receipt::negotiated(&context.meta);
        let tasks_negotiated = context
            .meta
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if tasks_negotiated && request.name == TASK_CAPABLE_TOOL {
            // The task-progress negotiation rides along: a
            // client that declared the extension gets a live
            // session for its task; any other client gets none,
            // and its behaviour is byte-identical to plain
            // SEP-2663.
            let progress = crate::progress::negotiated(&context.meta)
                .map(|settings| (settings, context.peer.clone()));
            return self.call_tool_as_task(
                request.name.into_owned(),
                args,
                caller,
                passport,
                nonce,
                progress,
            );
        }
        let (outcome, receipt) = {
            let mut server = self
                .server
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            server.call_tool_receipted(
                &request.name,
                &args,
                caller.as_deref(),
                passport.as_deref(),
                nonce.as_deref(),
                receipts_negotiated,
            )
        };
        match outcome {
            CallOutcome::Refusal { code, message } => {
                let mut error = refusal_error(code, message);
                // A phlowgard block under a negotiated receipt
                // extension: the receipt rides the refusal's
                // `data`, under the extension identifier. An
                // unnegotiated refusal is byte-identical to the
                // pre-extension one (no `data` at all).
                if let Some(receipt) = receipt {
                    error.data = Some(serde_json::json!({
                        crate::receipt::EXTENSION_ID: receipt,
                    }));
                }
                Err(error)
            }
            CallOutcome::Result { result, is_error } => {
                let text = match dumps(&result) {
                    Ok(text) => text,
                    Err(DumpsError::NonFiniteFloat) => {
                        return Err(ErrorData::internal_error(
                            "Runtime returned non-JSON data",
                            None,
                        ));
                    }
                };
                let mut call_result = if is_error {
                    CallToolResult::error(vec![ContentBlock::text(text)])
                } else {
                    CallToolResult::success(vec![ContentBlock::text(text)])
                };
                call_result.structured_content = Some(result);
                let mut meta = server_info_meta();
                // A negotiated receipt rides the result `_meta`
                // under the extension identifier, beside the
                // serverInfo every modern result carries.
                if let Some(receipt) = receipt {
                    meta.insert(crate::receipt::EXTENSION_ID.to_owned(), receipt);
                }
                call_result.meta = Some(meta);
                Ok(CallToolResponse::Complete(call_result))
            }
        }
    }

    /// SEP-2663 `tasks/get`: the task's current state, with
    /// terminal states carrying the run's result or error.
    /// Unknown (or TTL-swept) ids are invalid-params refusals.
    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        match self.tasks.snapshot(&request.task_id) {
            Some(detailed) => {
                let mut result = GetTaskResult::new(detailed);
                let mut meta = server_info_meta();
                // The task-progress floor channel: a client
                // that negotiated the extension gets the task's
                // full retained tail in the result `_meta`,
                // beside the serverInfo every modern result
                // carries. An unnegotiated `tasks/get` is
                // byte-identical to plain SEP-2663.
                if crate::progress::negotiated(&context.meta).is_some()
                    && let Some(tail) = self.tasks.progress_tail(&request.task_id)
                {
                    meta.insert(crate::progress::EXTENSION_ID.to_owned(), tail);
                }
                result.meta = Some(meta);
                Ok(result)
            }
            None => Err(ErrorData::invalid_params(
                format!("unknown task: {}", request.task_id),
                None,
            )),
        }
    }

    /// SEP-2663 `tasks/update`: the operator's decision for a
    /// held task. Approval releases the held call to a worker;
    /// denial fails the task in the store. The state change is
    /// observed via `tasks/get`; the acknowledgement is empty.
    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        match self
            .tasks
            .update(&request.task_id, &request.input_responses)
        {
            Ok(UpdateOutcome::Released(call)) => {
                self.spawn_task_worker(request.task_id.clone(), call);
                Ok(())
            }
            Ok(UpdateOutcome::Denied) => {
                // The denial is a terminal transition: it
                // flushes to the task's live session.
                flush_progress_live(&self.tasks, &self.progress_live, &request.task_id);
                Ok(())
            }
            Err(message) => Err(ErrorData::invalid_params(message, None)),
        }
    }

    /// SEP-2663 `tasks/cancel`: cooperative cancellation (see
    /// [`crate::tasks::TaskStore::cancel`]).
    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let outcome = self
            .tasks
            .cancel(&request.task_id)
            .map_err(|message| ErrorData::invalid_params(message, None));
        if outcome.is_ok() {
            // A held task's cancel is a terminal transition (a
            // working task's is only a recorded request — its
            // worker flushes when the outcome lands).
            flush_progress_live(&self.tasks, &self.progress_live, &request.task_id);
        }
        outcome
    }
}

/// Duplex buffer between the era guard and the SDK service. The
/// SDK consumes incrementally, so this only needs to cover
/// request/response bursts, not whole payloads.
const DUPLEX_BUFFER_BYTES: usize = 1024 * 1024;

/// Serve until stdin EOF: the era guard owns stdio, the SDK
/// service sits behind an in-process duplex, and a pump copies
/// its responses back to stdout through the same lock the guard
/// writes with. The `RunningService` is kept alive on
/// `waiting()` for the whole session — dropping it would close
/// the server after the first request.
async fn serve_modern<R: McpRuntime + Send + 'static>(
    handler: PhlowHandler<R>,
) -> std::io::Result<()> {
    let (client_side, server_side) = tokio::io::duplex(DUPLEX_BUFFER_BYTES);
    let (server_read, server_write) = tokio::io::split(server_side);
    let (client_read, client_write) = tokio::io::split(client_side);
    let stdout: crate::guard::SharedStdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));

    let ordering = crate::guard::Ordering::new();
    let serve = tokio::spawn(async move {
        let transport = AsyncRwTransport::new_server(server_read, server_write);
        match handler.serve(transport).await {
            Ok(running) => running
                .waiting()
                .await
                .map(|_| ())
                .map_err(|e| std::io::Error::other(e.to_string())),
            // The client closed the connection before selecting a
            // lifecycle (a probe, a spawn check, a client that only
            // ever wanted the refusal): bare EOF is a clean end of
            // session, as it was when the transport was hand-rolled.
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    });
    let mut pump = tokio::spawn(crate::guard::pump(
        client_read,
        Arc::clone(&stdout),
        Arc::clone(&ordering),
    ));

    // When stdin reaches EOF the guard shuts the duplex write
    // side down, which ends the SDK service; the pump ends when
    // the service's transport drops. The pump wait is bounded as
    // a backstop: a response still in flight when the service
    // ends gets its chance to drain, but a wedged pump cannot
    // hang exit.
    let guard_result = crate::guard::run(tokio::io::stdin(), client_write, stdout, ordering).await;
    let serve_result = match serve.await {
        Ok(result) => result,
        Err(e) => Err(std::io::Error::other(e.to_string())),
    };
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut pump)
        .await
        .is_err()
    {
        pump.abort();
    }
    guard_result.and(serve_result)
}

/// Run the stdio MCP server until EOF on stdin.
///
/// stdout is the protocol channel — diagnostics go to stderr
/// only. The domain server is built synchronously (it wraps the
/// runtime); only the framing runs on the async runtime, so the
/// CLI's synchronous command paths are untouched. The wrapped
/// runtime is closed exactly once when serving ends, on every
/// exit path, mirroring the hand-rolled `serve`'s `finally`.
pub fn serve_stdio<R: McpRuntime + Send + 'static>(server: McpServer<R>) -> std::io::Result<()> {
    serve_stdio_impl(server, false)
}

/// [`serve_stdio`], with the Tasks extension's operator-approval
/// hold armed: task-mode `phlow_run` calls are created
/// `input_required` and only execute when the operator approves
/// them through `tasks/update` (see [`crate::tasks`]). Arming
/// the hold is an operator-side act; the CLI wires it from the
/// environment, never from client input.
pub fn serve_stdio_with_task_approval<R: McpRuntime + Send + 'static>(
    server: McpServer<R>,
    require_task_approval: bool,
) -> std::io::Result<()> {
    serve_stdio_impl(server, require_task_approval)
}

fn serve_stdio_impl<R: McpRuntime + Send + 'static>(
    server: McpServer<R>,
    require_task_approval: bool,
) -> std::io::Result<()> {
    let shared = Arc::new(Mutex::new(server));
    let handler = PhlowHandler::with_task_approval(Arc::clone(&shared), require_task_approval);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve_modern(handler));
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .close();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::RequestMetaObject;

    #[test]
    fn caller_name_comes_from_meta_client_info_only() {
        // B4: identity is per-request `_meta` clientInfo. No
        // clientInfo → no identity (attention fails closed in
        // the domain); a named clientInfo is the identity.
        let meta = RequestMetaObject::new();
        assert_eq!(caller_name(&meta), None);

        let mut meta = RequestMetaObject::new();
        meta.set_client_info(Implementation::new("rose", "0.1.0"));
        assert_eq!(caller_name(&meta).as_deref(), Some("rose"));
    }

    #[test]
    fn server_info_meta_names_flow() {
        let meta = server_info_meta();
        let info = &meta[META_SERVER_INFO];
        assert_eq!(info["name"], "phlow");
        assert_eq!(info["version"], SERVER_VERSION);
    }

    #[test]
    fn receipt_extension_is_advertised_only_with_a_signer() {
        use crate::receipt::{EXTENSION_ID, ReceiptIssuer};
        use crate::server::FakeRuntime;

        let plain = PhlowHandler::new(Arc::new(Mutex::new(McpServer::new(FakeRuntime::default()))));
        let capabilities = plain.get_info().capabilities;
        // The Tasks extension (SEP-2663) legitimately occupies
        // the extensions map on every server; the invariant here
        // is narrower -- the RECEIPT extension is offered only
        // with a signer.
        assert!(
            capabilities
                .extensions
                .is_none_or(|extensions| !extensions.contains_key(EXTENSION_ID)),
            "no signer configured: the receipt extension is not advertised"
        );

        let mut server = McpServer::new(FakeRuntime::default());
        server.set_receipt_issuer(ReceiptIssuer::from_seeds(&[11u8; 32], &[23u8; 32]));
        let handler = PhlowHandler::new(Arc::new(Mutex::new(server)));
        let capabilities = handler.get_info().capabilities;
        let extensions = capabilities
            .extensions
            .expect("signer configured: advertised");
        let settings = &extensions[EXTENSION_ID];
        assert_eq!(settings["revision"], crate::receipt::EXTENSION_REVISION);
    }

    #[test]
    fn server_capabilities_advertise_the_tasks_extension() {
        // SEP-2663: discover/get_info carries the extension in
        // the capabilities' extensions map, beside tools.
        let handler = PhlowHandler::new(Arc::new(Mutex::new(McpServer::new(
            crate::server::FakeRuntime::ok(),
        ))));
        let info = handler.get_info();
        assert!(info.capabilities.tools.is_some());
        assert!(info.capabilities.supports_tasks());
    }

    #[test]
    fn progress_extension_is_advertised_beside_tasks_with_its_bounds() {
        // The convention's §2/§3: the identifier is advertised
        // alongside Tasks — on the no-signer arm too — with the
        // revision and the §5 bound values as its settings.
        let handler = PhlowHandler::new(Arc::new(Mutex::new(McpServer::new(
            crate::server::FakeRuntime::ok(),
        ))));
        let info = handler.get_info();
        assert!(info.capabilities.supports_tasks());
        let extensions = info.capabilities.extensions.expect("extensions advertised");
        let settings = &extensions[crate::progress::EXTENSION_ID];
        assert_eq!(settings["revision"], crate::progress::EXTENSION_REVISION);
        assert_eq!(
            settings["maxEventBytes"],
            crate::progress::MAX_EVENT_BYTES as u64
        );
        assert_eq!(
            settings["retainedEvents"],
            crate::progress::RETAINED_EVENTS as u64
        );
        assert_eq!(
            settings["retainedBytes"],
            crate::progress::RETAINED_BYTES as u64
        );
    }

    #[test]
    fn capabilities_advertise_the_apps_extension() {
        use crate::server::FakeRuntime;
        let handler =
            PhlowHandler::new(Arc::new(Mutex::new(McpServer::new(FakeRuntime::default()))));
        let capabilities = handler.get_info().capabilities;
        assert!(capabilities.tools.is_some(), "tools capability kept");
        assert!(
            capabilities.resources.is_some(),
            "resources capability added"
        );
        let extensions = capabilities.extensions.expect("extensions advertised");
        let ui = extensions
            .get(crate::app::UI_EXTENSION_ID)
            .expect("Apps extension advertised");
        assert_eq!(
            ui["mimeTypes"],
            serde_json::json!([crate::app::APP_MIME_TYPE])
        );
    }

    #[test]
    fn refusal_codes_are_preserved() {
        let error = refusal_error(INVALID_PARAMS, "Unknown Phlow tool".to_owned());
        assert_eq!(error.code.0, INVALID_PARAMS);
        assert_eq!(error.message, "Unknown Phlow tool");
        let error = refusal_error(INTERNAL_ERROR, "x".to_owned());
        assert_eq!(error.code.0, INTERNAL_ERROR);
    }
}
