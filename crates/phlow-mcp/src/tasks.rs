//! The MCP Tasks extension surface (SEP-2663,
//! `io.modelcontextprotocol/tasks`): phlow's long-running
//! workflow runs as durable tasks.
//!
//! The shape, in plain words: a client that declares the
//! extension in its capabilities may call the one task-capable
//! tool ([`TASK_CAPABLE_TOOL`], `phlow_run`) and get back a
//! `CreateTaskResult` — a task handle — instead of blocking on
//! the run. The run itself is the ordinary domain dispatch
//! ([`McpServer::call_tool_with_passport`], gates and all),
//! executed on a worker thread; the client polls `tasks/get`
//! for status, and the terminal state carries the run's real
//! result (or the JSON-RPC error that refused it). Clients that
//! do not declare the extension never see any of this: their
//! calls keep the synchronous behaviour, byte for byte.
//!
//! The operator-approval hold mirrors the A2A face's posture
//! (Owner's ruling of 2026-12-02, `phlow-cli`'s `a2a-serve`): a
//! task does not start until the operator approves it. When the
//! hold is armed (operator-side act — see
//! [`crate::handler::serve_stdio_with_task_approval`]), a
//! task-mode `phlow_run` is created in `input_required` with a
//! single elicitation input request ([`APPROVAL_INPUT_KEY`])
//! asking for an approve/deny decision, and the held call is
//! only dispatched when the decision arrives. One deliberate
//! divergence from the A2A face: there, approval can never
//! arrive over the wire, because that face is loopback HTTP and
//! its caller is not the operator; the MCP surface is stdio,
//! where the peer is the operator's own harness, so the
//! decision arrives through the task surface itself
//! (`tasks/update`). Underneath, nothing about the gate stack
//! changes: phlowgard's `decide()` still runs at dispatch,
//! unchanged — Tasks only changes how the approval question
//! reaches the operator.
//!
//! Bounds (Tiger Style): the store holds at most [`TASKS_MAX`]
//! records and refuses new tasks when full rather than evicting;
//! terminal records are swept once their TTL elapses;
//! cancellation is cooperative — a cancel that arrives while a
//! run is executing does not rewrite its outcome, and a cancel
//! that arrives before dispatch (or while held) lands as
//! `cancelled`. A task may sit in `working` for at most
//! [`TASK_WORKING_DEADLINE_MS`]; past that the run is presumed
//! wedged and the record is failed with a typed outcome-unknown
//! error the next time the store touches it, so a dead worker
//! can neither hang a polling client forever nor brick the
//! bounded store. A held (`input_required`) task is exempt: it
//! waits on a named human decision, and the operator's remedy
//! for an abandoned hold is `tasks/cancel`.
//!
//! Each record also carries a progress ring
//! ([`crate::progress`]): the `ai.qompass/task-progress`
//! convention's retained tail for the task, bounded by the
//! convention's own caps and swept with the record. Emission
//! is accepted only while the task is `working` — a held task
//! has emitted no run progress (the run has not started) and a
//! terminal task's tail is read-only — and emission never
//! touches the working-deadline accounting: progress is not
//! liveness.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{
    DetailedTask, ElicitRequest, ElicitRequestParams, ElicitationSchema, EnumSchema, InputRequest,
    InputRequests, InputResponses, JsonObject, Task, TaskPayload, TaskStatus,
};
use serde_json::{Map, Value};

use crate::progress::{ClientProgressSettings, EventDraft, ProgressDelta, ProgressRing};

/// The one task-capable tool: the bounded planner/coder/reviewer
/// run, the only catalog tool whose runtime is genuinely long or
/// approval-gated (the audit's per-tool rule: short tools keep
/// answering synchronously, which the extension permits).
pub const TASK_CAPABLE_TOOL: &str = "phlow_run";

/// Most task records one store holds. A full store refuses new
/// tasks; it never evicts a record a client may still poll.
/// (Mirrors the A2A task store's bound.)
pub const TASKS_MAX: usize = 1024;

/// Advertised task TTL: a terminal record is retained at least
/// this long after creation and may be discarded afterwards.
pub const TASK_TTL_MS: u64 = 3_600_000;

/// Suggested polling interval advertised on every task.
pub const TASK_POLL_INTERVAL_MS: u64 = 250;

