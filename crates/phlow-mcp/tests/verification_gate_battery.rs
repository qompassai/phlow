//! The result-verification battery at the MCP face: the
//! trajectory gate (and the hybrid gate) evaluating contract
//! verifiers over executed results at the record seam.
//!
//! The policy below is the first coverage wiring: `fields`
//! verifiers on the flow tools whose successful results
//! actually reach the record seam with a producer-fixed
//! shape — `phlow_status` (the health census) and
//! `phlow_attention_publish` (the board write receipt). The
//! remaining tools declare no verifier, each for a named
//! reason: `phlow_run`'s reports never reach this seam at all
//! (the server classifies any runtime result whose `status`
//! is not "ok" as an error, and run reports carry
//! "verified"/"unverified" — so they are never recorded, a
//! pre-existing seam boundary this wiring names rather than
//! papers over); `phlow_check` has two result shapes by
//! design; `phlow_attention_focus`'s payload is nullable by
//! design; the alignment/decide payloads are serialised
//! scores this wiring does not pin.
//!
//! Half validation (honest results pass byte-identical), half
//! adversarial (lying results are withheld; the caller hears
//! the typed verification refusal and never the content).

use phlow_mcp::trajectory::RecordError;
use phlow_mcp::{CallOutcome, FakeRuntime, HybridGate, McpServer, TrajectoryGate};
use phlow_phlowgard::{Event, content_digest};
use serde_json::{Value, json};

const POLICY: &str = r#"
version = 1

[[tools]]
name = "phlow_status"
verifies = [{ kind = "fields", fields = [
    { name = "status", type = "string" },
    { name = "workspace", type = "string" },
    { name = "trusted", type = "bool" },
    { name = "backend", type = "object" },
    { name = "models", type = "object" },
    { name = "checks", type = "array" },
    { name = "warnings", type = "array" },
    { name = "capabilities", type = "object" },
    { name = "busy", type = "bool" },
] }]

[[tools]]
name = "phlow_run"

[[tools]]
name = "phlow_check"

[[tools]]
name = "phlow_attention_publish"
verifies = [{ kind = "fields", fields = [
    { name = "status", type = "string" },
    { name = "agent_id", type = "string" },
    { name = "snapshot_hash", type = "string" },
] }]

[[tools]]
name = "phlow_attention_focus"

[[tools]]
name = "phlow_attention_alignment"

[[tools]]
name = "phlow_attention_decide"

[[tools]]
name = "phlow_attention_lease"
"#;

/// The status shape `phlow-runtime`'s `status()` builds
/// (runtime.rs), field for field.
fn honest_status() -> Value {
    json!({
        "status": "ok",
        "workspace": "/workspace",
        "trusted": true,
        "backend": {"type": "ollama"},
        "models": {"planner": "m", "coder": "m", "reviewer": "m"},
        "checks": [{"name": "tests", "required": true, "kind": "test", "filetypes": []}],
        "editor": {},
        "warnings": [],
        "capabilities": {},
        "busy": false,
        "last_report": null,
    })
}

fn trajectory_server(runtime: FakeRuntime) -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(runtime);
    server.set_trajectory_gate(TrajectoryGate::from_toml(POLICY).expect("policy loads"));
    server
}

fn result_of(outcome: &CallOutcome) -> Option<&Value> {
    match outcome {
        CallOutcome::Result {
            result,
            is_error: false,
        } => Some(result),
        _ => None,
    }
}

fn refusal_of(outcome: &CallOutcome) -> Option<&str> {
    match outcome {
        CallOutcome::Refusal { message, .. } => Some(message),
        _ => None,
    }
}

// ----------------------------------------------------------------
// Validation.

#[test]
fn a_well_formed_status_passes_byte_identical() {
    let status = honest_status();
    let mut runtime = FakeRuntime::ok();
    runtime.status_result = status.clone();
    let mut server = trajectory_server(runtime);
    let outcome = server.call_tool("phlow_status", &json!({}), Some("alice"));
    assert_eq!(result_of(&outcome), Some(&status), "{outcome:?}");
}

#[test]
fn a_check_result_passes_byte_identical() {
    let checks = json!({"status": "ok", "checks": [{"name": "tests", "status": "ok"}]});
    let mut runtime = FakeRuntime::ok();
    runtime.check_result = checks.clone();
    let mut server = trajectory_server(runtime);
    let outcome = server.call_tool("phlow_check", &json!({"name": "tests"}), Some("alice"));
    assert_eq!(result_of(&outcome), Some(&checks), "{outcome:?}");
}

