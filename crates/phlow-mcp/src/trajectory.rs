//! The phlowgard trajectory gate for the MCP face (SemFW
//! follow-on, Owner ruling 2026-12-06, option A of the
//! missing-decide walk).
//!
//! The passport gate ([`crate::passport`]) decides what a
//! *credential* permits. This gate decides what a *session's
//! history* permits: every call the mediation admits is
//! proposed to phlowgard's real `decide()` over a per-session
//! [`Trajectory`] — the same propose → dispatch → record-result
//! lifecycle the runtime orchestrator runs (`phlow-runtime`'s
//! multiagent driver), at the MCP dispatch point. Effective
//! permission at this face is the conjunction of the layers,
//! each with a disjoint concern, evaluated in order:
//!
//! 1. the strict argument schema (what shape a call has),
//! 2. the passport gate, when configured (who may call, under
//!    which task binding, within which declared scope —
//!    including the [`PassportCeiling`](crate::PassportCeiling)
//!    deployment-shape confinement it carries),
//! 3. this gate, when configured (what the accumulated session
//!    trajectory's label flow still allows).
//!
//! A call refused by an earlier layer never reaches a later
//! one, so a passport-refused or schema-refused call is never
//! proposed to the trajectory and never enters its log: each
//! layer's log holds exactly what that layer decided.
//!
//! # Event vocabulary
//!
//! No new event kinds. An MCP tool call is a
//! [`ProposedAction::ToolCall`] — the same action kind the
//! orchestrator proposes — and the trajectory records exactly
//! the events [`Trajectory::propose`] and
//! [`Trajectory::record_tool_result`] produce:
//! `SessionStarted`, `ToolProposed`, `ToolAllowed` /
//! `ToolBlocked`, and, on successful execution only,
//! `ToolResult`. Kinds with no honest producer at this face
//! are never fabricated: `FocusPublished` / `FocusSwitched`
//! belong to the runtime's attention machinery (the board
//! itself is shared with the runtime gate — see
//! [`McpServer::set_attention_board`](crate::McpServer)) — an
//! attention tool call here is an ordinary `ToolCall`;
//! `DataRead` and the `Message*` kinds belong to the runtime's
//! own session log (a `phlow_run`'s internal trajectory is the
//! runtime's, nested inside this face's single `ToolCall` for
//! the run); `ApprovalGranted` is an operator act recorded in
//! the runtime's trajectory — an MCP client cannot mint one,
//! and this mediation never writes one on a client's behalf;
//! `Sanitized` requires a sanitizer run, and none runs here.
//!
//! # Session identity and lifecycle
//!
//! A trajectory is keyed by the transport caller identity
//! (the `_meta` clientInfo name, the same identity the
//! attention tools and the passport holder binding use),
//! refined by the verified passport's `task_id` when a
//! passport gate is configured: one caller working two tasks
//! holds two trajectories, and a re-issued passport for the
//! same task continues that task's trajectory rather than
//! resetting it. With the gate configured, a caller with no
//! transport identity is refused — the gate fails closed
//! rather than keying history to an anonymous shared bucket
//! every unidentified caller would share.
//!
//! A trajectory starts lazily, at the first gated call under
//! its key, and lives only in this server's memory. The stdio
//! surface builds one [`McpServer`](crate::McpServer) per
//! connection, so a trajectory ends when its connection ends;
//! nothing is persisted and no history can be imported, so a
//! reconnect starts from the policy's start label — a client
//! cannot replay a favourable history, and, stated just as
//! plainly, per-session caps reset with the connection. The
//! passport layer (short expiry, per-task binding, single-use
//! freshness) is what binds a caller across connections; this
//! gate governs a session, and says so.
//!
//! Bounds: a trajectory's log is capped by phlowgard's own
//! `EVENTS_MAX`; a full log makes `propose` fail, and this
//! gate fails closed on that error. The number of live
//! trajectories is capped at [`TRAJECTORIES_MAX`]; past the
//! cap, a call under a *new* key is refused (existing sessions
//! are unaffected) rather than letting unbounded caller-named
//! state accumulate in a long-lived server.
//!
//! With no gate configured the mediation never touches this
//! module and dispatch is byte-identical to the pre-gate
//! behaviour.
//!
//! # Provenance (SRGuard Tranche 1, Piece B)
//!
//! Beside the label gate, this module runs phlowgard's
//! deterministic per-argument provenance (see
//! `phlow_phlowgard::provenance`). The runtime declares session
//! content as it arrives — tool outputs through
//! [`TrajectoryGate::record_result_with_output`], user turns and
//! other content through [`TrajectoryGate::note_user_turn`] /
//! [`TrajectoryGate::note_content`] — and at propose time the
//! gate computes the call's provenance map over the declared
//! corpus, records it in the trajectory as a
//! `ToolProvenance` event, and enforces the contract's
//! `arg_provenance` requirement on the attention route: a
//! violating call that `decide()` allowed is *held* (refused
//! with the provenance reason) unless a live authority approval
//! clearing the `provenance` mark exists in the log. `decide()`
//! itself is untouched; its recorded verdict stays truthful —
//! the hold is this layer's act, and the `ToolProvenance` event
//! is its record.
//!
//! One deployment fact, stated plainly: the MCP transport never
//! carries user turns, so at this face the corpus holds user
//! turns only when a co-deployed runtime declares them through
//! `note_user_turn`. Without such a producer, values tracing
//! only to tool outputs classify response-supplied — which is
//! the in-envelope injection surface this layer exists to catch.
//!
//! # Result verification
//!
//! Beside the label gate, this module runs phlowgard's
//! deterministic result verification (see
//! `phlow_phlowgard::verify`). A contract may declare
//! verifiers over its tool's returned content;
//! [`TrajectoryGate::record_result_with_output`] evaluates them
//! at the record seam, before the result is released. A result
//! that passes is recorded with the digest of the content
//! actually returned. A result that fails is recorded as
//! `ToolResultRejected` — no delta joins, no effects are
//! recorded, no approval is consumed — the withheld content
//! never enters the session corpus, and the caller refuses
//! with the typed failure ([`verification_message`]) in the
//! content's place. A contract that declares no verifiers
//! behaves exactly as it did before this layer existed. The
//! verifier is a release gate on results, never a second
//! authorizer: `decide()` remains the sole authority over
//! what may be attempted.