/// Longest a task may remain in `working` before the store
/// presumes its run wedged and fails it (see
/// [`WORKING_DEADLINE_MESSAGE`]). Twelve times the terminal
/// TTL and far beyond any bounded `phlow_run` or broker lease —
/// the point is boundedness, not tightness: no task may occupy
/// the store, or a polling client, forever.
pub const TASK_WORKING_DEADLINE_MS: u64 = 14_400_000;

/// Typed failure carried by a task failed for exceeding its
/// working deadline: the run never landed an outcome, so the
/// honest terminal state is failure with the outcome unknown
/// (the async-tool discipline's end-a-call-early wording,
/// adapted to this surface).
pub const WORKING_DEADLINE_MESSAGE: &str = "task working deadline exceeded: \
    the run did not reach a terminal state within its working \
    deadline; its outcome is unknown";

/// The `inputRequests` key of the operator-approval elicitation
/// on a held task. The operator's `tasks/update` response must
/// answer exactly this key.
pub const APPROVAL_INPUT_KEY: &str = "operator-approval";

/// Typed refusal carried as a denied task's failure error: the
/// operator refused the run, so the workflow never executed.
/// (Worded after the A2A face's `APPROVAL_DENIED`, adjusted for
/// the decision arriving through the task surface.)
pub const APPROVAL_DENIED_MESSAGE: &str = "operator approval denied: the operator \
    refused this task through the task surface; the workflow was not run";

/// Source of fallback nonce material for task ids when the OS
/// randomness source is unavailable (see [`mint_task_id`]).
static FALLBACK_NONCE: AtomicU64 = AtomicU64::new(0);

/// Mint an unguessable task id: `task-` plus 128 bits of
/// randomness as hex. SEP-2663 (Final) requires task ids to
/// be unguessable — there is no `tasks/list` precisely because
/// ids cannot be enumerated — so an id must never be a
/// sequence a client could predict or walk. This store
/// originally minted `task-{serial}-{counter}` ids (the
/// approval queue's pattern, mirrored by the fathom, ardor,
/// and netorare stores); those ids were enumerable, and this
/// helper is the cure (2026-12-12, MCP Tasks wiring lane).
/// The `task-` prefix is kept so logs stay greppable; it
/// carries no information.
fn mint_task_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        // Fallback: SplitMix64 over time, pid, and a nonce —
        // never sequential, never the counter itself.
        let mut state = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (u64::from(std::process::id()) << 32)
            ^ FALLBACK_NONCE
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for byte in &mut bytes {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *byte = (z ^ (z >> 31)) as u8;
        }
    }
    let mut id = String::with_capacity(37);
    id.push_str("task-");
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// A validated tool call held at the operator-approval gate:
/// everything the worker needs to dispatch it unchanged once
/// the operator approves. The passport carriage rides along so
/// a held call loses none of the synchronous path's checks —
/// they all run at dispatch time, as they do today.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldCall {
    /// The tool's wire name.
    pub name: String,
    /// The call's arguments object.
    pub args: Value,
    /// The caller's attention identity (`_meta` clientInfo name).
    pub caller: Option<String>,
    /// The SemFW passport token from the request `_meta`, if any.
    pub passport: Option<String>,
    /// The passport freshness nonce from the request `_meta`, if any.
    pub nonce: Option<String>,
}

/// The outcome of answering a held task's input requests.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateOutcome {
    /// The operator approved: the held call is released to the
    /// caller of `update`, which owns spawning its worker.
    Released(HeldCall),
    /// The operator denied (or declined/cancelled the
    /// elicitation): the task is already terminal `failed` with
    /// the typed denial; nothing further runs.
    Denied,
}

/// One task record. The wire state is rebuilt from the record on
/// every read ([`TaskStore::snapshot`]), so the record is the
/// single source of truth.
struct TaskRecord {
    /// Current status payload (its `status()` is the task status).
    payload: TaskPayload,
    /// Status message for the wire `Task` (the hold notice while
    /// `input_required`; `None` otherwise).
    status_message: Option<String>,
    /// ISO 8601 creation timestamp (wire).
    created_at: String,
    /// ISO 8601 last-transition timestamp (wire).
    last_updated_at: String,
    /// When the record reached a terminal state (TTL sweeping).
    terminal_at: Option<Instant>,
    /// The held call, present exactly while `input_required`.
    held: Option<HeldCall>,
    /// A cooperative cancel arrived while the task was working.
    cancel_requested: bool,
    /// When the record entered `working` (creation, or release
    /// from the hold); `None` in every other state. The working
    /// deadline is measured from here.
    working_since: Option<Instant>,
    /// The task-progress convention's retained tail for this
    /// task (`crate::progress`): bounded by the convention's
    /// caps, swept with the record.
    progress: ProgressRing,
}

