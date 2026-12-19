//! The tool-dispatch core: what a `tools/call` *does*.
//!
//! [`McpServer`] owns the agent runtime (behind [`McpRuntime`])
//! and the joint-attention board shared with the runtime's
//! dispatch gate. It is era-free: framing and era admission live
//! in [`crate::guard`], the rmcp SDK surface in [`crate::handler`].
//! What remains here is the dispatch semantics the hand-rolled
//! server's modern path implemented, preserved exactly:
//!
//! - arguments are validated against the catalog's strict
//!   schemas; failures are protocol refusals (`-32602`), never
//!   tool results
//! - runtime failures are tool results (`isError` with
//!   `{status: "error", error}`), never protocol errors
//! - the attention tools are served from the board, fail-closed:
//!   no caller identity, no focus, a stale or spoofed publish, or
//!   a cross-frame comparison is a tool error, never a fabricated
//!   success
//!
//! The agent runtime sits behind [`McpRuntime`]. Phase 3 ships the
//! synchronous trait; Phase 4 provides the async runtime and
//! reuses this dispatch unchanged.

use crate::error::RuntimeError;
use crate::hybrid::HybridGate;
use crate::passport::PassportGate;
use crate::protocol::{self, INTERNAL_ERROR, INVALID_PARAMS};
use crate::receipt::ReceiptIssuer;
use crate::schema::validate_arguments;
use crate::trajectory::{self, TrajectoryGate};
use crate::lease::LeaseExport;
use phlow_attention::{Focus, FocusBoard};
use phlow_phlowgard::Decision;
use phlow_phlowgard::triple_record::TripleRecorder;
use serde_json::{Map, Value};
use std::sync::{Arc, Mutex};

/// The agent runtime behind the MCP server.
///
/// # stdout contract
///
/// Implementations must never write to stdout: the MCP transport
/// owns it and a single stray byte corrupts the client's frame
/// stream. Diagnostics go to stderr or a log. (`flow/mcp.py`
/// enforces this by redirecting the runtime's stdout to stderr
/// around every tool call.)
pub trait McpRuntime {
    /// Execute the bounded planner/coder/reviewer pipeline for `task`.
    fn run(&mut self, task: &str) -> Result<Value, RuntimeError>;
    /// Report workspace status.
    fn status(&mut self) -> Result<Value, RuntimeError>;
    /// Run one approved check by name, or all checks when `name` is `None`.
    fn check(&mut self, name: Option<&str>) -> Result<Value, RuntimeError>;
    /// Release runtime resources. Called exactly once when the serve
    /// loop ends, mirroring the `finally: self.runtime.close()` in
    /// `serve`.
    fn close(&mut self);
}

/// The outcome of one dispatched `tools/call`.
#[derive(Debug, Clone, PartialEq)]
pub enum CallOutcome {
    /// The tool executed. `result` is the tool's own payload
    /// object; `is_error` mirrors its `status` field (and is set
    /// for runtime failures, which arrive as
    /// `{status: "error", error}` payloads).
    Result {
        /// The tool payload (goes to `content` text +
        /// `structuredContent`).
        result: Value,
        /// Whether the call is an MCP tool-level error.
        is_error: bool,
    },
    /// A protocol-level refusal: the call never executed. Carries
    /// the JSON-RPC error code and message the hand-rolled
    /// dispatch produced for this case.
    Refusal {
        /// JSON-RPC error code (`-32602` for every current case).
        code: i32,
        /// The refusal message, verbatim from the legacy dispatch.
        message: String,
    },
}

/// Wall-clock seconds since the Unix epoch (0 if the clock is
/// before it): the timestamp source for passport expiry and
/// receipt issuance alike.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

impl CallOutcome {
    fn refusal(code: i32, message: impl Into<String>) -> CallOutcome {
        CallOutcome::Refusal {
            code,
            message: message.into(),
        }
    }
}

