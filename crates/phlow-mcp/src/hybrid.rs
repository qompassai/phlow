//! The hybrid trajectory gate (SemFW hybrid commission,
//! 2026-12-06): option A's MCP-local trajectory, seeded from a
//! read-only runtime snapshot (stage H1), over a store that can
//! be shared in-process when the runtime and the MCP face are
//! co-deployed (stage H2, building towards full B).
//!
//! # Stage H1 — snapshot seeding
//!
//! At bind time the operator (never the gated client) may bind a
//! [`TrajectorySnapshot`] exported read-only from the runtime's
//! trajectory for the bound run. The snapshot is verified in the
//! gate crate (version, policy fingerprint, content hash, full
//! re-fold) and imported verbatim as the session trajectory's
//! log prefix. Because labels only narrow under join, every
//! later local event can only narrow further: `decide()` over
//! the seeded trajectory is at least as strict as the runtime's
//! own view at export time. Freshness is logical and fail-closed:
//!
//! - the snapshot's `run_id` must equal the session's task
//!   binding when a passport binding exists;
//! - a snapshot whose event count is not strictly newer than the
//!   newest snapshot already consumed for the key is refused
//!   (stale / replayed snapshots cannot roll history back);
//! - if a session already holds a log, a new snapshot is accepted
//!   only when the current log is an exact prefix of it (a
//!   refresh); any other mid-session reseed is refused.
//!
//! With no snapshot bound, behaviour is exactly option A. With
//! no gate configured at all, dispatch never touches this module
//! (byte-identical pre-gate behaviour, as in A).
//!
//! # Stage H2 — the co-located shared store
//!
//! [`HybridGate`] is a cheap clone over one
//! `Arc<Mutex<StoreInner>>`. Co-deployed faces each hold a clone:
//! the runtime-side handle and the MCP-side server propose into
//! the *same* trajectories, so activity on either face is visible
//! to `decide()` on the other — the split-brain seam of pure A,
//! closed without a daemon, a socket, or any IPC. There is no
//! standalone trajectory service in this design; split
//! deployments keep stage H1 snapshots.
//!
//! The mutex is the only lock, and it is held only for the fold:
//! `propose` (evaluate-and-append, atomic under the lock) and
//! `record_result` take it; tool execution happens between them,
//! outside the lock, exactly as in A. Serialization is therefore
//! bounded by one `decide()` fold per call, never by a tool run.
//!
//! # Availability
//!
//! Run-less traffic is never blocked by hybrid machinery: a
//! session with no bound run and no snapshot is a plain A
//! session, and a missing/stale snapshot is an operator error at
//! bind time, not a dispatch-time refusal of unrelated calls.
//!
//! Provenance (SRGuard Tranche 1, Piece B) runs here exactly as
//! in option A — the same step, over a per-session corpus kept
//! beside the trajectories (see [`crate::trajectory`]). A
//! snapshot seeds a trajectory but carries no content, so a
//! seeded session's corpus starts empty: values sourced from
//! pre-seed tool outputs classify unattributed until the
//! runtime re-declares them, never silently response-supplied.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use phlow_phlowgard::provenance::{CorpusEntry, SourceKind};
use phlow_phlowgard::triple_record::{ExecOutcome, TripleRecorder};
use phlow_phlowgard::verify::VerifiedRecordError;
use phlow_phlowgard::{
    Decision, Policy, ProposedAction, Trajectory, TrajectorySnapshot, seeded_trajectory,
    verify_snapshot,
};
use serde_json::Value;

use crate::protocol::tool_specs;
use crate::trajectory::{
    RecordError, SessionCorpus, TRAJECTORIES_MAX, provenance_step, render_output,
};

/// Session key. The hybrid's one deliberate difference from
/// option A: when a run/task binding exists, the trajectory is
/// keyed by the *binding*, not by (caller, task) — that is what
/// lets the runtime face and the MCP face of one run share a
/// single trajectory of record. Run-less traffic (no binding)
/// keeps A's keying exactly: one trajectory per caller.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SessionKey {
    binding: String,
}

fn key_for(caller: &str, task: Option<&str>) -> SessionKey {
    match task {
        Some(task_id) => SessionKey {
            binding: format!("run:{task_id}"),
        },
        None => SessionKey {
            binding: format!("caller:{caller}"),
        },
    }
}