use std::collections::HashMap;
use std::sync::Arc;

use phlow_phlowgard::gate::{BlockInfo, BlockReason};
use phlow_phlowgard::provenance::{
    CORPUS_BYTES_MAX, CORPUS_ENTRIES_MAX, CORPUS_ENTRY_BYTES_MAX, CorpusEntry, SourceKind,
    attention_marks, compute_provenance, provenance_cleared,
};
use phlow_phlowgard::triple_record::{ExecOutcome, TripleRecorder, summarise_state};
use phlow_phlowgard::verify::{VerificationFailure, VerifiedRecordError};
use phlow_phlowgard::{ArgProvenanceReq, Decision, Event, Policy, ProposedAction, Trajectory};
use serde_json::{Value, json};

use crate::protocol::tool_specs;

/// Most session trajectories one server holds at once.
pub const TRAJECTORIES_MAX: usize = 64;

/// The session key: transport caller identity, refined by the
/// verified passport's task binding when one was presented.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SessionKey {
    caller: String,
    task: Option<String>,
}

/// One session's declared corpus: the content the runtime has
/// attributed to a source, in declaration order, with its total
/// byte count. Shared by both trajectory gates (this module's
/// and the hybrid's).
#[derive(Default)]
pub(crate) struct SessionCorpus {
    entries: Vec<CorpusEntry>,
    bytes: usize,
}

