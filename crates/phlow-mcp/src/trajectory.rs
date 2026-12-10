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
//! own session log (a `flow_run`'s internal trajectory is the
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

use std::collections::HashMap;
use std::sync::Arc;

use phlow_phlowgard::gate::{BlockInfo, BlockReason};
use phlow_phlowgard::{Decision, Policy, ProposedAction, Trajectory};
use serde_json::Value;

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

/// The trajectory gate: one phlowgard [`Policy`] and the live
/// per-session trajectories evaluated against it.
pub struct TrajectoryGate {
    policy: Arc<Policy>,
    sessions: HashMap<SessionKey, Trajectory>,
}

impl TrajectoryGate {
    /// A gate over an already-loaded policy.
    pub fn new(policy: Policy) -> TrajectoryGate {
        TrajectoryGate {
            policy: Arc::new(policy),
            sessions: HashMap::new(),
        }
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

    fn session(&mut self, key: &SessionKey) -> Result<&mut Trajectory, String> {
        if !self.sessions.contains_key(key) {
            if self.sessions.len() >= TRAJECTORIES_MAX {
                return Err(format!(
                    "phlowgard: session trajectory bound reached ({TRAJECTORIES_MAX}); \
                     refusing a new session trajectory"
                ));
            }
            self.sessions
                .insert(key.clone(), Trajectory::new(Arc::clone(&self.policy)));
        }
        Ok(self.sessions.get_mut(key).expect("session just inserted"))
    }

    /// Propose one call to the session's trajectory. The
    /// trajectory records the proposal and the verdict itself;
    /// on `Allow` the caller executes the call and then reports
    /// the outcome through [`TrajectoryGate::record_result`].
    /// An error is a gate failure (a full log) and fails closed.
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
        self.session(&key)?
            .propose(&action)
            .map_err(|err| format!("phlowgard: {err}"))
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
        let digest = self.session(&key)?.decision_inputs_digest(&action);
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
            .record_tool_result(tool, digest)
            .map_err(|err| format!("phlowgard: {err}"))
    }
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
        BlockReason::PolicyMismatch { detail } => detail.clone(),
    }
}