struct StoreInner {
    policy: Arc<Policy>,
    /// Gate-triple recording (typed-plans corpus growth), held
    /// in the store so every clone of the gate records to the
    /// same file. `None` = off; recording never changes a
    /// verdict.
    recorder: Option<Arc<TripleRecorder>>,
    /// The run id recorded lines carry.
    run_id: String,
    sessions: HashMap<SessionKey, Trajectory>,
    /// Newest snapshot event count consumed per key (staleness).
    seeded_through: HashMap<SessionKey, u64>,
    /// Per-session declared corpora for the provenance step,
    /// keyed exactly as `sessions`.
    corpora: HashMap<SessionKey, SessionCorpus>,
}

/// The hybrid gate: snapshot seeding (H1) over a shareable
/// in-process store (H2). Clone to share between co-deployed
/// faces; each clone sees the same trajectories.
#[derive(Clone)]
pub struct HybridGate {
    inner: Arc<Mutex<StoreInner>>,
}

impl HybridGate {
    /// A gate over an already-loaded policy, with no sessions.
    pub fn new(policy: Policy) -> HybridGate {
        HybridGate {
            inner: Arc::new(Mutex::new(StoreInner {
                policy: Arc::new(policy),
                recorder: None,
                run_id: "mcp".to_string(),
                sessions: HashMap::new(),
                seeded_through: HashMap::new(),
                corpora: HashMap::new(),
            })),
        }
    }

    /// Install gate-triple recording under `run_id`
    /// (operator-side act; see the store field docs).
    pub fn set_recorder(&self, recorder: Arc<TripleRecorder>, run_id: String) {
        let mut inner = self.lock();
        inner.recorder = Some(recorder);
        inner.run_id = run_id;
    }

    /// Load from policy TOML with the same coverage validation
    /// as option A's gate.
    pub fn from_toml(text: &str) -> Result<HybridGate, String> {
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
        Ok(HybridGate::new(policy))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        self.inner.lock().expect("hybrid store lock poisoned")
    }

    /// How many session trajectories are live (all faces).
    pub fn session_count(&self) -> usize {
        self.lock().sessions.len()
    }

    /// Bind a runtime snapshot to a session key (stage H1).
    /// Operator-side act, at bind time. Fail-closed on every
    /// mismatch; see the module docs for the exact rules.
    pub fn bind_snapshot(
        &self,
        caller: &str,
        task: Option<&str>,
        snapshot: &TrajectorySnapshot,
    ) -> Result<(), String> {
        if let Some(task_id) = task
            && snapshot.run_id != task_id
        {
            return Err(format!(
                "phlowgard: snapshot run {} does not match the session task binding {task_id}",
                snapshot.run_id
            ));
        }
        let key = key_for(caller, task.or(Some(snapshot.run_id.as_str())));
        let mut inner = self.lock();
        verify_snapshot(snapshot, &inner.policy)
            .map_err(|err| format!("phlowgard: snapshot refused: {err}"))?;
        if let Some(&through) = inner.seeded_through.get(&key)
            && snapshot.event_count <= through
        {
            return Err(format!(
                "phlowgard: snapshot for run {} is stale ({} events, already seeded through {through})",
                snapshot.run_id, snapshot.event_count
            ));
        }
        let seeded = seeded_trajectory(Arc::clone(&inner.policy), snapshot)
            .map_err(|err| format!("phlowgard: snapshot refused: {err}"))?;
        if let Some(existing) = inner.sessions.get(&key) {
            let current = existing.events();
            let incoming = seeded.events();
            let is_prefix = current.len() <= incoming.len()
                && current.iter().zip(incoming.iter()).all(|(a, b)| a == b);
            if !is_prefix {
                return Err(
                    "phlowgard: snapshot refused: the session already holds a divergent log"
                        .to_string(),
                );
            }
        } else if inner.sessions.len() >= TRAJECTORIES_MAX {
            return Err(format!(
                "phlowgard: session trajectory bound reached ({TRAJECTORIES_MAX})"
            ));
        }
        inner
            .seeded_through
            .insert(key.clone(), snapshot.event_count);
        inner.sessions.insert(key, seeded);
        Ok(())
    }

