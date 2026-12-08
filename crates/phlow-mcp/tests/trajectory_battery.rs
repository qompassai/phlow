//! Phlowgard trajectory gate battery (SemFW follow-on, option A).
//!
//! The controls the adoption ruling added, over the wired Rust
//! implementation in `phlow_mcp::trajectory`:
//!
//! * **T1** — a trajectory-sensitive pair: an early call is
//!   allowed and a later *identical* call is denied by the real
//!   `decide()` over the accumulated trajectory (effect-exclusion
//!   cap semantics from `decide()` itself — no passport is
//!   configured in T1, so no `max_calls` claim can be the cause),
//!   plus the enablement direction (an effect-gated call denied
//!   before, and no longer denied after, the effect is recorded).
//! * **T2** — a differential: the old `PassportCeiling` permits a
//!   call (asserted mechanically, and shown by the ceiling-only
//!   configuration executing it) that the real `decide()` blocks
//!   over the trajectory — the real `decide()` governs.
//! * **T3** — ablation: with the trajectory gate disabled, the
//!   T1 denial does not occur.
//!
//! Supporting cases: fail-closed identity, per-caller and
//! per-task session keying, the passport-refused call never
//! entering the trajectory, and policy coverage validation at
//! load.

use std::sync::atomic::{AtomicUsize, Ordering};

use p256::ecdsa::{SigningKey, VerifyingKey};
use phlow_mcp::passport::PassportCeiling;
use phlow_mcp::{CallOutcome, FakeRuntime, McpServer, PassportGate, TrajectoryGate, issue_token};
use serde_json::{Map, Value, json};

const ISSUER_SEED: [u8; 32] = [7u8; 32];
const TASK_HASH: &str = "53fca6d84eeb6fee3d03a80af6ca86f946e48516dec522241c32ae357e2d4a8f";

/// One policy for the whole battery. `flow_run` and `flow_check`
/// each record a spent-effect on success and exclude that same
/// effect — the cap shape. `flow_attention_decide` requires the
/// run effect — the enablement shape. Every catalog tool has a
/// contract (the gate's loader enforces coverage).
const POLICY: &str = r#"
version = 1

[[tools]]
name = "flow_status"

[[tools]]
name = "flow_check"
effects = ["check-spent"]
requires = { effects_excludes = ["check-spent"] }

[[tools]]
name = "flow_run"
effects = ["run-spent"]
requires = { effects_excludes = ["run-spent"] }

[[tools]]
name = "flow_attention_publish"

[[tools]]
name = "flow_attention_focus"

[[tools]]
name = "flow_attention_alignment"

[[tools]]
name = "flow_attention_decide"
requires = { effects_contains = ["run-spent"] }

[[tools]]
name = "pty_spawn"

[[tools]]
name = "pty_write"

[[tools]]
name = "pty_read"

[[tools]]
name = "pty_list"

[[tools]]
name = "pty_kill"
"#;

static NONCE_SEQ: AtomicUsize = AtomicUsize::new(0);
static JTI_SEQ: AtomicUsize = AtomicUsize::new(0);

fn nonce() -> String {
    format!("nonce-t{}", NONCE_SEQ.fetch_add(1, Ordering::SeqCst))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn signing() -> SigningKey {
    SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar")
}

fn verifying() -> VerifyingKey {
    *signing().verifying_key()
}

fn trajectory_gate() -> TrajectoryGate {
    TrajectoryGate::from_toml(POLICY).expect("battery policy loads with full coverage")
}

fn trajectory_server() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_trajectory_gate(trajectory_gate());
    server
}

fn full_server() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(PassportGate::new(verifying(), PassportCeiling::default()));
    server.set_trajectory_gate(trajectory_gate());
    server
}

/// A passport for `task_id`, held by `planner-1`, covering
/// `flow_check` under the `check` bundle shape (no argument
/// scope, no resources — the layers under test are the ceiling
/// and the trajectory, not the passport's own confinement).
fn passport(task_id: &str) -> String {
    let jti = format!("issuer-t-{:04}", JTI_SEQ.fetch_add(1, Ordering::SeqCst) + 1);
    let claims = json!({
        "iss": "issuer-1",
        "aud": "flow",
        "sub": "planner-1",
        "task_id": task_id,
        "task_hash": TASK_HASH,
        "label": "check",
        "scope_source": "label_bundle",
        "tools": ["flow_status", "flow_check"],
        "resources": [],
        "arg_scope": {},
        "iat": now() - 5,
        "exp": now() + 600,
        "jti": jti,
    });
    issue_token(&signing(), &claims)
}