impl SessionCorpus {
    /// Declare one entry, enforcing the corpus bounds. A refused
    /// declaration is an error the caller hears about — never a
    /// silent truncation, which would misattribute the tail.
    pub(crate) fn note(&mut self, entry: CorpusEntry) -> Result<(), String> {
        if entry.text.len() > CORPUS_ENTRY_BYTES_MAX {
            return Err(format!(
                "phlowgard: corpus entry from {} is {} bytes; the bound is {CORPUS_ENTRY_BYTES_MAX}",
                entry.source,
                entry.text.len()
            ));
        }
        if self.entries.len() >= CORPUS_ENTRIES_MAX {
            return Err(format!(
                "phlowgard: session corpus is full ({CORPUS_ENTRIES_MAX} entries); refusing a new declaration"
            ));
        }
        if self.bytes + entry.text.len() > CORPUS_BYTES_MAX {
            return Err(format!(
                "phlowgard: session corpus byte bound ({CORPUS_BYTES_MAX}) would be exceeded; refusing a new declaration"
            ));
        }
        self.bytes += entry.text.len();
        self.entries.push(entry);
        Ok(())
    }

    /// The declared entries, in declaration order.
    pub(crate) fn entries(&self) -> &[CorpusEntry] {
        &self.entries
    }
}

/// The provenance step both trajectory gates run after
/// `decide()`: compute the proposed call's provenance map over
/// the session corpus, record it as a `ToolProvenance` event,
/// and — when `decide()` allowed the call but the map violates
/// the contract's `arg_provenance` requirement and no live
/// approval clears the mark — return the hold reason the caller
/// refuses with. A recording failure (a full log) is an error:
/// this layer fails closed, like the gate it sits beside.
pub(crate) fn provenance_step(
    policy: &Policy,
    trajectory: &mut Trajectory,
    corpus: &SessionCorpus,
    tool: &str,
    args: &Value,
    decision: &Decision,
) -> Result<(), String> {
    let contract = policy.tool(tool);
    let requirement = contract
        .map(|contract| contract.requires.arg_provenance)
        .unwrap_or_default();
    let map = compute_provenance(tool, args, requirement, corpus.entries());
    let marks = attention_marks(&map);
    let digest = decision.digest().to_string();
    trajectory
        .record(Event::ToolProvenance {
            tool: tool.to_string(),
            digest: digest.clone(),
            map: map.clone(),
            attention: marks.clone(),
        })
        .map_err(|err| format!("phlowgard: {err}"))?;
    if decision.is_allow()
        && !marks.is_empty()
        && !contract.is_some_and(|contract| {
            provenance_cleared(policy, trajectory.events(), contract, &digest)
        })
    {
        return Err(format!(
            "phlowgard: provenance hold: {tool} argument value(s) at {} do not meet the \
             contract's arg_provenance requirement ({}); dispatch held — a live authority \
             approval clearing the `provenance` mark for this action is required",
            map.violations.join(", "),
            requirement_token(requirement),
        ));
    }
    Ok(())
}

/// The TOML token for a provenance requirement (for messages).
fn requirement_token(requirement: ArgProvenanceReq) -> &'static str {
    match requirement {
        ArgProvenanceReq::Any => "any",
        ArgProvenanceReq::User => "user",
        ArgProvenanceReq::UserOrDelegated => "user-or-delegated",
    }
}