/// The MCP server core: tool dispatch over a runtime plus the
/// joint-attention coordination board behind the
/// `phlow_attention_*` tools.
///
/// The board is shareable with the runtime's dispatch gate via
/// [`McpServer::set_attention_board`], so foci published through
/// the tools and the gate's `decide()` re-runs see ONE board
/// (PHLOWGARD-MAPPING B4).
pub struct McpServer<R: McpRuntime> {
    runtime: R,
    /// The joint-attention coordination board. Shareable with the
    /// runtime's dispatch gate via [`McpServer::set_attention_board`].
    board: Arc<Mutex<FocusBoard>>,
    /// The SemFW passport gate (hand-off H1). `None` = no passport
    /// layer configured: dispatch behaves exactly as it did before
    /// the layer existed. When set, every call must be covered by
    /// a verified passport *in addition to* passing the existing
    /// dispatch checks — the passport only ever narrows.
    passport_gate: Option<PassportGate>,
    /// The phlowgard trajectory gate (SemFW follow-on, option A).
    /// `None` = no trajectory layer configured: dispatch behaves
    /// exactly as it did before the layer existed. When set, every
    /// call that passes the layers above it is proposed to
    /// phlowgard's `decide()` over the caller's session
    /// trajectory, and a successful execution records its result
    /// there. See [`crate::trajectory`] for the session keying,
    /// lifecycle, and event mapping.
    trajectory_gate: Option<TrajectoryGate>,
    /// The hybrid gate (SemFW hybrid, stages H1/H2). When set it
    /// supersedes `trajectory_gate`: same dispatch position, but
    /// sessions may be snapshot-seeded and the store may be
    /// shared with a co-deployed runtime. `None` (and no
    /// trajectory gate) = pre-gate behaviour, byte-identical.
    hybrid_gate: Option<HybridGate>,
    /// The decision-receipt signer (the
    /// `ai.qompass/phlowgard-receipt` extension). `None` = the
    /// extension is not offered: `server/discover` does not
    /// advertise it and no receipt is ever issued. When set, a
    /// client that negotiates the extension receives a signed
    /// receipt for every phlowgard `decide()` outcome at this
    /// dispatch; a client that does not negotiate it observes
    /// byte-identical pre-extension behaviour. The signer only
    /// ever *attests* — it cannot allow, block, or alter a call.
    receipt_issuer: Option<ReceiptIssuer>,
    /// Gate-triple recording (typed-plans corpus growth). When
    /// set, it is installed into each trajectory gate as the
    /// gate is configured (so configuration order does not
    /// matter), and the gates record every proposal and its
    /// resolution. `None` = off: dispatch is byte-identical.
    triple: Option<(Arc<TripleRecorder>, String)>,
    /// The bloch lease export (the board as issuer, bloch SPEC
    /// §9.2). `None` = no export configured: `phlow_attention_lease`
    /// refuses, exactly as it did before the export existed. When
    /// set, issuance mints leases for the caller's own identity
    /// into the export file bloch's serve policy reads.
    lease_export: Option<LeaseExport>,
}

impl<R: McpRuntime> McpServer<R> {
    /// Create a server over `runtime`.
    pub fn new(runtime: R) -> McpServer<R> {
        McpServer {
            runtime,
            board: Arc::new(Mutex::new(FocusBoard::new())),
            passport_gate: None,
            trajectory_gate: None,
            hybrid_gate: None,
            receipt_issuer: None,
            triple: None,
            lease_export: None,
        }
    }

    /// Configure the SemFW passport gate. Operator-side act: the
    /// gate's verifying key and ceiling come from operator
    /// configuration, never from the client being gated.
    pub fn set_passport_gate(&mut self, gate: PassportGate) {
        self.passport_gate = Some(gate);
    }

    /// The configured passport gate, if any (the operator surface
    /// reads advisory annotations from it).
    pub fn passport_gate(&self) -> Option<&PassportGate> {
        self.passport_gate.as_ref()
    }

    /// Configure the phlowgard trajectory gate. Operator-side
    /// act: the policy comes from operator configuration, never
    /// from the client being gated.
    pub fn set_trajectory_gate(&mut self, mut gate: TrajectoryGate) {
        if let Some((recorder, run_id)) = &self.triple {
            gate.set_recorder(Arc::clone(recorder), run_id.clone());
        }
        self.trajectory_gate = Some(gate);
    }

    /// Configure the hybrid gate (operator-side act).
    pub fn set_hybrid_gate(&mut self, gate: HybridGate) {
        if let Some((recorder, run_id)) = &self.triple {
            gate.set_recorder(Arc::clone(recorder), run_id.clone());
        }
        self.hybrid_gate = Some(gate);
    }

    /// Install gate-triple recording under `run_id`
    /// (operator-side act). Applies to the gates already
    /// configured and to any configured later.
    pub fn set_triple_recorder(&mut self, recorder: Arc<TripleRecorder>, run_id: String) {
        if let Some(gate) = &mut self.trajectory_gate {
            gate.set_recorder(Arc::clone(&recorder), run_id.clone());
        }
        if let Some(gate) = &self.hybrid_gate {
            gate.set_recorder(Arc::clone(&recorder), run_id.clone());
        }
        self.triple = Some((recorder, run_id));
    }

    /// Configure the decision-receipt signer (operator-side act:
    /// the signing keys come from operator configuration, never
    /// from the client being gated). With a signer configured,
    /// `server/discover` advertises the
    /// `ai.qompass/phlowgard-receipt` extension; receipts are
    /// issued only to clients that negotiate it.
    pub fn set_receipt_issuer(&mut self, issuer: ReceiptIssuer) {
        self.receipt_issuer = Some(issuer);
    }

    /// The configured receipt signer, if any (the handler reads
    /// the advertisement from it).
    pub fn receipt_issuer(&self) -> Option<&ReceiptIssuer> {
        self.receipt_issuer.as_ref()
    }