impl TaskRecord {
    /// The wire `Task` metadata for the current state.
    fn wire_task(&self, id: &str) -> Task {
        let mut task = Task::new(
            id.to_owned(),
            self.payload.status(),
            self.created_at.clone(),
            self.last_updated_at.clone(),
        )
        .with_ttl_ms(TASK_TTL_MS)
        .with_poll_interval_ms(TASK_POLL_INTERVAL_MS);
        if let Some(message) = &self.status_message {
            task = task.with_status_message(message.clone());
        }
        task
    }

    /// Note a state transition: refresh the wire timestamp and,
    /// on reaching a terminal state, start the TTL clock.
    fn transition(&mut self) {
        self.last_updated_at = iso8601_utc(SystemTime::now());
        if self.payload.status().is_terminal() && self.terminal_at.is_none() {
            self.terminal_at = Some(Instant::now());
        }
        // The working clock runs exactly while the record is in
        // `working`: entering the state (re)starts it, leaving
        // the state clears it. (The one mutation that stays in
        // `working` — recording a cancel request — does not call
        // `transition`, so the clock keeps its start.)
        self.working_since = if matches!(self.payload, TaskPayload::Working) {
            Some(Instant::now())
        } else {
            None
        };
    }

    /// Whether the record has sat in `working` past its
    /// deadline and its run must be presumed wedged.
    fn working_overdue(&self, now: Instant) -> bool {
        match self.working_since {
            Some(since) => {
                matches!(self.payload, TaskPayload::Working)
                    && now.duration_since(since) >= Duration::from_millis(TASK_WORKING_DEADLINE_MS)
            }
            None => false,
        }
    }

    /// Fail the record if it is past its working deadline;
    /// returns whether it transitioned. A worker that lands its
    /// outcome afterwards still records it through
    /// [`TaskStore::finish`] — the same posture as a
    /// mid-execution cancel, where the landed outcome stands.
    fn apply_working_deadline(&mut self, now: Instant) -> bool {
        if !self.working_overdue(now) {
            return false;
        }
        self.payload = TaskPayload::Failed {
            error: error_object(crate::protocol::INTERNAL_ERROR, WORKING_DEADLINE_MESSAGE),
        };
        self.status_message = None;
        self.transition();
        true
    }

    /// Whether the record is a terminal record past its TTL and
    /// may be discarded.
    fn expired(&self, now: Instant) -> bool {
        match self.terminal_at {
            Some(terminal) => now.duration_since(terminal) >= Duration::from_millis(TASK_TTL_MS),
            None => false,
        }
    }
}

/// The task store: bounded, TTL-swept, behind one mutex. All
/// state transitions happen here; the handler owns only the
/// worker threads that execute released calls.
pub struct TaskStore {
    inner: Mutex<StoreInner>,
}

struct StoreInner {
    records: BTreeMap<String, TaskRecord>,
}

impl TaskStore {
    /// A new, empty store.
    pub fn new() -> TaskStore {
        TaskStore {
            inner: Mutex::new(StoreInner {
                records: BTreeMap::new(),
            }),
        }
    }

    /// Create a task record and return its wire seed state.
    ///
    /// `held: Some(call)` creates the task at the
    /// operator-approval gate (`input_required`, the call stored
    /// for release on approval); `held: None` creates it
    /// `working`, and the caller spawns its worker with its own
    /// copy of the call. `task_text` is the run's task string,
    /// named in the approval elicitation.
    ///
    /// Fails with [`TaskStoreFull`] when the store is at bound
    /// after sweeping expired records.
    pub fn create(&self, held: Option<HeldCall>, task_text: &str) -> Result<Task, TaskStoreFull> {
        let mut inner = self.inner.lock().expect("task store lock");
        sweep_expired(&mut inner);
        fail_overdue_working(&mut inner);
        if inner.records.len() >= TASKS_MAX {
            return Err(TaskStoreFull);
        }
        // Unguessable id (see `mint_task_id`); re-mint on the
        // astronomically unlikely collision with a live record.
        let id = loop {
            let candidate = mint_task_id();
            if !inner.records.contains_key(&candidate) {
                break candidate;
            }
        };
        let now = iso8601_utc(SystemTime::now());
        let (payload, status_message, held) = match held {
            Some(call) => (
                TaskPayload::InputRequired {
                    input_requests: approval_input_requests(&id, task_text),
                },
                Some(format!(
                    "operator approval required: task {id} is held at the \
                     operator-approval gate; it runs only when the operator \
                     approves it through tasks/update"
                )),
                Some(call),
            ),
            None => (TaskPayload::Working, None, None),
        };
        let working_since = if held.is_none() {
            Some(Instant::now())
        } else {
            None
        };
        let record = TaskRecord {
            payload,
            status_message,
            created_at: now.clone(),
            last_updated_at: now,
            terminal_at: None,
            held,
            cancel_requested: false,
            working_since,
            progress: ProgressRing::new(),
        };
        let task = record.wire_task(&id);
        inner.records.insert(id, record);
        Ok(task)
    }