/// Render a tool result for the corpus: the string itself for a
/// string result, else its canonical JSON rendering.
pub(crate) fn render_output(output: &Value) -> String {
    match output {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// One session at this gate: its trajectory, its declared
/// corpus, and the workflow step it is currently in.
struct SessionState {
    trajectory: Trajectory,
    corpus: SessionCorpus,
    /// The step last noted by the host through
    /// [`TrajectoryGate::note_step`]; `None` until the first
    /// note. The trajectory's fold is the authority — this
    /// field only remembers what the gate last recorded, so an
    /// unchanged step appends nothing.
    step: Option<String>,
}

/// The recorded session id for a session key: the caller, with
/// the task binding appended when one refines the key.
fn session_id(key: &SessionKey) -> String {
    match &key.task {
        Some(task) => format!("{}#{task}", key.caller),
        None => key.caller.clone(),
    }
}

/// The triple recorder's state summary for one trajectory.
pub(crate) fn state_summary(trajectory: &Trajectory, policy: &Policy) -> Value {
    let Ok(snap) = trajectory.snapshot() else {
        return json!({"unavailable": true});
    };
    let effects: Vec<String> = phlow_phlowgard::trajectory::fold(policy, trajectory.events())
        .map(|folded| folded.effects.iter().cloned().collect())
        .unwrap_or_default();
    summarise_state(&snap, &effects, trajectory.events().len())
}

/// How recording a result at this gate can fail. The
/// distinction is load-bearing for the caller: a `Gate` failure
/// is the recording machinery (no session, a full log) and
/// leaves the execution standing — the pre-verification
/// behaviour — while a `Verification` failure is a verdict on
/// the content, and the caller must withhold the content and
/// refuse with the typed failure instead.
#[derive(Debug)]
pub enum RecordError {
    /// The result's content failed the contract's declared
    /// verification; withhold the content.
    Verification(VerificationFailure),
    /// The recording machinery failed.
    Gate(String),
}

/// The trajectory gate: one phlowgard [`Policy`] and the live
/// per-session trajectories evaluated against it.
pub struct TrajectoryGate {
    policy: Arc<Policy>,
    sessions: HashMap<SessionKey, SessionState>,
    /// Gate-triple recording (typed-plans corpus growth). `None`
    /// = off: dispatch is byte-identical to before. When set,
    /// every proposal and its resolution is appended to the
    /// recorder; recording never changes a verdict.
    recorder: Option<Arc<TripleRecorder>>,
    /// The run id recorded lines carry.
    run_id: String,
}

impl TrajectoryGate {
    /// A gate over an already-loaded policy.
    pub fn new(policy: Policy) -> TrajectoryGate {
        TrajectoryGate {
            policy: Arc::new(policy),
            sessions: HashMap::new(),
            recorder: None,
            run_id: "mcp".to_string(),
        }
    }

    /// Install gate-triple recording under `run_id`
    /// (operator-side act; see the field docs).
    pub fn set_recorder(&mut self, recorder: Arc<TripleRecorder>, run_id: String) {
        self.recorder = Some(recorder);
        self.run_id = run_id;
    }

    /// Load a gate from policy TOML text, validating that the
    /// policy declares a contract for every tool in the MCP
    /// catalog. A malformed policy or a coverage gap is an
    /// error: `decide()` fails closed on an undeclared tool,
    /// so a gap would refuse that tool at dispatch — the
    /// operator hears about it here, at load, instead.
    pub fn from_toml(text: &str) -> Result<TrajectoryGate, String> {
        let policy = Policy::from_toml(text).map_err(|err| err.to_string())?;
        let inventory: Vec<String> = tool_specs()
            .iter()
            .map(|spec| spec.name.to_string())
            .collect();
        let uncovered = policy.validate_coverage(&inventory);
        if !uncovered.is_empty() {
            return Err(format!(
                "policy declares no contract for: {}",
                uncovered.join(", ")
            ));
        }
        Ok(TrajectoryGate::new(policy))
    }

    /// The policy every session trajectory is evaluated under.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// How many session trajectories are live.
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    fn session(&mut self, key: &SessionKey) -> Result<&mut SessionState, String> {
        if !self.sessions.contains_key(key) {
            if self.sessions.len() >= TRAJECTORIES_MAX {
                return Err(format!(
                    "phlowgard: session trajectory bound reached ({TRAJECTORIES_MAX}); \
                     refusing a new session trajectory"
                ));
            }
            self.sessions.insert(
                key.clone(),
                SessionState {
                    trajectory: Trajectory::new(Arc::clone(&self.policy)),
                    corpus: SessionCorpus::default(),
                    step: None,
                },
            );
        }
        Ok(self.sessions.get_mut(key).expect("session just inserted"))
    }

    /// Propose one call to the session's trajectory. The
    /// trajectory records the proposal and the verdict itself;
    /// on `Allow` the caller executes the call and then reports
    /// the outcome through [`TrajectoryGate::record_result`].
    /// An error is a gate failure (a full log) and fails closed.
    ///
    /// The provenance step runs on every proposal (see the
    /// module docs): the map is recorded in the trajectory, and
    /// a provenance hold is returned as an error the caller
    /// refuses with — an `Allow` decision accompanied by an
    /// error must not be dispatched.
    pub fn propose(
        &mut self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<Decision, String> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        let action = ProposedAction::ToolCall {
            tool: tool.to_string(),
            args: args.clone(),
        };
        let policy = Arc::clone(&self.policy);
        let recorder = self.recorder.clone();
        let session = self.session(&key)?;
        let pre = recorder
            .as_ref()
            .map(|_| state_summary(&session.trajectory, &policy));
        let decision = session
            .trajectory
            .propose(&action)
            .map_err(|err| format!("phlowgard: {err}"))?;
        provenance_step(
            &policy,
            &mut session.trajectory,
            &session.corpus,
            tool,
            args,
            &decision,
        )?;
        if let (Some(recorder), Some(pre)) = (recorder, pre) {
            let seq = recorder.record_proposal(
                "mcp",
                &self.run_id,
                &session_id(&key),
                pre,
                &action,
                &decision,
            );
            if let (Decision::Block(_), Some(seq)) = (&decision, seq) {
                recorder.record_execution(
                    "mcp",
                    &self.run_id,
                    &session_id(&key),
                    seq,
                    ExecOutcome::Blocked,
                );
            }
        }
        Ok(decision)
    }

    /// Declare a genuine user turn in the session's corpus.
    /// The producer is a co-deployed runtime that sees the
    /// turn; the MCP transport itself never carries one.
    pub fn note_user_turn(
        &mut self,
        caller: &str,
        task: Option<&str>,
        text: &str,
    ) -> Result<(), String> {
        self.note_content(caller, task, SourceKind::UserTurn, "user", text)
    }

    /// Declare session content under a runtime-assigned source:
    /// provenance attribution follows this declaration, never
    /// the content's own claims.
    pub fn note_content(
        &mut self,
        caller: &str,
        task: Option<&str>,
        kind: SourceKind,
        source: &str,
        text: &str,
    ) -> Result<(), String> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        self.session(&key)?.corpus.note(CorpusEntry {
            kind,
            source: source.to_string(),
            text: text.to_string(),
        })
    }

    /// Note the workflow step the session is now in. The host
    /// notes the step — at the runtime seam, the dispatching
    /// role — before proposing that step's calls. On a change,
    /// the previous step is ended and the new one started on
    /// the session trajectory, in the revoke-before-activate
    /// order the fold enforces; an unchanged step records
    /// nothing. When the policy declares no step table this is
    /// a no-op, so step-less sessions' logs are exactly what
    /// they were before step scopes existed.
    ///
    /// An error is a gate failure and fails closed: an
    /// undeclared step name under a step-table policy, or a
    /// full log.
    pub fn note_step(
        &mut self,
        caller: &str,
        task: Option<&str>,
        step: &str,
    ) -> Result<(), String> {
        if !self.policy.has_steps() {
            return Ok(());
        }
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        let session = self.session(&key)?;
        if session.step.as_deref() == Some(step) {
            return Ok(());
        }
        if let Some(previous) = session.step.take() {
            session
                .trajectory
                .record_step_ended(&previous)
                .map_err(|err| format!("phlowgard: {err}"))?;
        }
        session
            .trajectory
            .record_step_started(step)
            .map_err(|err| format!("phlowgard: {err}"))?;
        session.step = Some(step.to_string());
        Ok(())
    }

    /// The session trajectory's recorded events, when a session
    /// exists for the key (inspection and tests; the log is the
    /// audit surface, provenance records included).
    pub fn session_events(&self, caller: &str, task: Option<&str>) -> Option<&[Event]> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        self.sessions
            .get(&key)
            .map(|state| state.trajectory.events())
    }

    /// The receipt inputs hash for the call `propose` is about
    /// to decide: the caller-bound commitment to (policy, log,
    /// action) the decision-receipt extension carries. Computed
    /// *before* the proposal is recorded — the proposal and
    /// verdict events are the decision's outputs, not its
    /// inputs. Looking the session up creates it, exactly as
    /// `propose` would.
    pub fn decision_inputs_digest(
        &mut self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<String, String> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        let action = ProposedAction::ToolCall {
            tool: tool.to_string(),
            args: args.clone(),
        };
        let digest = self
            .session(&key)?
            .trajectory
            .decision_inputs_digest(&action);
        Ok(crate::receipt::inputs_hash(&digest, caller))
    }

    /// Record a successfully executed call's result — the
    /// contract's delta and effects enter the trajectory's
    /// label, exactly as the runtime records them. Failed
    /// executions are never recorded (the runtime's rule: a
    /// dispatch result carrying an error records nothing).
    pub fn record_result(
        &mut self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        digest: &str,
    ) -> Result<(), String> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        let Some(session) = self.sessions.get_mut(&key) else {
            return Err("phlowgard: no session trajectory for a completed call".to_string());
        };
        session
            .trajectory
            .record_tool_result(tool, digest)
            .map_err(|err| format!("phlowgard: {err}"))?;
        if let Some(recorder) = &self.recorder {
            recorder.record_execution_last(
                "mcp",
                &self.run_id,
                &session_id(&key),
                ExecOutcome::Recorded,
            );
        }
        Ok(())
    }

    /// Record an allowed call whose execution failed. The gate
    /// itself only ever sees successes (through
    /// [`TrajectoryGate::record_result`]); the dispatch point
    /// reports the failures so the corpus carries the
    /// allowed-but-failed label `decide()` cannot produce.
    pub fn record_execution_failed(&self, caller: &str, task: Option<&str>) {
        if let Some(recorder) = &self.recorder {
            let key = SessionKey {
                caller: caller.to_string(),
                task: task.map(str::to_string),
            };
            recorder.record_execution_last(
                "mcp",
                &self.run_id,
                &session_id(&key),
                ExecOutcome::Failed,
            );
        }
    }

    /// Emit a `session_end` line for every live session (the
    /// server's close path). Completion is `None`: a connection
    /// ending is not a task verdict, and the corpus does not
    /// fabricate one.
    pub fn end_all_sessions(&self) {
        let Some(recorder) = &self.recorder else {
            return;
        };
        for (key, session) in &self.sessions {
            let state = state_summary(&session.trajectory, &self.policy);
            recorder.record_session_end(
                "mcp",
                &self.run_id,
                &session_id(key),
                "ended",
                None,
                state,
            );
        }
    }

    /// Record a successful result *and* declare its content in
    /// the session corpus as a tool output from `tool` — the
    /// declaration later calls' provenance maps are computed
    /// against. A result too large for the corpus bounds is
    /// still recorded as executed (the execution is a fact; the
    /// corpus declaration is bookkeeping) but is not noted, so
    /// values sourced from it classify unattributed rather than
    /// response-supplied — the conservative direction.
    ///
    /// The recording itself is verified (see the module docs):
    /// the contract's declared result verifiers run over
    /// `output` first, and a failure is a
    /// [`RecordError::Verification`] — the result is recorded
    /// as rejected, and the content is neither released nor
    /// declared in the corpus. A machinery failure is a
    /// [`RecordError::Gate`].
    pub fn record_result_with_output(
        &mut self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        digest: &str,
        output: &Value,
    ) -> Result<(), RecordError> {
        let key = SessionKey {
            caller: caller.to_string(),
            task: task.map(str::to_string),
        };
        let Some(session) = self.sessions.get_mut(&key) else {
            return Err(RecordError::Gate(
                "phlowgard: no session trajectory for a completed call".to_string(),
            ));
        };
        match session
            .trajectory
            .record_tool_result_with_content(tool, digest, output)
        {
            Ok(_) => {}
            Err(VerifiedRecordError::Failed(failure)) => {
                if let Some(recorder) = &self.recorder {
                    recorder.record_execution_last(
                        "mcp",
                        &self.run_id,
                        &session_id(&key),
                        ExecOutcome::Rejected,
                    );
                }
                return Err(RecordError::Verification(failure));
            }
            Err(VerifiedRecordError::Flow(error)) => {
                return Err(RecordError::Gate(format!("phlowgard: {error}")));
            }
        }
        if let Some(recorder) = &self.recorder {
            recorder.record_execution_last(
                "mcp",
                &self.run_id,
                &session_id(&key),
                ExecOutcome::Recorded,
            );
        }
        if let Some(session) = self.sessions.get_mut(&key) {
            // Best-effort by the contract above: the note's
            // refusal (bounds) is the designed outcome for an
            // oversized result, not an error in the recording.
            let _ = session.corpus.note(CorpusEntry {
                kind: SourceKind::ToolOutput,
                source: tool.to_string(),
                text: render_output(output),
            });
        }
        Ok(())
    }
}