    /// The configured hybrid gate, if any (a clone of the shared
    /// handle — co-deployed faces hold clones of the same store).
    pub fn hybrid_gate(&self) -> Option<HybridGate> {
        self.hybrid_gate.clone()
    }

    /// Bind a runtime trajectory snapshot to a session (hybrid
    /// stage H1, operator-side act at bind time). Fails closed
    /// on any mismatch; with no hybrid gate configured it is an
    /// error, never a silent no-op.
    pub fn bind_snapshot(
        &mut self,
        caller: &str,
        snapshot: &phlow_phlowgard::TrajectorySnapshot,
    ) -> Result<(), String> {
        let Some(gate) = &self.hybrid_gate else {
            return Err("phlowgard: no hybrid gate configured".to_string());
        };
        // The task binding at bind time is the snapshot's own run;
        // passport-bound sessions re-check the binding at propose
        // time through the shared key (see hybrid module docs).
        gate.bind_snapshot(caller, None, snapshot)
    }

    /// The configured trajectory gate, if any.
    pub fn trajectory_gate(&self) -> Option<&TrajectoryGate> {
        self.trajectory_gate.as_ref()
    }

    /// Configure the bloch lease export. Operator-side act:
    /// the export's paths and roots come from operator
    /// configuration, never from the client being served.
    pub fn set_lease_export(&mut self, export: LeaseExport) {
        self.lease_export = Some(export);
    }

    /// The configured bloch lease export, if any.
    pub fn lease_export(&self) -> Option<&LeaseExport> {
        self.lease_export.as_ref()
    }

    /// Replace the attention board with a shared one, so the
    /// runtime's dispatch gate and the `phlow_attention_*` tools
    /// see the same coordination state.
    pub fn set_attention_board(&mut self, board: Arc<Mutex<FocusBoard>>) {
        self.board = board;
    }

    /// The server's attention board (share it with a dispatch gate).
    pub fn attention_board(&self) -> Arc<Mutex<FocusBoard>> {
        Arc::clone(&self.board)
    }