    /// The current wire state of one task, or `None` if the id
    /// is unknown (including swept past its TTL).
    pub fn snapshot(&self, id: &str) -> Option<DetailedTask> {
        let mut inner = self.inner.lock().expect("task store lock");
        fail_overdue_working(&mut inner);
        if let Some(record) = inner.records.get(id)
            && record.expired(Instant::now())
        {
            inner.records.remove(id);
            return None;
        }
        inner
            .records
            .get(id)
            .map(|record| DetailedTask::new(record.wire_task(id), record.payload.clone()))
    }

    /// Present one progress event for retention on a task's
    /// ring (`crate::progress`). Accepted only while the task
    /// is `working`; returns whether the event was presented
    /// (the ring's bounds may still drop it — the producer is
    /// never blocked or failed by them). Emission does not
    /// touch the working-deadline accounting: a task that
    /// emits progress forever and never lands an outcome is
    /// still failed at the deadline, its tail intact.
    pub fn emit_progress(&self, id: &str, draft: EventDraft) -> bool {
        let mut inner = self.inner.lock().expect("task store lock");
        fail_overdue_working(&mut inner);
        let Some(record) = inner.records.get_mut(id) else {
            return false;
        };
        if !matches!(record.payload, TaskPayload::Working) {
            return false;
        }
        record
            .progress
            .push(draft, Instant::now(), &iso8601_utc(SystemTime::now()));
        true
    }

    /// The task's floor-channel progress payload: the full
    /// retained tail as the §4 object, or `None` if the id is
    /// unknown (including swept past its TTL, as `snapshot`).
    pub fn progress_tail(&self, id: &str) -> Option<Value> {
        let mut inner = self.inner.lock().expect("task store lock");
        fail_overdue_working(&mut inner);
        if let Some(record) = inner.records.get(id)
            && record.expired(Instant::now())
        {
            inner.records.remove(id);
            return None;
        }
        inner
            .records
            .get(id)
            .map(|record| record.progress.tail_payload())
    }

    /// The task's live-channel progress delta for one session:
    /// retained events past `after_seq`, filtered and capped
    /// per the client's negotiated settings (`crate::progress`).
    pub fn progress_delta(
        &self,
        id: &str,
        after_seq: u64,
        settings: &ClientProgressSettings,
    ) -> Option<ProgressDelta> {
        let inner = self.inner.lock().expect("task store lock");
        inner
            .records
            .get(id)
            .map(|record| record.progress.delta(after_seq, settings))
    }

    /// Record that the live channel has been offered a task's
    /// progress up to `seq` (the coalescing policy's "unsent"
    /// cursor).
    pub fn mark_progress_live_sent(&self, id: &str, seq: u64) {
        let mut inner = self.inner.lock().expect("task store lock");
        if let Some(record) = inner.records.get_mut(id) {
            record.progress.mark_live_sent(seq);
        }
    }

    /// Answer a held task's input requests with the operator's
    /// decision. On approval the held call is released (the
    /// record is `working`; the caller spawns its worker). On
    /// denial the record is terminal `failed` with the typed
    /// denial. Malformed or misaddressed responses are errors
    /// and leave the task held.
    pub fn update(&self, id: &str, responses: &InputResponses) -> Result<UpdateOutcome, String> {
        let mut inner = self.inner.lock().expect("task store lock");
        fail_overdue_working(&mut inner);
        let Some(record) = inner.records.get_mut(id) else {
            return Err(format!("unknown task: {id}"));
        };
        if !matches!(record.payload, TaskPayload::InputRequired { .. }) {
            return Err(format!(
                "task {id} is not awaiting input (status: {})",
                status_name(record.payload.status())
            ));
        }
        let approved = approval_decision(responses)?;
        let call = record
            .held
            .take()
            .expect("an input_required record holds its call");
        record.status_message = None;
        if approved {
            record.payload = TaskPayload::Working;
            record.transition();
            Ok(UpdateOutcome::Released(call))
        } else {
            record.payload = TaskPayload::Failed {
                error: error_object(crate::protocol::INVALID_PARAMS, APPROVAL_DENIED_MESSAGE),
            };
            record.transition();
            Ok(UpdateOutcome::Denied)
        }
    }