/// The refusal message for a result-verification failure, in
/// the gate's plain words beside [`block_message`]: the tool,
/// the check that failed, what it expected, what it received.
/// The withheld content is never part of the message.
pub fn verification_message(failure: &VerificationFailure) -> String {
    format!(
        "phlowgard: result verification failed for tool {}: {} check expected {}, \
         received {}; the unverified result was withheld",
        failure.tool, failure.check, failure.expected, failure.received
    )
}

/// The refusal message for a `decide()` block: every failing
/// check, in the gate's check order, in plain words.
pub fn block_message(info: &BlockInfo) -> String {
    let reasons: Vec<String> = info.reasons.iter().map(reason_text).collect();
    format!("phlowgard: {}", reasons.join("; "))
}

fn reason_text(reason: &BlockReason) -> String {
    match reason {
        BlockReason::NoContract { tool } => {
            format!("no policy contract for tool {tool}")
        }
        BlockReason::NoDestination { destination } => {
            format!("destination {destination} is not declared in policy")
        }
        BlockReason::AudienceMissing { readers } => {
            format!(
                "the session label's audience does not cover: {}",
                readers.join(", ")
            )
        }
        BlockReason::AudienceUnresolvable { placeholder } => {
            format!("argument ${placeholder} cannot be resolved to a reader")
        }
        BlockReason::TrustTooLow { have, need } => {
            format!("the session label's trust is {have}, the call requires {need}")
        }
        BlockReason::EffectsMissing { effects } => {
            format!("the session has not recorded: {}", effects.join(", "))
        }
        BlockReason::EffectsExcluded { effects } => {
            format!("the session has already recorded: {}", effects.join(", "))
        }
        BlockReason::AttentionRequired { marks } => {
            format!("attention required: {}", marks.join(", "))
        }
        BlockReason::NoActiveStep { tool } => {
            format!("no workflow step is active; tool {tool} cannot run outside a step")
        }
        BlockReason::StepScopeDenied { step, tool } => {
            format!("tool {tool} is outside the active step {step}'s scope")
        }
        BlockReason::CapabilityDenied { missing } => {
            format!(
                "the carried label does not hold the required capabilities: {}",
                missing.join(", ")
            )
        }
        BlockReason::TaintFloorExceeded {
            have,
            ceiling,
            effect_class,
        } => {
            format!(
                "the deriving lineage's taint floor is {have}, reaching the {ceiling} ceiling for {effect_class} actions"
            )
        }
        BlockReason::PolicyMismatch { detail } => detail.clone(),
    }
}