    /// The live snapshot the MCP Apps board renders at read time:
    /// the runtime's status report (the `phlow_status` payload,
    /// which already carries the configured operator-approved
    /// checks and the last run's report) plus the joint-attention
    /// board's current foci, in sorted agent order.
    ///
    /// The render bound: this never runs a workflow and never
    /// executes an operator check — `phlow_check` stays an explicit
    /// tool call, exactly as a resource read must not spawn work.
    pub fn workflow_board(&mut self) -> Value {
        let status = match self.runtime.status() {
            Ok(value) => value,
            Err(reason) => serde_json::json!({"status": "error", "error": reason.to_string()}),
        };
        let agents = {
            let board = self.board.lock().expect("attention board lock");
            board
                .agent_ids()
                .iter()
                .map(|agent_id| {
                    serde_json::json!({
                        "agent_id": agent_id,
                        "focus": board.get(agent_id).map(|focus| {
                            serde_json::to_value(focus).expect("focus serialization cannot fail")
                        }),
                    })
                })
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "status": status,
            "attention": {"agents": agents},
            "generated_by": "phlow workflow-board (MCP Apps)",
        })
    }

    /// Access the wrapped runtime (for tests).
    pub fn runtime(&self) -> &R {
        &self.runtime
    }

    /// Access the wrapped runtime mutably (for tests).
    pub fn runtime_mut(&mut self) -> &mut R {
        &mut self.runtime
    }

    /// Close the wrapped runtime. The serve path calls this
    /// exactly once when serving ends, on every exit path.
    pub fn close(&mut self) {
        if let Some(gate) = &self.trajectory_gate {
            gate.end_all_sessions();
        }
        if let Some(gate) = &self.hybrid_gate {
            gate.end_all_sessions();
        }
        self.runtime.close();
    }

    /// Dispatch one `tools/call`: schema-validated arguments, then
    /// the tool itself.
    ///
    /// `caller` is the caller's attention identity — the modern
    /// `_meta` clientInfo name, extracted by the handler. `None`
    /// means no identity was established, and identity-bound
    /// attention calls fail closed.
    ///
    /// The strict-params refusal (unknown `tools/call` params
    /// keys) is *not* here: the SDK's typed dispatch drops unknown
    /// keys before any handler runs, so that refusal lives in the
    /// era guard, where the raw frame is still visible (GAP-2).
    pub fn call_tool(&mut self, name: &str, args: &Value, caller: Option<&str>) -> CallOutcome {
        self.call_tool_with_passport(name, args, caller, None, None)
    }

    /// Dispatch one `tools/call` with SemFW passport carriage
    /// (hand-off H1): the token and freshness nonce extracted from
    /// the request `_meta` by the handler. Validation order is the
    /// existing one (catalog, strict schema), then — only when a
    /// passport gate is configured — the passport check, then —
    /// only when a trajectory gate is configured — the phlowgard
    /// `decide()` proposal over the caller's session trajectory,
    /// then execution; a successful execution records its result
    /// in the trajectory. A denial at either gate is a protocol
    /// refusal, like the schema refusals: the call never executes,
    /// and a call refused by an earlier layer is never proposed
    /// to a later one. With neither gate configured this is
    /// exactly [`McpServer::call_tool`].
    pub fn call_tool_with_passport(
        &mut self,
        name: &str,
        args: &Value,
        caller: Option<&str>,
        passport: Option<&str>,
        nonce: Option<&str>,
    ) -> CallOutcome {
        self.call_tool_receipted(name, args, caller, passport, nonce, false)
            .0
    }

    /// [`McpServer::call_tool_with_passport`], plus the
    /// decision-receipt extension's carriage: when
    /// `receipts_negotiated` is set (the client negotiated
    /// `ai.qompass/phlowgard-receipt` on this request) *and* a
    /// receipt signer is configured, the phlowgard `decide()`
    /// outcome this dispatch produces — allow or block — is
    /// returned alongside the outcome as a signed receipt for
    /// the handler to carry in the result `_meta` (or the
    /// refusal's error `data`). In every other case the second
    /// element is `None` and the outcome is exactly what
    /// `call_tool_with_passport` produces: the extension is a
    /// carriage, never a gate, and an unnegotiated call is
    /// byte-identical to the pre-extension dispatch.
    pub fn call_tool_receipted(
        &mut self,
        name: &str,
        args: &Value,
        caller: Option<&str>,
        passport: Option<&str>,
        nonce: Option<&str>,
        receipts_negotiated: bool,
    ) -> (CallOutcome, Option<Value>) {
        // The receipt for this call's decision, once a gate has
        // produced one. Stays `None` for every refusal an earlier
        // layer produces: those calls were never decided by
        // phlowgard, so there is no decision to receipt.
        let mut receipt: Option<Value> = None;
        let Some(spec) = protocol::tool_spec(name) else {
            return (
                CallOutcome::refusal(INVALID_PARAMS, "Unknown Phlow tool"),
                None,
            );
        };
        if let Err(reason) = validate_arguments(args, &spec.input_schema) {
            return (
                CallOutcome::refusal(INVALID_PARAMS, reason.to_string()),
                None,
            );
        }
        let args_obj = match phlow_json::object_map(args) {
            Ok(args_obj) => args_obj,
            Err(_) => {
                return (
                    CallOutcome::refusal(INVALID_PARAMS, "Arguments must be an object"),
                    None,
                );
            }
        };
        // The verified passport's task binding, when a passport
        // gate is configured: it refines the trajectory key.
        let mut task_binding: Option<String> = None;
        if let Some(gate) = &mut self.passport_gate {
            // Wall-clock expiry lives at this transport layer; the
            // gate also counts the passport's step budget (H4).
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0);
            match gate.check_claims(caller, passport, nonce, name, args_obj, now) {
                Ok(claims) => task_binding = Some(claims.task_id),
                Err(reason) => return (CallOutcome::refusal(INVALID_PARAMS, reason), None),
            }
        }
        // The trajectory gate: propose the call to phlowgard's
        // decide() over the session trajectory. `allowed` carries
        // what the result recording needs after execution: the
        // session key parts and the decided digest.
        let mut allowed: Option<(String, Option<String>, String)> = None;
        let mut hybrid_allowed = false;
        if let Some(gate) = &self.hybrid_gate {
            let Some(caller_name) = caller else {
                return (
                    CallOutcome::refusal(
                        INVALID_PARAMS,
                        "phlowgard: caller has no transport identity",
                    ),
                    None,
                );
            };
            // The receipt inputs, committed before the proposal
            // is recorded (the proposal is the decision's output,
            // not its input). Only computed when a receipt will
            // actually be issued: negotiated *and* configured.
            let inputs = if receipts_negotiated && self.receipt_issuer.is_some() {
                gate.decision_inputs_digest(caller_name, task_binding.as_deref(), name, args)
                    .ok()
            } else {
                None
            };
            match gate.propose(caller_name, task_binding.as_deref(), name, args) {
                Ok(decision) => {
                    if let (Some(issuer), Some(inputs_hash)) = (&self.receipt_issuer, &inputs) {
                        receipt = Some(issuer.issue(
                            &decision,
                            "hybrid",
                            gate.policy().fingerprint(),
                            inputs_hash,
                            unix_now(),
                        ));
                    }
                    match decision {
                        Decision::Allow(info) => {
                            allowed =
                                Some((caller_name.to_string(), task_binding.clone(), info.digest));
                            hybrid_allowed = true;
                        }
                        Decision::Block(info) => {
                            return (
                                CallOutcome::refusal(
                                    INVALID_PARAMS,
                                    trajectory::block_message(&info),
                                ),
                                receipt,
                            );
                        }
                    }
                }
                Err(reason) => return (CallOutcome::refusal(INVALID_PARAMS, reason), None),
            }
        } else if let Some(gate) = &mut self.trajectory_gate {
            let Some(caller_name) = caller else {
                return (
                    CallOutcome::refusal(
                        INVALID_PARAMS,
                        "phlowgard: caller has no transport identity",
                    ),
                    None,
                );
            };
            let inputs = if receipts_negotiated && self.receipt_issuer.is_some() {
                gate.decision_inputs_digest(caller_name, task_binding.as_deref(), name, args)
                    .ok()
            } else {
                None
            };
            match gate.propose(caller_name, task_binding.as_deref(), name, args) {
                Ok(decision) => {
                    if let (Some(issuer), Some(inputs_hash)) = (&self.receipt_issuer, &inputs) {
                        receipt = Some(issuer.issue(
                            &decision,
                            "trajectory",
                            gate.policy().fingerprint(),
                            inputs_hash,
                            unix_now(),
                        ));
                    }
                    match decision {
                        Decision::Allow(info) => {
                            allowed =
                                Some((caller_name.to_string(), task_binding.clone(), info.digest));
                        }
                        Decision::Block(info) => {
                            return (
                                CallOutcome::refusal(
                                    INVALID_PARAMS,
                                    trajectory::block_message(&info),
                                ),
                                receipt,
                            );
                        }
                    }
                }
                Err(reason) => return (CallOutcome::refusal(INVALID_PARAMS, reason), None),
            }
        }
        let mut outcome = self.execute_tool(name, args_obj, caller);
        // A successful execution's payload, for the trajectory
        // gates' provenance corpus (SRGuard Tranche 1): the
        // result is declared as a tool output of the tool that
        // produced it, beside the execution record itself.
        let success_result = match &outcome {
            CallOutcome::Result {
                result,
                is_error: false,
            } => Some(result),
            _ => None,
        };
        // Triple recording: an allowed call with no successful
        // result is the allowed-but-failed label. The gates only
        // ever see successes (through `record_result`), so the
        // dispatch point reports the failure.
        if let Some((caller_name, task, _digest)) = &allowed
            && success_result.is_none()
        {
            if hybrid_allowed {
                if let Some(gate) = &self.hybrid_gate {
                    gate.record_execution_failed(caller_name, task.as_deref());
                }
            } else if let Some(gate) = &mut self.trajectory_gate {
                gate.record_execution_failed(caller_name, task.as_deref());
            }
        }
        if let Some((caller_name, task, digest)) = &allowed
            && let Some(result) = success_result
        {
            let recorded = if hybrid_allowed {
                match &self.hybrid_gate {
                    Some(gate) => gate.record_result_with_output(
                        caller_name,
                        task.as_deref(),
                        name,
                        digest,
                        result,
                    ),
                    None => Ok(()),
                }
            } else {
                match &mut self.trajectory_gate {
                    Some(gate) => gate.record_result_with_output(
                        caller_name,
                        task.as_deref(),
                        name,
                        digest,
                        result,
                    ),
                    None => Ok(()),
                }
            };
            match recorded {
                Ok(()) => {}
                Err(trajectory::RecordError::Verification(failure)) => {
                    // The call executed, but its content failed
                    // the contract's declared result
                    // verification: the unverified content is
                    // withheld, and the caller hears the typed
                    // failure in its place. (A recording failure
                    // is a different thing — see the Gate arm.)
                    outcome = CallOutcome::refusal(
                        INVALID_PARAMS,
                        trajectory::verification_message(&failure),
                    );
                }
                Err(trajectory::RecordError::Gate(reason)) => {
                    // The call executed; its result could not be
                    // recorded (the log filled at the boundary).
                    // The trajectory is full, so every later
                    // proposal fails closed — surface the fact on
                    // stderr, where this crate's diagnostics
                    // live, rather than rewriting a completed
                    // call into a refusal after the fact.
                    eprintln!("phlow-mcp: {reason}");
                }
            }
        }
        (outcome, receipt)
    }

    /// Dispatch one `phlow_attention_*` tool against the shared
    /// board. Every handler is fail-closed (see the module docs).
    fn execute_attention(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        caller: Option<&str>,
    ) -> Result<Value, String> {
        let caller =
            caller.ok_or_else(|| "attention tools require an identified client".to_owned())?;
        if name == "phlow_attention_lease" {
            // Issuance: the holder is the caller (identity from
            // the transport, never the payload — the board's
            // anti-spoofing law applied to the export).
            let export = self.lease_export.as_ref().ok_or_else(|| {
                "no bloch lease export configured on this server".to_owned()
            })?;
            let repo = args
                .get("repo")
                .and_then(|value| value.as_str())
                .ok_or_else(|| "repo argument is required".to_owned())?;
            let ttl_seconds = match args.get("ttl_seconds") {
                None => None,
                Some(value) => Some(
                    value
                        .as_i64()
                        .ok_or_else(|| "ttl_seconds must be an integer".to_owned())?,
                ),
            };
            return export.issue(caller, repo, ttl_seconds);
        }
        let mut board = self.board.lock().expect("attention board lock");
        match name {
            "phlow_attention_publish" => {
                let raw = args
                    .get("focus")
                    .ok_or_else(|| "focus argument is required".to_owned())?;
                let focus: Focus = serde_json::from_value(raw.clone())
                    .map_err(|error| format!("invalid focus: {error}"))?;
                board
                    .publish(caller, focus)
                    .map_err(|error| error.to_string())?;
                Ok(serde_json::json!({
                    "status": "ok",
                    "agent_id": caller,
                    "seq": raw.get("seq").cloned().unwrap_or(Value::Null),
                    "snapshot_hash": raw
                        .get("snapshot_hash")
                        .cloned()
                        .unwrap_or(Value::Null),
                }))
            }
            "phlow_attention_focus" => {
                let agent_id = args
                    .get("agent_id")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "agent_id argument is required".to_owned())?;
                let focus = board.get(agent_id).map(|focus| {
                    serde_json::to_value(focus).expect("focus serialization cannot fail")
                });
                Ok(serde_json::json!({"status": "ok", "focus": focus}))
            }
            "phlow_attention_alignment" => {
                let partner_id = args
                    .get("agent_id")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "agent_id argument is required".to_owned())?;
                let score = board
                    .alignment_between(caller, partner_id)
                    .ok_or_else(|| "both agents must publish a focus before alignment".to_owned())?
                    .map_err(|error| error.to_string())?;
                Ok(serde_json::json!({
                    "status": "ok",
                    "alignment": serde_json::to_value(score)
                        .expect("alignment serialization cannot fail"),
                }))
            }
            "phlow_attention_decide" => {
                let partner_id = args
                    .get("agent_id")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "agent_id argument is required".to_owned())?;
                let decision = board.decide_between(caller, partner_id).ok_or_else(|| {
                    "both agents must publish a focus before a decision".to_owned()
                })?;
                Ok(serde_json::json!({
                    "status": "ok",
                    "decision": serde_json::to_value(decision)
                        .expect("decision serialization cannot fail"),
                }))
            }
            _ => Err(format!("unknown attention tool: {name}")),
        }
    }

    /// Dispatch one validated tool call to the runtime (or the
    /// board) and wrap the outcome. `name` is a known tool and
    /// `args` passed schema validation.
    fn execute_tool(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        caller: Option<&str>,
    ) -> CallOutcome {
        if name.starts_with("phlow_attention_") {
            // Attention tools are served from the coordination
            // board, not the runtime.
            return match self.execute_attention(name, args, caller) {
                Ok(result) => CallOutcome::Result {
                    result,
                    is_error: false,
                },
                Err(reason) => {
                    let failed = serde_json::json!({"status": "error", "error": reason});
                    CallOutcome::Result {
                        result: failed,
                        is_error: true,
                    }
                }
            };
        }
        // Defense in depth: the schema already enforces these
        // shapes, but the explicit checks preserve the Python
        // error precedence.
        let outcome = match name {
            "phlow_run" => match args.get("task").and_then(|task| task.as_str()) {
                Some(task) => self.runtime.run(task),
                None => {
                    return CallOutcome::refusal(INVALID_PARAMS, "Task must be a string");
                }
            },
            "phlow_check" => {
                let check_name = args.get("name").and_then(|name| name.as_str());
                if args.get("name").is_some() && check_name.is_none() {
                    return CallOutcome::refusal(INVALID_PARAMS, "Check name must be a string");
                }
                self.runtime.check(check_name)
            }
            "phlow_status" => self.runtime.status(),
            _ => {
                return CallOutcome::refusal(INVALID_PARAMS, "Unknown Phlow tool");
            }
        };
        match outcome {
            Err(reason) => {
                // A runtime failure is a failed tool, not a
                // protocol error: isError with
                // {status: "error", error: text}.
                let failed = serde_json::json!({"status": "error", "error": reason.to_string()});
                CallOutcome::Result {
                    result: failed,
                    is_error: true,
                }
            }
            Ok(result) => {
                if !result.is_object() {
                    return CallOutcome::refusal(
                        INTERNAL_ERROR,
                        "Runtime returned a non-object result",
                    );
                }
                let is_error =
                    result.get("status").and_then(|status| status.as_str()) != Some("ok");
                CallOutcome::Result { result, is_error }
            }
        }
    }
}