    /// Cooperative cancellation. A held task cancels at once; a
    /// working task records the request (its worker observes it
    /// before dispatch — a run already executing keeps its
    /// outcome); a terminal task is a no-op acknowledgement.
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("task store lock");
        fail_overdue_working(&mut inner);
        let Some(record) = inner.records.get_mut(id) else {
            return Err(format!("unknown task: {id}"));
        };
        match record.payload {
            TaskPayload::InputRequired { .. } => {
                record.held = None;
                record.status_message = None;
                record.payload = TaskPayload::Cancelled;
                record.transition();
            }
            TaskPayload::Working => {
                record.cancel_requested = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// A worker's pre-dispatch check: `false` means the task was
    /// cancelled while queued and must not execute (the record is
    /// already terminal `cancelled`).
    pub fn begin_execution(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().expect("task store lock");
        let Some(record) = inner.records.get_mut(id) else {
            return false;
        };
        if record.apply_working_deadline(Instant::now()) {
            return false;
        }
        if record.cancel_requested && matches!(record.payload, TaskPayload::Working) {
            record.payload = TaskPayload::Cancelled;
            record.transition();
            return false;
        }
        true
    }

    /// Land a finished worker's outcome as the task's terminal
    /// state. A cancel that arrived mid-execution does not
    /// rewrite the outcome (cooperative cancellation).
    pub fn finish(&self, id: &str, payload: TaskPayload) {
        let mut inner = self.inner.lock().expect("task store lock");
        if let Some(record) = inner.records.get_mut(id) {
            record.payload = payload;
            record.status_message = None;
            record.transition();
        }
    }
}

impl Default for TaskStore {
    fn default() -> TaskStore {
        TaskStore::new()
    }
}

/// The store is at its record bound; the task was not created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskStoreFull;

/// Drop terminal records past their TTL.
fn sweep_expired(inner: &mut StoreInner) {
    let now = Instant::now();
    inner.records.retain(|_, record| !record.expired(now));
}

/// Fail every record past its working deadline (see
/// [`TaskRecord::apply_working_deadline`]). Applied lazily at
/// the store's entry points: the store has no timer thread, so
/// a wedged task transitions the next time any call touches
/// the store — and a polling client therefore always observes
/// the terminal truth rather than `working` forever.
fn fail_overdue_working(inner: &mut StoreInner) {
    let now = Instant::now();
    for record in inner.records.values_mut() {
        record.apply_working_deadline(now);
    }
}

/// The wire name of a task status (the extension's snake_case).
fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Working => "working",
        TaskStatus::InputRequired => "input_required",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        _ => "unknown",
    }
}

/// A JSON-RPC error object (the `failed` payload's `error`).
pub fn error_object(code: i32, message: &str) -> JsonObject {
    let mut error = Map::new();
    error.insert("code".to_owned(), Value::from(code));
    error.insert("message".to_owned(), Value::String(message.to_owned()));
    error
}

/// The approval elicitation a held task surfaces: one form
/// request asking for an approve/deny decision on the run.
fn approval_input_requests(task_id: &str, task_text: &str) -> InputRequests {
    let decision = EnumSchema::builder(vec!["approve".to_owned(), "deny".to_owned()]).build();
    let schema = ElicitationSchema::builder()
        .title("Operator approval")
        .required_enum_schema("decision", decision)
        .build()
        .expect("the compiled-in approval schema is valid");
    let preview: String = task_text.chars().take(200).collect();
    let params = ElicitRequestParams::FormElicitationParams {
        meta: None,
        message: format!(
            "Approve the phlow run held at the operator-approval gate \
             (task {task_id})? Task: {preview}"
        ),
        requested_schema: schema,
    };
    let mut requests = InputRequests::new();
    requests.insert(
        APPROVAL_INPUT_KEY.to_owned(),
        InputRequest::Elicitation(ElicitRequest::new(params)),
    );
    requests
}

