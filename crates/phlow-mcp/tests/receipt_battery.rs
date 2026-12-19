//! Decision-receipt battery (the `ai.qompass/phlowgard-receipt`
//! extension, Owner ruling 2026-12-09).
//!
//! The wire proofs the mint requires, at the domain-dispatch
//! seam the handler serves:
//!
//! * negotiated + configured → every `decide()` outcome (allow
//!   *and* block, trajectory gate *and* hybrid gate) carries a
//!   receipt that verifies against the signer's public keys;
//! * tampered receipts fail verification (the unit battery in
//!   `receipt.rs` covers the field-by-field cases; here the
//!   end-to-end shape is re-checked once);
//! * unnegotiated → zero receipts, and the outcomes are
//!   *identical* to the pre-extension dispatch (a twin server
//!   driven through `call_tool_with_passport`);
//! * negotiated but unconfigured, and configured but no gate
//!   (no `decide()` runs) → zero receipts: a receipt attests a
//!   decision, and where no decision happened none is issued.

use phlow_mcp::{
    CallOutcome, FakeRuntime, HybridGate, McpServer, ReceiptIssuer, TrajectoryGate, verify_receipt,
};
use phlow_phlowgard::{Policy, ProposedAction, action_digest};
use serde_json::{Value, json};

const ED_SEED: [u8; 32] = [11u8; 32];
const PQ_SEED: [u8; 32] = [23u8; 32];

/// The trajectory battery's policy: `phlow_run` records and
/// excludes `run-spent` (the cap shape — the identical second
/// call blocks), every catalog tool has a contract.
const POLICY: &str = r#"
version = 1

[[tools]]
name = "phlow_status"

[[tools]]
name = "phlow_check"
effects = ["check-spent"]
requires = { effects_excludes = ["check-spent"] }

[[tools]]
name = "phlow_run"
effects = ["run-spent"]
requires = { effects_excludes = ["run-spent"] }

[[tools]]
name = "phlow_attention_publish"

[[tools]]
name = "phlow_attention_focus"

[[tools]]
name = "phlow_attention_alignment"

[[tools]]
name = "phlow_attention_decide"
requires = { effects_contains = ["run-spent"] }

[[tools]]
name = "phlow_attention_lease"
"#;

fn issuer() -> ReceiptIssuer {
    ReceiptIssuer::from_seeds(&ED_SEED, &PQ_SEED)
}

fn trajectory_server(with_issuer: bool) -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_trajectory_gate(TrajectoryGate::from_toml(POLICY).expect("policy loads"));
    if with_issuer {
        server.set_receipt_issuer(issuer());
    }
    server
}

fn hybrid_server() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_hybrid_gate(HybridGate::from_toml(POLICY).expect("policy loads"));
    server.set_receipt_issuer(issuer());
    server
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

#[test]
fn negotiated_allow_and_block_both_carry_verifying_receipts() {
    let mut server = trajectory_server(true);
    let call = json!({"task": "do it"});

    let (first, first_receipt) =
        server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    assert!(executed(&first), "first call executes: {first:?}");
    let first_receipt = first_receipt.expect("a negotiated allow is receipted");
    assert!(verify_receipt(&first_receipt, issuer().verifying_keys()));
    assert_eq!(first_receipt["decision"], "allow");
    assert_eq!(first_receipt["gate"], "trajectory");

    // The receipt's action digest is phlowgard's own digest of
    // the decided action under the gate's policy — the binding
    // is to the real decision, not a dispatch-layer invention.
    let policy = Policy::from_toml(POLICY).expect("policy loads");
    let action = ProposedAction::ToolCall {
        tool: "phlow_run".to_string(),
        args: call.clone(),
    };
    assert_eq!(
        first_receipt["action_digest"],
        action_digest(&policy, &action)
    );
    assert_eq!(first_receipt["policy_fingerprint"], policy.fingerprint());

    let (second, second_receipt) =
        server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    assert!(
        matches!(second, CallOutcome::Refusal { .. }),
        "the identical second call is blocked: {second:?}"
    );
    let second_receipt = second_receipt.expect("a negotiated block is receipted");
    assert!(verify_receipt(&second_receipt, issuer().verifying_keys()));
    assert_eq!(second_receipt["decision"], "block");
    // Same action, different inputs: the log grew between the
    // two decisions, so the inputs hashes differ.
    assert_ne!(first_receipt["inputs_hash"], second_receipt["inputs_hash"]);
    assert_eq!(
        first_receipt["action_digest"],
        second_receipt["action_digest"]
    );
}