/// A scripted [`McpRuntime`] for tests: canned results, recorded
/// calls, and an optional injected failure.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    /// Result returned by `run`.
    pub run_result: Value,
    /// Result returned by `status`.
    pub status_result: Value,
    /// Result returned by `check`.
    pub check_result: Value,
    /// When set, every runtime call fails with this message.
    pub fail_with: Option<String>,
    /// `check` calls received (each `Option<String>` is the name argument).
    pub check_calls: Vec<Option<String>>,
    /// `run` calls received.
    pub run_calls: Vec<String>,
    /// Whether `close` was called.
    pub closed: bool,
}

impl FakeRuntime {
    /// A fake whose `run`/`status`/`check` all report
    /// `{"status": "ok", ...}`, matching the Python contract-test
    /// stub.
    pub fn ok() -> FakeRuntime {
        FakeRuntime {
            run_result: serde_json::json!({"status": "ok"}),
            status_result: serde_json::json!({"status": "ok"}),
            check_result: serde_json::json!({"status": "ok", "checks": []}),
            ..FakeRuntime::default()
        }
    }
}

impl McpRuntime for FakeRuntime {
    fn run(&mut self, task: &str) -> Result<Value, RuntimeError> {
        self.run_calls.push(task.to_owned());
        match &self.fail_with {
            Some(message) => Err(RuntimeError(message.clone())),
            None => Ok(self.run_result.clone()),
        }
    }