/// Parse the operator's decision out of a `tasks/update`
/// response set: `Ok(true)` approves, `Ok(false)` denies (an
/// explicit deny, or declining/cancelling the elicitation —
/// either way the run does not proceed). Anything else is a
/// named error and the task stays held.
fn approval_decision(responses: &InputResponses) -> Result<bool, String> {
    let Some(raw) = responses.get(APPROVAL_INPUT_KEY) else {
        return Err(format!(
            "the approval gate must be answered under the \"{APPROVAL_INPUT_KEY}\" input request key"
        ));
    };
    match raw.get("action").and_then(Value::as_str) {
        Some("accept") => {
            match raw
                .get("content")
                .and_then(|content| content.get("decision"))
                .and_then(Value::as_str)
            {
                Some("approve") => Ok(true),
                Some("deny") => Ok(false),
                _ => Err(
                    "approval response content must carry decision: \"approve\" or \"deny\""
                        .to_owned(),
                ),
            }
        }
        Some("decline") | Some("cancel") => Ok(false),
        _ => Err(
            "approval response must be an elicitation result with action \
             accept, decline, or cancel"
                .to_owned(),
        ),
    }
}

/// Format a system time as an ISO 8601 UTC timestamp
/// (`YYYY-MM-DDTHH:MM:SSZ`). The civil conversion is Howard
/// Hinnant's `civil_from_days`; the crate carries no date
/// dependency for this one format.
pub fn iso8601_utc(time: SystemTime) -> String {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let secs = duration.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year_base = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year_base + 1 } else { year_base };
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn held_call() -> HeldCall {
        HeldCall {
            name: TASK_CAPABLE_TOOL.to_owned(),
            args: json!({"task": "do the thing"}),
            caller: Some("rose".to_owned()),
            passport: None,
            nonce: None,
        }
    }

    fn approve_responses() -> InputResponses {
        let mut responses = InputResponses::new();
        responses.insert(
            APPROVAL_INPUT_KEY.to_owned(),
            json!({"action": "accept", "content": {"decision": "approve"}}),
        );
        responses
    }

    fn deny_responses() -> InputResponses {
        let mut responses = InputResponses::new();
        responses.insert(
            APPROVAL_INPUT_KEY.to_owned(),
            json!({"action": "accept", "content": {"decision": "deny"}}),
        );
        responses
    }

    #[test]
    fn minted_task_ids_are_unguessable_and_well_shaped() {
        // SEP-2663: ids are unguessable — `task-` plus 128 bits
        // of randomness as hex, never a sequence.
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..256 {
            let id = mint_task_id();
            assert_eq!(id.len(), 37, "task- + 32 hex chars: {id}");
            assert!(id.starts_with("task-"), "{id}");
            assert!(
                id[5..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "lowercase hex body: {id}"
            );
            assert!(seen.insert(id), "ids must not repeat");
        }
        // Adversarial: the old serial-counter shape (task-1-1,
        // task-1-2, …) must be unreachable.
        assert!(!seen.contains("task-1-1"));
        // Two stores mint disjoint ids (no shared sequence).
        let a = TaskStore::new();
        let b = TaskStore::new();
        let first_a = a.create(None, "run").expect("create").task_id;
        let first_b = b.create(None, "run").expect("create").task_id;
        assert_ne!(first_a, first_b);
    }

    #[test]
    fn iso8601_known_epochs() {
        assert_eq!(iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_767_225_600)),
            "2026-01-01T00:00:00Z"
        );
        // Leap day: 2028-02-29T12:00:00Z.
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_835_438_400)),
            "2028-02-29T12:00:00Z"
        );
    }

    #[test]
    fn working_task_lifecycle() {
        let store = TaskStore::new();
        let task = store.create(None, "ignored").expect("create");
        assert_eq!(task.status, TaskStatus::Working);
        assert_eq!(task.ttl_ms, Some(TASK_TTL_MS));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
        assert!(store.begin_execution(&task.task_id));
        store.finish(
            &task.task_id,
            TaskPayload::Completed {
                result: error_object(0, "unused"),
            },
        );
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Completed);
    }

    /// Age a record's working clock past the deadline.
    fn age_working_past_deadline(store: &TaskStore, id: &str) {
        let mut inner = store.inner.lock().expect("task store lock");
        let record = inner.records.get_mut(id).expect("record");
        record.working_since = Some(
            Instant::now()
                .checked_sub(Duration::from_millis(TASK_WORKING_DEADLINE_MS + 1_000))
                .expect("system uptime exceeds the working deadline"),
        );
    }

    #[test]
    fn working_task_past_deadline_fails_with_outcome_unknown() {
        let store = TaskStore::new();
        let task = store.create(None, "ignored").expect("create");
        age_working_past_deadline(&store, &task.task_id);
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
        match &snapshot.payload {
            TaskPayload::Failed { error } => {
                assert_eq!(
                    error.get("message").and_then(Value::as_str),
                    Some(WORKING_DEADLINE_MESSAGE)
                );
            }
            other => panic!("expected failed payload, got {other:?}"),
        }
        // The failed record is retained for its terminal TTL,
        // not swept on the spot: a later poll reads the same
        // terminal state.
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
    }

    #[test]
    fn working_task_within_deadline_is_untouched() {
        let store = TaskStore::new();
        let task = store.create(None, "ignored").expect("create");
        {
            let mut inner = store.inner.lock().expect("task store lock");
            let record = inner.records.get_mut(&task.task_id).expect("record");
            record.working_since = Some(
                Instant::now()
                    .checked_sub(Duration::from_millis(TASK_WORKING_DEADLINE_MS - 1_000))
                    .expect("system uptime exceeds the working deadline"),
            );
        }
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
    }

    #[test]
    fn held_task_is_deadline_exempt() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        // Even with a stale clock value planted, a held record
        // is not in `working` and cannot deadline-fail: it waits
        // on the operator's decision.
        {
            let mut inner = store.inner.lock().expect("task store lock");
            let record = inner.records.get_mut(&task.task_id).expect("record");
            record.working_since = Some(
                Instant::now()
                    .checked_sub(Duration::from_millis(TASK_WORKING_DEADLINE_MS + 1_000))
                    .expect("system uptime exceeds the working deadline"),
            );
        }
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::InputRequired);
    }

    #[test]
    fn released_task_clock_starts_at_release() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        let outcome = store
            .update(&task.task_id, &approve_responses())
            .expect("update");
        assert!(matches!(outcome, UpdateOutcome::Released(_)));
        // Fresh from release, the task is inside its deadline.
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
        // Aged past the deadline from release, it fails.
        age_working_past_deadline(&store, &task.task_id);
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
    }

    #[test]
    fn create_applies_the_deadline_to_wedged_records() {
        let store = TaskStore::new();
        let wedged = store.create(None, "ignored").expect("create");
        age_working_past_deadline(&store, &wedged.task_id);
        let _second = store.create(None, "ignored").expect("create");
        let snapshot = store.snapshot(&wedged.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Failed);
    }

    #[test]
    fn held_task_approve_releases_the_call() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        assert_eq!(task.status, TaskStatus::InputRequired);
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        match &snapshot.payload {
            TaskPayload::InputRequired { input_requests } => {
                assert!(input_requests.contains_key(APPROVAL_INPUT_KEY));
            }
            other => panic!("expected input_required payload, got {other:?}"),
        }
        let outcome = store
            .update(&task.task_id, &approve_responses())
            .expect("update");
        assert_eq!(outcome, UpdateOutcome::Released(held_call()));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Working);
    }

    #[test]
    fn held_task_deny_fails_with_the_typed_refusal() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        let outcome = store
            .update(&task.task_id, &deny_responses())
            .expect("update");
        assert_eq!(outcome, UpdateOutcome::Denied);
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        match &snapshot.payload {
            TaskPayload::Failed { error } => {
                assert_eq!(error["message"], APPROVAL_DENIED_MESSAGE);
            }
            other => panic!("expected failed payload, got {other:?}"),
        }
    }

    #[test]
    fn held_task_decline_is_a_denial() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        let mut responses = InputResponses::new();
        responses.insert(APPROVAL_INPUT_KEY.to_owned(), json!({"action": "decline"}));
        let outcome = store.update(&task.task_id, &responses).expect("update");
        assert_eq!(outcome, UpdateOutcome::Denied);
    }

    #[test]
    fn malformed_update_leaves_the_task_held() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        // Wrong key.
        let mut responses = InputResponses::new();
        responses.insert(
            "something-else".to_owned(),
            json!({"action": "accept", "content": {"decision": "approve"}}),
        );
        assert!(store.update(&task.task_id, &responses).is_err());
        // Right key, no decision.
        let mut responses = InputResponses::new();
        responses.insert(APPROVAL_INPUT_KEY.to_owned(), json!({"action": "accept"}));
        assert!(store.update(&task.task_id, &responses).is_err());
        // Still held, and a well-formed answer still lands.
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::InputRequired);
        let outcome = store
            .update(&task.task_id, &approve_responses())
            .expect("update");
        assert!(matches!(outcome, UpdateOutcome::Released(_)));
    }

    #[test]
    fn update_and_cancel_refuse_unknown_and_unheld_tasks() {
        let store = TaskStore::new();
        assert!(store.update("task-nope-1", &approve_responses()).is_err());
        assert!(store.cancel("task-nope-1").is_err());
        let task = store.create(None, "x").expect("create");
        // A working task is not awaiting input.
        assert!(store.update(&task.task_id, &approve_responses()).is_err());
    }

    #[test]
    fn cancel_held_task_is_terminal_cancelled() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        store.cancel(&task.task_id).expect("cancel");
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
        // A late approval cannot resurrect it.
        assert!(store.update(&task.task_id, &approve_responses()).is_err());
    }

    #[test]
    fn cancel_working_task_stops_its_worker_before_dispatch() {
        let store = TaskStore::new();
        let task = store.create(None, "x").expect("create");
        store.cancel(&task.task_id).expect("cancel");
        assert!(!store.begin_execution(&task.task_id));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
    }

    #[test]
    fn cancel_terminal_task_is_a_noop_ack() {
        let store = TaskStore::new();
        let task = store.create(None, "x").expect("create");
        store.finish(&task.task_id, TaskPayload::Cancelled);
        store.cancel(&task.task_id).expect("cancel");
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
    }

    #[test]
    fn progress_is_retained_while_working_and_read_back_as_tail() {
        let store = TaskStore::new();
        let task = store.create(None, "x").expect("create");
        assert!(store.emit_progress(&task.task_id, EventDraft::phase("run", None, None)));
        assert!(store.emit_progress(&task.task_id, EventDraft::percent(25)));
        let tail = store.progress_tail(&task.task_id).expect("tail");
        assert_eq!(tail["revision"], "1");
        assert_eq!(tail["latestSeq"], 2);
        assert_eq!(tail["droppedEvents"], 0);
        let events = tail["events"].as_array().expect("events array");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["kind"], "phase");
        assert_eq!(events[1]["kind"], "percent");
        // An unknown id has no tail.
        assert!(store.progress_tail("task-999-999").is_none());
        assert!(!store.emit_progress("task-999-999", EventDraft::percent(1)));
    }

    #[test]
    fn held_task_emits_no_progress_and_terminal_tail_is_read_only() {
        let store = TaskStore::new();
        let task = store
            .create(Some(held_call()), "do the thing")
            .expect("create");
        // The design's §6: a held task has emitted no run
        // progress — the run has not started.
        assert!(!store.emit_progress(&task.task_id, EventDraft::phase("run", None, None)));
        let tail = store.progress_tail(&task.task_id).expect("tail");
        assert_eq!(tail["events"].as_array().expect("events array").len(), 0);
        // Release, emit, finish: the tail survives the terminal
        // transition and no further emission is accepted.
        let outcome = store
            .update(&task.task_id, &approve_responses())
            .expect("update");
        assert!(matches!(outcome, UpdateOutcome::Released(_)));
        assert!(store.emit_progress(&task.task_id, EventDraft::phase("run", None, None)));
        store.finish(&task.task_id, TaskPayload::Cancelled);
        assert!(!store.emit_progress(&task.task_id, EventDraft::percent(99)));
        let tail = store.progress_tail(&task.task_id).expect("tail");
        assert_eq!(tail["events"].as_array().expect("events array").len(), 1);
    }

    #[test]
    fn cancel_keeps_the_retained_progress_tail() {
        let store = TaskStore::new();
        let task = store.create(None, "x").expect("create");
        assert!(store.emit_progress(&task.task_id, EventDraft::note("before the cancel")));
        store.cancel(&task.task_id).expect("cancel");
        assert!(!store.begin_execution(&task.task_id));
        let snapshot = store.snapshot(&task.task_id).expect("snapshot");
        assert_eq!(snapshot.status(), TaskStatus::Cancelled);
        // The design's §6: the progress a cancelled run emitted
        // stays readable for the record's retained life.
        let tail = store.progress_tail(&task.task_id).expect("tail");
        let events = tail["events"].as_array().expect("events array");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["text"], "before the cancel");
    }
}