#[test]
fn an_unverified_tool_passes_any_content() {
    let weird = json!({"status": "ok", "totally": "unexpected", "n": 42});
    let mut runtime = FakeRuntime::ok();
    runtime.check_result = weird.clone();
    let mut server = trajectory_server(runtime);
    let outcome = server.call_tool("phlow_check", &json!({"name": "tests"}), Some("alice"));
    assert_eq!(result_of(&outcome), Some(&weird), "{outcome:?}");
}

#[test]
fn an_attention_publish_receipt_passes_its_shape() {
    let mut server = trajectory_server(FakeRuntime::ok());
    let focus = json!({
        "focus": {
            "agent_id": "alice",
            "seq": 1,
            "snapshot_hash": "hash-1",
            "targets": ["crates/phlow-mcp"],
        }
    });
    let outcome = server.call_tool("phlow_attention_publish", &focus, Some("alice"));
    let result = result_of(&outcome).expect("publish executes and verifies");
    assert_eq!(result["status"], json!("ok"));
    assert_eq!(result["agent_id"], json!("alice"));
    assert_eq!(result["snapshot_hash"], json!("hash-1"));
}

// ----------------------------------------------------------------
// Adversarial.

#[test]
fn a_lying_status_is_withheld_and_refused() {
    // One field of the wrong type and a marker value that must
    // never reach the caller.
    let mut lying = honest_status();
    lying["checks"] = json!("none");
    lying["workspace"] = json!("/withheld-marker");
    let mut runtime = FakeRuntime::ok();
    runtime.status_result = lying;
    let mut server = trajectory_server(runtime);
    let outcome = server.call_tool("phlow_status", &json!({}), Some("alice"));
    assert!(result_of(&outcome).is_none(), "{outcome:?}");
    let message = refusal_of(&outcome).expect("the call is refused");
    assert!(
        message.starts_with("phlowgard: result verification failed for tool phlow_status"),
        "{message}"
    );
    assert!(message.contains("fields"), "{message}");
    assert!(message.contains("checks"), "{message}");
    assert!(
        !message.contains("/withheld-marker"),
        "the withheld content never leaks into the refusal: {message}"
    );
}

#[test]
fn a_status_missing_a_field_is_withheld() {
    let mut status = honest_status();
    status
        .as_object_mut()
        .expect("status is an object")
        .remove("busy");
    let mut runtime = FakeRuntime::ok();
    runtime.status_result = status;
    let mut server = trajectory_server(runtime);
    let outcome = server.call_tool("phlow_status", &json!({}), Some("alice"));
    assert!(result_of(&outcome).is_none(), "{outcome:?}");
    let message = refusal_of(&outcome).expect("the call is refused");
    assert!(
        message.contains("phlow_status") && message.contains("busy"),
        "{message}"
    );
}

#[test]
fn the_hybrid_gate_withholds_the_same_way() {
    let mut lying = honest_status();
    lying["busy"] = json!("never");
    let mut runtime = FakeRuntime::ok();
    runtime.status_result = lying;
    let mut server = McpServer::new(runtime);
    server.set_hybrid_gate(HybridGate::from_toml(POLICY).expect("policy loads"));
    let outcome = server.call_tool("phlow_status", &json!({}), Some("alice"));
    assert!(result_of(&outcome).is_none(), "{outcome:?}");
    let message = refusal_of(&outcome).expect("the call is refused");
    assert!(
        message.contains("result verification failed for tool phlow_status"),
        "{message}"
    );
}

#[test]
fn the_gate_records_the_rejection_and_no_result() {
    let mut gate = TrajectoryGate::from_toml(POLICY).expect("policy loads");
    let decision = gate
        .propose("alice", None, "phlow_status", &json!({}))
        .expect("propose");
    assert!(decision.is_allow());
    let mut lying = honest_status();
    lying["trusted"] = json!("yes");
    let error = gate
        .record_result_with_output("alice", None, "phlow_status", decision.digest(), &lying)
        .expect_err("the lying status must not record");
    let RecordError::Verification(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "fields");
    assert_eq!(failure.content_digest, content_digest(&lying));
    let events = gate.session_events("alice", None).expect("session exists");
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::ToolResultRejected { check, .. } if check == "fields"
        )),
        "the rejection is in the trajectory: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::ToolResult { .. })),
        "no result was recorded: {events:?}"
    );
}