fn executed(outcome: &CallOutcome) -> bool {
    matches!(
        outcome,
        CallOutcome::Result {
            is_error: false,
            ..
        }
    )
}

fn refusal_message(outcome: &CallOutcome) -> Option<&str> {
    match outcome {
        CallOutcome::Refusal { message, .. } => Some(message),
        CallOutcome::Result { .. } => None,
    }
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

// ----------------------------------------------------------------
// T1: the trajectory-sensitive pair (cap direction).

#[test]
fn t1_identical_second_call_is_denied_by_decide_over_the_trajectory() {
    let mut server = trajectory_server();
    let call = json!({"task": "do it"});

    let first = server.call_tool("flow_run", &call, Some("alice"));
    assert!(executed(&first), "first call executes: {first:?}");

    let second = server.call_tool("flow_run", &call, Some("alice"));
    let message = refusal_message(&second).expect("second call is refused");
    assert!(
        message.starts_with("phlowgard:"),
        "the refusal is the trajectory gate's: {message}"
    );
    assert!(
        message.contains("run-spent"),
        "the refusal names the excluded effect decide() folded: {message}"
    );
    assert_eq!(
        server.runtime().run_calls,
        vec!["do it".to_string()],
        "the denied call never executed"
    );
}

// T1, enablement direction: an effect-gated call is denied
// before the effect exists and stops being denied once the
// trajectory records it.

#[test]
fn t1_effect_gated_call_is_enabled_by_the_recorded_effect() {
    let mut server = trajectory_server();
    let decide_args = json!({"agent_id": "coder-1"});

    let before = server.call_tool("flow_attention_decide", &decide_args, Some("alice"));
    let message = refusal_message(&before).expect("gated call is refused before the effect");
    assert!(
        message.contains("has not recorded") && message.contains("run-spent"),
        "the refusal names the missing effect: {message}"
    );

    let run = server.call_tool("flow_run", &json!({"task": "do it"}), Some("alice"));
    assert!(executed(&run), "the enabling call executes: {run:?}");

    let after = server.call_tool("flow_attention_decide", &decide_args, Some("alice"));
    assert!(
        refusal_message(&after).is_none(),
        "after the effect is recorded the gate no longer refuses \
         (execution itself may report a tool error — no focus is \
         published — but that is not a gate refusal): {after:?}"
    );
}

// ----------------------------------------------------------------
// T2: the differential — ceiling permits, decide() blocks, and
// decide() governs.

#[test]
fn t2_ceiling_permits_what_decide_blocks_and_decide_governs() {
    let check = json!({"name": "unit-tests"});
    let check_map = args(check.clone());

    // The disagreement is mechanical, not asserted: the ceiling
    // has no reason against this call, at any point.
    assert!(
        PassportCeiling::default()
            .reasons("planner-1", "flow_check", &check_map)
            .is_empty(),
        "the ceiling permits the call T2 exercises"
    );

    // The ceiling-only configuration (the H1 gate of record)
    // executes the call twice: nothing in it accumulates.
    let mut ceiling_only = McpServer::new(FakeRuntime::ok());
    ceiling_only.set_passport_gate(PassportGate::new(verifying(), PassportCeiling::default()));
    let token = passport("task-A");
    let first = ceiling_only.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    assert!(executed(&first), "ceiling-only first call: {first:?}");
    let second = ceiling_only.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    assert!(
        executed(&second),
        "ceiling-only second call executes — the ceiling does not accumulate: {second:?}"
    );

    // With the trajectory gate configured, the same sequence is
    // refused at the second call, by decide() over the
    // trajectory, under the same passport and ceiling.
    let mut server = full_server();
    let token = passport("task-A");
    let first = server.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    assert!(executed(&first), "gated first call: {first:?}");
    let second = server.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    let message = refusal_message(&second).expect("second call is refused");
    assert!(
        message.starts_with("phlowgard:") && message.contains("check-spent"),
        "decide() governs, and its refusal names the folded effect: {message}"
    );
    assert_eq!(
        server.runtime().check_calls.len(),
        1,
        "the decide()-denied call never executed"
    );
}

// ----------------------------------------------------------------
// T3: ablation — the T1 denial does not occur with the gate off.

#[test]
fn t3_without_the_trajectory_gate_the_t1_denial_does_not_occur() {
    let mut server = McpServer::new(FakeRuntime::ok());
    let call = json!({"task": "do it"});

    let first = server.call_tool("flow_run", &call, Some("alice"));
    let second = server.call_tool("flow_run", &call, Some("alice"));
    assert!(executed(&first), "first call executes: {first:?}");
    assert!(
        executed(&second),
        "ungated, the identical second call executes: {second:?}"
    );
    assert_eq!(server.runtime().run_calls.len(), 2);
}

// ----------------------------------------------------------------
// Supporting cases.

#[test]
fn caller_without_identity_is_refused_and_keys_no_trajectory() {
    let mut server = trajectory_server();
    let outcome = server.call_tool("flow_status", &json!({}), None);
    let message = refusal_message(&outcome).expect("identity-less call is refused");
    assert!(
        message.contains("no transport identity"),
        "the refusal names the fail-closed identity rule: {message}"
    );
    assert_eq!(
        server
            .trajectory_gate()
            .expect("gate configured")
            .session_count(),
        0,
        "no anonymous shared trajectory was created"
    );
}

#[test]
fn trajectories_are_keyed_per_caller() {
    let mut server = trajectory_server();
    let call = json!({"task": "do it"});

    let alice_first = server.call_tool("flow_run", &call, Some("alice"));
    assert!(executed(&alice_first), "{alice_first:?}");
    let alice_second = server.call_tool("flow_run", &call, Some("alice"));
    assert!(
        refusal_message(&alice_second).is_some(),
        "alice's cap is spent: {alice_second:?}"
    );
    let bob_first = server.call_tool("flow_run", &call, Some("bob"));
    assert!(
        executed(&bob_first),
        "bob's trajectory is his own — alice's history does not bind him: {bob_first:?}"
    );
    assert_eq!(
        server
            .trajectory_gate()
            .expect("gate configured")
            .session_count(),
        2
    );
}

#[test]
fn trajectories_are_keyed_by_the_passports_task_binding() {
    let mut server = full_server();
    let check = json!({"name": "unit-tests"});
    let token_a = passport("task-A");
    let token_b = passport("task-B");

    let a_first = server.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token_a),
        Some(&nonce()),
    );
    assert!(executed(&a_first), "task-A first call: {a_first:?}");
    let a_second = server.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token_a),
        Some(&nonce()),
    );
    assert!(
        refusal_message(&a_second).is_some(),
        "task-A's cap is spent under task-A: {a_second:?}"
    );
    let b_first = server.call_tool_with_passport(
        "flow_check",
        &check,
        Some("planner-1"),
        Some(&token_b),
        Some(&nonce()),
    );
    assert!(
        executed(&b_first),
        "the same caller under a different task binding holds a \
         different trajectory: {b_first:?}"
    );
    assert_eq!(
        server
            .trajectory_gate()
            .expect("gate configured")
            .session_count(),
        2
    );
}

#[test]
fn a_passport_refused_call_never_enters_the_trajectory() {
    let mut server = full_server();
    let refused = server.call_tool_with_passport(
        "flow_check",
        &json!({"name": "unit-tests"}),
        Some("planner-1"),
        None,
        Some(&nonce()),
    );
    let message = refusal_message(&refused).expect("passport-less call is refused");
    assert!(
        message.starts_with("passport:"),
        "the refusal is the passport layer's: {message}"
    );
    assert_eq!(
        server
            .trajectory_gate()
            .expect("gate configured")
            .session_count(),
        0,
        "a call refused by an earlier layer is never proposed to the trajectory"
    );
}

#[test]
fn policy_coverage_gaps_are_load_errors() {
    let gap = POLICY.replace("name = \"flow_run\"", "name = \"flow_rnu\"");
    let err = TrajectoryGate::from_toml(&gap).err().expect("gap errors");
    assert!(
        err.contains("flow_run"),
        "the load error names the uncovered tool: {err}"
    );
}