    fn status(&mut self) -> Result<Value, RuntimeError> {
        match &self.fail_with {
            Some(message) => Err(RuntimeError(message.clone())),
            None => Ok(self.status_result.clone()),
        }
    }

    fn check(&mut self, name: Option<&str>) -> Result<Value, RuntimeError> {
        self.check_calls.push(name.map(str::to_owned));
        match &self.fail_with {
            Some(message) => Err(RuntimeError(message.clone())),
            None => Ok(self.check_result.clone()),
        }
    }

    fn close(&mut self) {
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> McpServer<FakeRuntime> {
        McpServer::new(FakeRuntime::ok())
    }

    fn focus(agent: &str, seq: u64, hash: &str, targets: &[&str]) -> Value {
        serde_json::json!({
            "agent_id": agent,
            "seq": seq,
            "snapshot_hash": hash,
            "targets": targets,
        })
    }

    fn result_of(outcome: CallOutcome) -> (Value, bool) {
        match outcome {
            CallOutcome::Result { result, is_error } => (result, is_error),
            other => panic!("expected a tool result, got {other:?}"),
        }
    }

    // --- validation: the runtime tools dispatch and wrap ---

    #[test]
    fn parity_a8_run_ok_result_is_not_error() {
        let mut server = server();
        let (result, is_error) =
            result_of(server.call_tool("phlow_run", &serde_json::json!({"task": "do it"}), None));
        assert_eq!(result["status"], "ok");
        assert!(!is_error);
        assert_eq!(server.runtime().run_calls, ["do it"]);
    }

    #[test]
    fn parity_a8_non_ok_status_marks_error() {
        let mut fake = FakeRuntime::ok();
        fake.status_result = serde_json::json!({"status": "unavailable"});
        let mut server = McpServer::new(fake);
        let (_, is_error) =
            result_of(server.call_tool("phlow_status", &serde_json::json!({}), None));
        assert!(is_error);
    }

    #[test]
    fn parity_a8_runtime_failure_is_a_tool_result_not_a_refusal() {
        let mut fake = FakeRuntime::ok();
        fake.fail_with = Some("boom".to_owned());
        let mut server = McpServer::new(fake);
        let (result, is_error) =
            result_of(server.call_tool("phlow_status", &serde_json::json!({}), None));
        assert!(is_error);
        assert_eq!(result["status"], "error");
        assert_eq!(result["error"], "boom");
    }

    #[test]
    fn parity_c1_check_name_passes_through_to_the_runtime() {
        // C1: named-checks-only lives in the runtime; the dispatch
        // layer's job is to carry the name (and the result shape)
        // untouched.
        let mut server = server();
        let (result, _) =
            result_of(server.call_tool("phlow_check", &serde_json::json!({"name": "unit"}), None));
        assert_eq!(result["status"], "ok");
        assert_eq!(server.runtime().check_calls, [Some("unit".to_owned())]);
        let mut server2 = self::server();
        let _ = result_of(server2.call_tool("phlow_check", &serde_json::json!({}), None));
        assert_eq!(server2.runtime().check_calls, [None]);
    }

    // --- adversarial: refusals ---

    #[test]
    fn parity_a7_bad_args_are_refusals() {
        let mut server = server();
        for (name, args) in [
            // missing required
            ("phlow_run", serde_json::json!({})),
            // wrong type
            ("phlow_run", serde_json::json!({"task": 3})),
            // extra property against additionalProperties: false
            ("phlow_status", serde_json::json!({"bogus": 1})),
            // arguments not an object at all
            ("phlow_status", serde_json::json!([1, 2])),
        ] {
            match server.call_tool(name, &args, None) {
                CallOutcome::Refusal { code, .. } => {
                    assert_eq!(code, INVALID_PARAMS, "{name} {args}")
                }
                other => panic!("expected refusal for {name} {args}, got {other:?}"),
            }
        }
    }

    #[test]
    fn unknown_tool_is_a_refusal() {
        let mut server = server();
        match server.call_tool("shell_exec", &serde_json::json!({}), None) {
            CallOutcome::Refusal { code, message } => {
                assert_eq!(code, INVALID_PARAMS);
                assert_eq!(message, "Unknown Phlow tool");
            }
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    // --- attention (B5): fail-closed, board-served ---

    #[test]
    fn parity_b5_attention_requires_an_identity() {
        let mut server = server();
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("alice", 1, "h1", &["a"])}),
            None,
        ));
        assert!(is_error);
        assert_eq!(
            result["error"],
            "attention tools require an identified client"
        );
    }

    #[test]
    fn lease_tool_fails_closed_without_identity_or_export() {
        // No caller identity: the same refusal as every other
        // attention tool — a lease is never minted anonymously.
        let mut server = server();
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_lease",
            &serde_json::json!({"repo": "repo_a"}),
            None,
        ));
        assert!(is_error);
        assert_eq!(
            result["error"],
            "attention tools require an identified client"
        );
        // Identified caller, but the operator configured no
        // export on this server: refused, nothing written.
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_lease",
            &serde_json::json!({"repo": "repo_a"}),
            Some("alice"),
        ));
        assert!(is_error);
        assert_eq!(
            result["error"],
            "no bloch lease export configured on this server"
        );
    }

    #[test]
    fn parity_b5_publish_focus_decide_alignment_flow() {
        let mut server = server();
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("alice", 1, "h1", &["a", "b"])}),
            Some("alice"),
        ));
        assert!(!is_error);
        assert_eq!(result["status"], "ok");
        assert_eq!(result["agent_id"], "alice");

        let (_result, is_error) = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("bob", 1, "h1", &["b", "c"])}),
            Some("bob"),
        ));
        assert!(!is_error);

        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_focus",
            &serde_json::json!({"agent_id": "bob"}),
            Some("alice"),
        ));
        assert!(!is_error);
        assert_eq!(result["focus"]["agent_id"], "bob");

        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_alignment",
            &serde_json::json!({"agent_id": "bob"}),
            Some("alice"),
        ));
        assert!(!is_error, "{result}");
        assert_eq!(result["status"], "ok");

        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_decide",
            &serde_json::json!({"agent_id": "bob"}),
            Some("alice"),
        ));
        assert!(!is_error, "{result}");
        assert_eq!(result["status"], "ok");
        assert!(result["decision"].is_object());
    }

    #[test]
    fn parity_b5_spoofed_publish_is_a_tool_error() {
        // The payload's agent_id must equal the authenticated
        // caller; the board refuses the mismatch (anti-spoof).
        let mut server = server();
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("mallory", 1, "h1", &["a"])}),
            Some("alice"),
        ));
        assert!(is_error);
        assert_eq!(result["status"], "error");
    }

    #[test]
    fn parity_b5_stale_sequence_replay_is_refused() {
        let mut server = server();
        let args = serde_json::json!({"focus": focus("alice", 1, "h1", &["a"])});
        let (_, is_error) =
            result_of(server.call_tool("phlow_attention_publish", &args, Some("alice")));
        assert!(!is_error);
        let (result, is_error) =
            result_of(server.call_tool("phlow_attention_publish", &args, Some("alice")));
        assert!(is_error, "{result}");
    }

    #[test]
    fn parity_b5_alignment_without_partner_focus_fails_closed() {
        let mut server = server();
        let _ = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("alice", 1, "h1", &["a"])}),
            Some("alice"),
        ));
        let (result, is_error) = result_of(server.call_tool(
            "phlow_attention_alignment",
            &serde_json::json!({"agent_id": "ghost"}),
            Some("alice"),
        ));
        assert!(is_error);
        assert!(
            result["error"]
                .as_str()
                .unwrap_or_default()
                .contains("both agents must publish"),
            "{result}"
        );
    }

    #[test]
    fn parity_b4_board_is_shared_with_the_gate() {
        // B4: a board handed in from outside (the runtime gate's)
        // is the same board the tools serve — publish through the
        // tool surface, read the focus back off the shared board.
        let shared = Arc::new(Mutex::new(FocusBoard::new()));
        let mut server = server();
        server.set_attention_board(Arc::clone(&shared));
        let _ = result_of(server.call_tool(
            "phlow_attention_publish",
            &serde_json::json!({"focus": focus("alice", 1, "h1", &["a"])}),
            Some("alice"),
        ));
        let board = shared.lock().expect("board lock");
        assert!(board.get("alice").is_some());
    }
}