    fn session<'a>(
        inner: &'a mut StoreInner,
        key: &SessionKey,
    ) -> Result<&'a mut Trajectory, String> {
        if !inner.sessions.contains_key(key) {
            if inner.sessions.len() >= TRAJECTORIES_MAX {
                return Err(format!(
                    "phlowgard: session trajectory bound reached ({TRAJECTORIES_MAX}); \
                     refusing a new session trajectory"
                ));
            }
            inner
                .sessions
                .insert(key.clone(), Trajectory::new(Arc::clone(&inner.policy)));
        }
        Ok(inner.sessions.get_mut(key).expect("session just inserted"))
    }

    /// Propose one call: the atomic evaluate-and-append. The
    /// lock is held for exactly this fold and released before
    /// the caller executes anything.
    pub fn propose(
        &self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<Decision, String> {
        let key = key_for(caller, task);
        let action = ProposedAction::ToolCall {
            tool: tool.to_string(),
            args: args.clone(),
        };
        let mut guard = self.lock();
        let policy = Arc::clone(&guard.policy);
        let pre = if guard.recorder.is_some() {
            match Self::session(&mut guard, &key) {
                Ok(trajectory) => Some(crate::trajectory::state_summary(trajectory, &policy)),
                Err(_) => Some(serde_json::json!({"unavailable": true})),
            }
        } else {
            None
        };
        let decision = Self::session(&mut guard, &key)?
            .propose(&action)
            .map_err(|err| format!("phlowgard: {err}"))?;
        // Split borrows over the guard's target: the session's
        // trajectory and its corpus are disjoint fields of
        // StoreInner. (A tuple of `&mut guard.field` borrows
        // would borrow the guard itself twice, via DerefMut.)
        let inner: &mut StoreInner = &mut guard;
        let trajectory = inner
            .sessions
            .get_mut(&key)
            .expect("session just proposed into existence");
        let corpus = inner.corpora.entry(key.clone()).or_default();
        provenance_step(&policy, trajectory, corpus, tool, args, &decision)?;
        if let (Some(recorder), Some(pre)) = (&guard.recorder, pre) {
            let seq = recorder.record_proposal(
                "mcp",
                &guard.run_id,
                &key.binding,
                pre,
                &action,
                &decision,
            );
            if let (Decision::Block(_), Some(seq)) = (&decision, seq) {
                recorder.record_execution(
                    "mcp",
                    &guard.run_id,
                    &key.binding,
                    seq,
                    ExecOutcome::Blocked,
                );
            }
        }
        Ok(decision)
    }

    /// Declare a genuine user turn in the session's corpus
    /// (the runtime face's producer; see
    /// [`crate::trajectory::TrajectoryGate::note_user_turn`]).
    pub fn note_user_turn(
        &self,
        caller: &str,
        task: Option<&str>,
        text: &str,
    ) -> Result<(), String> {
        self.note_content(caller, task, SourceKind::UserTurn, "user", text)
    }

    /// Declare session content under a runtime-assigned source.
    pub fn note_content(
        &self,
        caller: &str,
        task: Option<&str>,
        kind: SourceKind,
        source: &str,
        text: &str,
    ) -> Result<(), String> {
        let key = key_for(caller, task);
        let mut inner = self.lock();
        inner.corpora.entry(key).or_default().note(CorpusEntry {
            kind,
            source: source.to_string(),
            text: text.to_string(),
        })
    }

    /// The receipt inputs hash for the call `propose` is about
    /// to decide, under the same discipline as the trajectory
    /// gate's: computed before the proposal is recorded, bound
    /// to the caller. Looking the session up creates it,
    /// exactly as `propose` would.
    pub fn decision_inputs_digest(
        &self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<String, String> {
        let key = key_for(caller, task);
        let action = ProposedAction::ToolCall {
            tool: tool.to_string(),
            args: args.clone(),
        };
        let mut inner = self.lock();
        let digest = Self::session(&mut inner, &key)?.decision_inputs_digest(&action);
        Ok(crate::receipt::inputs_hash(&digest, caller))
    }

    /// The policy every session trajectory is evaluated under.
    pub fn policy(&self) -> Arc<Policy> {
        let inner = self.lock();
        Arc::clone(&inner.policy)
    }

    /// Record a successful execution's result (success-only,
    /// the runtime's rule, as in A).
    pub fn record_result(
        &self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        digest: &str,
    ) -> Result<(), String> {
        let key = key_for(caller, task);
        let mut inner = self.lock();
        let Some(session) = inner.sessions.get_mut(&key) else {
            return Err("phlowgard: no session trajectory for a completed call".to_string());
        };
        session
            .record_tool_result(tool, digest)
            .map_err(|err| format!("phlowgard: {err}"))?;
        if let Some(recorder) = &inner.recorder {
            recorder.record_execution_last(
                "mcp",
                &inner.run_id,
                &key.binding,
                ExecOutcome::Recorded,
            );
        }
        Ok(())
    }

    /// Record an allowed call whose execution failed (reported
    /// by the dispatch point; see the trajectory gate's twin).
    pub fn record_execution_failed(&self, caller: &str, task: Option<&str>) {
        let inner = self.lock();
        if let Some(recorder) = &inner.recorder {
            let key = key_for(caller, task);
            recorder.record_execution_last("mcp", &inner.run_id, &key.binding, ExecOutcome::Failed);
        }
    }

    /// Emit a `session_end` line for every live session (the
    /// server's close path). Completion is `None`, as at the
    /// trajectory gate.
    pub fn end_all_sessions(&self) {
        let inner = self.lock();
        let Some(recorder) = &inner.recorder else {
            return;
        };
        for (key, trajectory) in &inner.sessions {
            let state = crate::trajectory::state_summary(trajectory, &inner.policy);
            recorder.record_session_end("mcp", &inner.run_id, &key.binding, "ended", None, state);
        }
    }

    /// Record a successful result *and* declare its content
    /// in the session corpus as a tool output from `tool`
    /// (option A's contract, shared: see
    /// [`crate::trajectory::TrajectoryGate::record_result_with_output`]).
    pub fn record_result_with_output(
        &self,
        caller: &str,
        task: Option<&str>,
        tool: &str,
        digest: &str,
        output: &Value,
    ) -> Result<(), RecordError> {
        let key = key_for(caller, task);
        {
            let mut inner = self.lock();
            let Some(session) = inner.sessions.get_mut(&key) else {
                return Err(RecordError::Gate(
                    "phlowgard: no session trajectory for a completed call".to_string(),
                ));
            };
            match session.record_tool_result_with_content(tool, digest, output) {
                Ok(_) => {}
                Err(VerifiedRecordError::Failed(failure)) => {
                    if let Some(recorder) = &inner.recorder {
                        recorder.record_execution_last(
                            "mcp",
                            &inner.run_id,
                            &key.binding,
                            ExecOutcome::Rejected,
                        );
                    }
                    return Err(RecordError::Verification(failure));
                }
                Err(VerifiedRecordError::Flow(error)) => {
                    return Err(RecordError::Gate(format!("phlowgard: {error}")));
                }
            }
            if let Some(recorder) = &inner.recorder {
                recorder.record_execution_last(
                    "mcp",
                    &inner.run_id,
                    &key.binding,
                    ExecOutcome::Recorded,
                );
            }
        }
        let mut inner = self.lock();
        if let Some(corpus) = inner.corpora.get_mut(&key) {
            // Best-effort bookkeeping, as in option A: an
            // oversized result is recorded as executed but not
            // noted.
            let _ = corpus.note(CorpusEntry {
                kind: SourceKind::ToolOutput,
                source: tool.to_string(),
                text: render_output(output),
            });
        }
        Ok(())
    }

    /// The runtime-side handle for a co-deployed runtime: the
    /// same propose/record pair, under the runtime's own caller
    /// identity for the run. This is the whole of stage H2's
    /// runtime surface — the runtime proposes into the shared
    /// store instead of a private trajectory, and the MCP face
    /// decides over the joint log.
    pub fn runtime_propose(
        &self,
        run_caller: &str,
        task: Option<&str>,
        tool: &str,
        args: &Value,
    ) -> Result<Decision, String> {
        self.propose(run_caller, task, tool, args)
    }

    /// Record a runtime-side result into the shared store.
    pub fn runtime_record_result(
        &self,
        run_caller: &str,
        task: Option<&str>,
        tool: &str,
        digest: &str,
    ) -> Result<(), String> {
        self.record_result(run_caller, task, tool, digest)
    }
}