#[test]
fn negotiated_hybrid_allow_carries_a_verifying_receipt() {
    let mut server = hybrid_server();
    let call = json!({"task": "do it"});
    let (outcome, receipt) =
        server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    assert!(executed(&outcome), "call executes: {outcome:?}");
    let receipt = receipt.expect("a negotiated hybrid allow is receipted");
    assert!(verify_receipt(&receipt, issuer().verifying_keys()));
    assert_eq!(receipt["gate"], "hybrid");
    assert_eq!(receipt["decision"], "allow");
}

#[test]
fn unnegotiated_calls_are_identical_to_the_pre_extension_dispatch() {
    let mut receipted = trajectory_server(true);
    let mut plain = trajectory_server(true);
    let call = json!({"task": "do it"});
    for step in 0..2 {
        let (outcome, receipt) =
            receipted.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, false);
        assert!(receipt.is_none(), "step {step}: unnegotiated, no receipt");
        let expected = plain.call_tool_with_passport("phlow_run", &call, Some("alice"), None, None);
        assert_eq!(
            outcome, expected,
            "step {step}: the outcome is the pre-extension outcome, byte for byte"
        );
    }
}

#[test]
fn negotiated_without_a_signer_issues_nothing() {
    let mut server = trajectory_server(false);
    let call = json!({"task": "do it"});
    let (outcome, receipt) =
        server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    assert!(executed(&outcome));
    assert!(receipt.is_none(), "no signer configured: nothing to issue");
}

#[test]
fn no_gate_no_decision_no_receipt() {
    // A signer with no phlowgard gate: dispatch never runs
    // decide(), so there is no decision to receipt — the
    // extension must not fabricate attestations for ungated calls.
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_receipt_issuer(issuer());
    let (outcome, receipt) =
        server.call_tool_receipted("phlow_status", &json!({}), Some("alice"), None, None, true);
    assert!(executed(&outcome), "ungated call executes: {outcome:?}");
    assert!(receipt.is_none());
}

#[test]
fn earlier_layer_refusals_carry_no_receipt() {
    // A schema refusal happens before any gate: no decision was
    // made, so no receipt — even fully negotiated + configured.
    let mut server = trajectory_server(true);
    let (outcome, receipt) = server.call_tool_receipted(
        "phlow_run",
        &json!({"bogus": 1}),
        Some("alice"),
        None,
        None,
        true,
    );
    assert!(matches!(outcome, CallOutcome::Refusal { .. }));
    assert!(receipt.is_none());
}

#[test]
fn the_inputs_hash_binds_the_caller() {
    // Two callers making the identical first call hold different
    // sessions: their receipts' inputs hashes differ, while the
    // action digest (policy + action) is the same.
    let mut server = trajectory_server(true);
    let call = json!({"task": "do it"});
    let (_, alice) = server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    let (_, bob) = server.call_tool_receipted("phlow_run", &call, Some("bob"), None, None, true);
    let alice = alice.expect("alice's allow is receipted");
    let bob = bob.expect("bob's allow is receipted");
    assert_eq!(alice["action_digest"], bob["action_digest"]);
    assert_ne!(alice["inputs_hash"], bob["inputs_hash"]);
}

#[test]
fn a_forwarded_receipt_still_verifies_and_a_tampered_one_fails() {
    let mut server = trajectory_server(true);
    let call = json!({"task": "do it"});
    let (_, receipt) =
        server.call_tool_receipted("phlow_run", &call, Some("alice"), None, None, true);
    let receipt = receipt.expect("receipt issued");
    // Verification needs only the receipt + the public keys —
    // nothing from the session.
    let keys = issuer().verifying_keys().clone();
    assert!(verify_receipt(&receipt, &keys));
    let mut tampered: Value = receipt.clone();
    tampered["decision"] = json!("block");
    assert!(!verify_receipt(&tampered, &keys));
}
