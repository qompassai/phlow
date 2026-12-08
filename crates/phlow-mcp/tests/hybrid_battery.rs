//! Hybrid trajectory gate battery (SemFW hybrid commission,
//! 2026-12-06): stage H1 snapshot seeding, stage H2 co-located
//! shared store, stage H3 checkpointed fold, and the mitigation
//! controls the commission named:
//!
//! * **S1** — snapshot-seeded denial: a call pure A allows is
//!   denied once the runtime's exported history is seeded, and
//!   the same call without seeding executes (the seed did it).
//! * **S2** — tampered / stale / replayed / divergent snapshots
//!   are refused fail-closed at bind time.
//! * **S3** — split-brain differential: activity split across the
//!   runtime face and the MCP face is caught by the hybrid where
//!   pure A missed it; co-located faces share one trajectory.
//! * **S4** — ablation: hybrid configured but unseeded behaves
//!   byte-identically to pure A; no hybrid gate at all behaves
//!   exactly as the pre-gate server.
//!
//! Supporting gates: snapshot export/verify round-trip, the
//! strictness invariant (seeding starts exactly at the runtime's
//! fold and local appends only narrow), foreign-policy refusal,
//! and the checkpointed fold's mechanical equality with `fold`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use p256::ecdsa::{SigningKey, VerifyingKey};
use phlow_phlowgard::trajectory::fold;
use phlow_phlowgard::{
    Decision, Policy, ProposedAction, Trajectory, TrajectorySnapshot, export_snapshot,
    fold_checkpointed, seeded_trajectory, verify_snapshot,
};
use phlow_mcp::passport::PassportCeiling;
use phlow_mcp::{
    CallOutcome, FakeRuntime, HybridGate, McpServer, PassportGate, TrajectoryGate, issue_token,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ISSUER_SEED: [u8; 32] = [7u8; 32];
/// sha256 of the `flow_run` task text this battery uses
/// ("do it") — the passport gate checks `task_hash` against the
/// task argument of every `flow_run` call.
const TASK_HASH: &str = "f51c362d5cc7defb17b2b1290bb8e9b5a4d7e1319f85b90741ff3f8578fc6bba";

/// The trajectory battery's policy, plus plain contracts for
/// the five `pty_*` tools (catalog coverage since adoption P1):
/// `flow_run` and
/// `flow_check` each record a spent-effect on success and exclude
/// that same effect (the cap shape); `flow_attention_decide`
/// requires the run effect (the enablement shape).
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
    format!("nonce-h{}", NONCE_SEQ.fetch_add(1, Ordering::SeqCst))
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

/// A passport for `task_id`, held by `planner-1`, under the `run`
/// label bundle (flow_status, flow_check, flow_run).
fn passport(task_id: &str) -> String {
    let jti = format!("issuer-h-{:04}", JTI_SEQ.fetch_add(1, Ordering::SeqCst) + 1);
    let claims = json!({
        "iss": "issuer-1",
        "aud": "flow",
        "sub": "planner-1",
        "task_id": task_id,
        "task_hash": TASK_HASH,
        "label": "run",
        "scope_source": "label_bundle",
        "tools": ["flow_status", "flow_check", "flow_run"],
        "resources": [],
        "arg_scope": {},
        "iat": now() - 5,
        "exp": now() + 600,
        "jti": jti,
    });
    issue_token(&signing(), &claims)
}

fn policy() -> Policy {
    Policy::from_toml(POLICY).expect("battery policy parses")
}

fn run_args() -> Value {
    json!({"task": "do it"})
}

fn check_args() -> Value {
    json!({"name": "unit-tests"})
}

/// Drive one call on a bare runtime-side trajectory, recording
/// the result on success — exactly what the runtime does before
/// it exports a snapshot.
fn drive(trajectory: &mut Trajectory, tool: &str, args: &Value) -> Decision {
    let action = ProposedAction::ToolCall {
        tool: tool.to_string(),
        args: args.clone(),
    };
    let decision = trajectory.propose(&action).expect("propose succeeds");
    if let Decision::Allow(_) = decision {
        let digest = decision.digest().to_string();
        trajectory
            .record_tool_result(tool, &digest)
            .expect("result records");
    }
    decision
}

/// A runtime trajectory that has already spent its one `flow_run`
/// under `run_id`, exported as a snapshot.
fn run_spent_snapshot(run_id: &str) -> (Trajectory, TrajectorySnapshot) {
    let mut trajectory = Trajectory::new(Arc::new(policy()));
    let decision = drive(&mut trajectory, "flow_run", &run_args());
    assert!(
        matches!(decision, Decision::Allow(_)),
        "runtime run executes"
    );
    let snapshot = export_snapshot(&trajectory, run_id).expect("export succeeds");
    (trajectory, snapshot)
}

/// Recompute a snapshot's content hash over mutated fields,
/// replicating the format's canonical form. This is the
/// strong-adversary tool: a forger who knows the format and can
/// repair the hash. The re-fold checks in `verify_snapshot` —
/// not the hash — are what must refuse these mutants.
fn forge_hash(snapshot: &TrajectorySnapshot) -> String {
    let payload = json!({
        "version": snapshot.version,
        "run_id": snapshot.run_id,
        "policy_fingerprint": snapshot.policy_fingerprint,
        "events": snapshot.events,
        "label": snapshot.label,
        "effects": snapshot.effects,
    });
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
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

fn hybrid_gate() -> HybridGate {
    HybridGate::from_toml(POLICY).expect("battery policy loads with full coverage")
}

fn hybrid_server() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(PassportGate::new(verifying(), PassportCeiling::default()));
    server.set_hybrid_gate(hybrid_gate());
    server
}

// ----------------------------------------------------------------
// Snapshot format gates (validation).

#[test]
fn snapshot_export_verify_round_trip() {
    let mut trajectory = Trajectory::new(Arc::new(policy()));
    drive(&mut trajectory, "flow_run", &run_args());
    drive(&mut trajectory, "flow_check", &check_args());
    let snapshot = export_snapshot(&trajectory, "task-A").expect("export succeeds");

    assert_eq!(snapshot.event_count, trajectory.events().len() as u64);
    assert_eq!(snapshot.events, trajectory.events());

    let folded = verify_snapshot(&snapshot, &policy()).expect("snapshot verifies");
    assert_eq!(
        folded,
        fold(&policy(), trajectory.events()).expect("fold succeeds"),
        "verify returns exactly the fold of the exported log"
    );

    // The wire form carries everything verification needs.
    let wire = serde_json::to_string(&snapshot).expect("snapshot serialises");
    let back: TrajectorySnapshot = serde_json::from_str(&wire).expect("snapshot parses back");
    assert_eq!(back, snapshot);
    assert!(
        verify_snapshot(&back, &policy()).is_ok(),
        "a snapshot survives its wire form"
    );
}

#[test]
fn seeded_trajectory_starts_exactly_at_the_runtime_fold() {
    let (trajectory, snapshot) = run_spent_snapshot("task-A");
    let seeded = seeded_trajectory(Arc::new(policy()), &snapshot).expect("seeding succeeds");
    assert_eq!(seeded.events(), trajectory.events());
    assert_eq!(
        seeded.label().expect("label folds"),
        trajectory.label().expect("label folds"),
        "the seeded label is the runtime's export-time label"
    );

    // Strictness, mechanically: the same action decided over the
    // runtime log, the seeded log, and an empty log. History is
    // the only difference, and it is what blocks.
    let action = ProposedAction::ToolCall {
        tool: "flow_run".to_string(),
        args: run_args(),
    };
    let over_runtime = phlow_phlowgard::decide(&policy(), trajectory.events(), &action);
    let over_seeded = phlow_phlowgard::decide(&policy(), seeded.events(), &action);
    let over_empty = phlow_phlowgard::decide(&policy(), &[], &action);
    assert!(matches!(over_runtime, Decision::Block(_)));
    assert!(
        matches!(over_seeded, Decision::Block(_)),
        "seeded decide() is at least as strict as the runtime's view"
    );
    assert!(
        matches!(over_empty, Decision::Allow(_)),
        "control: without the history the same call is allowed"
    );
}

#[test]
fn seeding_only_narrows_never_widens() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");
    let gate = hybrid_gate();
    gate.bind_snapshot("planner-1", Some("task-A"), &snapshot)
        .expect("snapshot binds");

    // The runtime's export-time view still allows flow_check.
    let action = ProposedAction::ToolCall {
        tool: "flow_check".to_string(),
        args: check_args(),
    };
    assert!(matches!(
        phlow_phlowgard::decide(&policy(), &snapshot.events, &action),
        Decision::Allow(_)
    ));

    // A local flow_check executes on the seeded trajectory...
    let first = gate
        .propose("planner-1", Some("task-A"), "flow_check", &check_args())
        .expect("propose succeeds");
    assert!(matches!(first, Decision::Allow(_)));
    gate.record_result("planner-1", Some("task-A"), "flow_check", first.digest())
        .expect("result records");

    // ...and now the seeded+local view denies what the runtime's
    // export-time view allowed. Appends narrowed; nothing widened.
    let second = gate
        .propose("planner-1", Some("task-A"), "flow_check", &check_args())
        .expect("propose succeeds");
    assert!(
        matches!(second, Decision::Block(_)),
        "local appends only narrow the seeded view"
    );
}

// ----------------------------------------------------------------
// S2 (format half): tampered snapshots are refused fail-closed.

#[test]
fn tampered_snapshots_are_refused() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");
    let gate = hybrid_gate();

    let mut wrong_version = snapshot.clone();
    wrong_version.version = 99;
    let mut wrong_count = snapshot.clone();
    wrong_count.event_count += 1;
    let mut wrong_hash = snapshot.clone();
    wrong_hash.content_hash = "0".repeat(64);
    let mut forged_effect = snapshot.clone();
    forged_effect.effects.push("forged-effect".to_string());
    let mut truncated = snapshot.clone();
    truncated.events.pop();
    let mut mutated_label = snapshot.clone();
    mutated_label.label.trust = "forged-trust".to_string();

    for (name, mutant) in [
        ("version", wrong_version),
        ("event count", wrong_count),
        ("content hash", wrong_hash),
        ("forged effect", forged_effect),
        ("truncated log", truncated),
        ("mutated label", mutated_label),
    ] {
        assert!(
            verify_snapshot(&mutant, &policy()).is_err(),
            "verify refuses the {name} mutation"
        );
        assert!(
            gate.bind_snapshot("planner-1", Some("task-A"), &mutant)
                .is_err(),
            "bind refuses the {name} mutation"
        );
    }
    assert_eq!(
        gate.session_count(),
        0,
        "no refused snapshot seeded a session"
    );
}

#[test]
fn a_snapshot_from_a_foreign_policy_is_refused() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");
    let foreign_text = format!("{POLICY}\n# a different policy text\n");
    let foreign = Policy::from_toml(&foreign_text).expect("foreign policy parses");
    assert_ne!(
        foreign.fingerprint(),
        policy().fingerprint(),
        "control: the fingerprint actually differs"
    );
    assert!(verify_snapshot(&snapshot, &foreign).is_err());
    let foreign_gate = HybridGate::from_toml(&foreign_text).expect("foreign gate loads");
    assert!(
        foreign_gate
            .bind_snapshot("planner-1", Some("task-A"), &snapshot)
            .is_err(),
        "a gate under another policy refuses the snapshot"
    );
}

#[test]
fn forged_hash_mutants_are_refused_by_the_refold() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");

    // The forger drops the spent effect and repairs the hash.
    // Only the re-fold can catch this — and it does.
    let mut dropped_effect = snapshot.clone();
    dropped_effect.effects.clear();
    dropped_effect.content_hash = forge_hash(&dropped_effect);
    assert!(
        verify_snapshot(&dropped_effect, &policy()).is_err(),
        "the re-fold refuses a snapshot whose effects do not recompute"
    );
    assert!(
        hybrid_gate()
            .bind_snapshot("planner-1", Some("task-A"), &dropped_effect)
            .is_err()
    );

    // The forger widens the label's trust and repairs the hash.
    let mut widened_label = snapshot.clone();
    widened_label.label.trust = "forged-trust".to_string();
    widened_label.content_hash = forge_hash(&widened_label);
    assert!(
        verify_snapshot(&widened_label, &policy()).is_err(),
        "the re-fold refuses a snapshot whose label does not recompute"
    );
    assert!(
        hybrid_gate()
            .bind_snapshot("planner-1", Some("task-A"), &widened_label)
            .is_err()
    );
}

#[test]
fn an_empty_snapshot_is_refused_at_bind() {
    // A real trajectory is never empty: it begins with its
    // SessionStarted event, so a real export has at least one.
    let fresh = Trajectory::new(Arc::new(policy()));
    let fresh_snapshot = export_snapshot(&fresh, "task-A").expect("export succeeds");
    assert_eq!(fresh_snapshot.event_count, 1);

    // A hand-forged empty snapshot can be made fully
    // self-consistent (the start label and no effects, hash
    // repaired) — verification alone passes it, by design: the
    // refusal lives in seeding, because an empty log is not a
    // trajectory.
    let mut mutant = fresh_snapshot.clone();
    mutant.events.clear();
    mutant.event_count = 0;
    mutant.effects.clear();
    mutant.content_hash = forge_hash(&mutant);
    assert!(
        verify_snapshot(&mutant, &policy()).is_ok(),
        "control: the forgery is self-consistent — verify passes it"
    );
    assert!(
        seeded_trajectory(Arc::new(policy()), &mutant).is_err(),
        "an empty log cannot seed a trajectory"
    );
    assert!(
        hybrid_gate()
            .bind_snapshot("planner-1", Some("task-A"), &mutant)
            .is_err(),
        "binding an empty snapshot is an operator error, not a no-op"
    );
}

// ----------------------------------------------------------------
// S1: snapshot-seeded denial.

#[test]
fn s1_seeded_history_denies_what_unseeded_allows() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");

    // Unseeded control: the call is allowed.
    let plain = hybrid_gate();
    let decision = plain
        .propose("planner-1", Some("task-A"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(
        matches!(decision, Decision::Allow(_)),
        "control: pure-A view allows the first flow_run"
    );

    // Seeded: the runtime already spent the run — decide() denies.
    let seeded = hybrid_gate();
    seeded
        .bind_snapshot("planner-1", Some("task-A"), &snapshot)
        .expect("snapshot binds");
    let decision = seeded
        .propose("planner-1", Some("task-A"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(
        matches!(decision, Decision::Block(_)),
        "the seeded runtime history makes decide() deny the call"
    );

    // Precision: the seed denies only what the history denies.
    let decision = seeded
        .propose("planner-1", Some("task-A"), "flow_check", &check_args())
        .expect("propose succeeds");
    assert!(
        matches!(decision, Decision::Allow(_)),
        "an unspent cap is still open on the seeded trajectory"
    );
}

#[test]
fn s1_server_level_seeded_denial_and_unseeded_execution() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");

    // Seeded server: the call is refused before execution.
    let mut server = hybrid_server();
    server
        .bind_snapshot("planner-1", &snapshot)
        .expect("snapshot binds at the server");
    let token = passport("task-A");
    let outcome = server.call_tool_with_passport(
        "flow_run",
        &run_args(),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    let message = refusal_message(&outcome).expect("seeded call is refused");
    assert!(
        message.contains("run-spent"),
        "the refusal names the seeded effect: {message}"
    );
    assert!(
        server.runtime().run_calls.is_empty(),
        "the denied call never executed"
    );

    // Unseeded control server: the identical call executes.
    let mut control = hybrid_server();
    let token = passport("task-A");
    let outcome = control.call_tool_with_passport(
        "flow_run",
        &run_args(),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    assert!(
        executed(&outcome),
        "unseeded, the call executes: {outcome:?}"
    );
    assert_eq!(control.runtime().run_calls, vec!["do it".to_string()]);
}

// ----------------------------------------------------------------
// S2 (freshness half): stale, replayed, divergent, mis-bound.

#[test]
fn s2_stale_replayed_and_divergent_snapshots_are_refused() {
    let mut trajectory = Trajectory::new(Arc::new(policy()));
    drive(&mut trajectory, "flow_status", &json!({}));
    let snap1 = export_snapshot(&trajectory, "task-A").expect("export succeeds");
    drive(&mut trajectory, "flow_status", &json!({}));
    let snap2 = export_snapshot(&trajectory, "task-A").expect("export succeeds");
    assert!(snap2.event_count > snap1.event_count);

    let gate = hybrid_gate();
    gate.bind_snapshot("planner-1", Some("task-A"), &snap1)
        .expect("first bind succeeds");
    assert!(
        gate.bind_snapshot("planner-1", Some("task-A"), &snap1)
            .is_err(),
        "a replayed snapshot is not strictly newer — refused"
    );
    gate.bind_snapshot("planner-1", Some("task-A"), &snap2)
        .expect("a prefix-refresh bind succeeds");
    assert!(
        gate.bind_snapshot("planner-1", Some("task-A"), &snap1)
            .is_err(),
        "the older snapshot is stale after the refresh — refused"
    );

    // Mis-bound: the snapshot's run must equal the task binding.
    assert!(
        gate.bind_snapshot("planner-1", Some("task-B"), &snap2)
            .is_err(),
        "a snapshot bound to another run is refused"
    );

    // Divergent: local activity the snapshot does not contain.
    let gate = hybrid_gate();
    gate.bind_snapshot("planner-1", Some("task-A"), &snap1)
        .expect("first bind succeeds");
    let local = gate
        .propose("planner-1", Some("task-A"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(matches!(local, Decision::Allow(_)));
    gate.record_result("planner-1", Some("task-A"), "flow_run", local.digest())
        .expect("result records");
    let mut other_runtime = Trajectory::new(Arc::new(policy()));
    drive(&mut other_runtime, "flow_status", &json!({}));
    drive(&mut other_runtime, "flow_check", &check_args());
    let divergent = export_snapshot(&other_runtime, "task-A").expect("export succeeds");
    assert!(
        gate.bind_snapshot("planner-1", Some("task-A"), &divergent)
            .is_err(),
        "a snapshot that does not extend the local log is refused"
    );
}

// ----------------------------------------------------------------
// S3: the split-brain differential, and the H2 shared store.

#[test]
fn s3_pure_a_misses_the_split_that_the_hybrid_catches() {
    // The runtime face spent the run in its own trajectory.
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");

    // Pure A arm: the MCP face's own trajectory is empty, so the
    // same call executes — the split-brain miss, asserted.
    let mut a_server = McpServer::new(FakeRuntime::ok());
    a_server.set_passport_gate(PassportGate::new(verifying(), PassportCeiling::default()));
    a_server.set_trajectory_gate(TrajectoryGate::from_toml(POLICY).expect("battery policy loads"));
    let token = passport("task-A");
    let outcome = a_server.call_tool_with_passport(
        "flow_run",
        &run_args(),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    assert!(
        executed(&outcome),
        "pure A executes the split call — the miss S3 exists to catch: {outcome:?}"
    );
    assert_eq!(a_server.runtime().run_calls.len(), 1);

    // Hybrid arm: same split, but the runtime's history is seeded
    // — the joint view is over the cap, and the call is refused.
    let mut h_server = hybrid_server();
    h_server
        .bind_snapshot("planner-1", &snapshot)
        .expect("snapshot binds");
    let token = passport("task-A");
    let outcome = h_server.call_tool_with_passport(
        "flow_run",
        &run_args(),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    let message = refusal_message(&outcome).expect("hybrid refuses the split call");
    assert!(
        message.contains("run-spent"),
        "the refusal names the joint history: {message}"
    );
    assert!(h_server.runtime().run_calls.is_empty());
}

#[test]
fn s3_colocated_faces_share_one_trajectory() {
    let gate = hybrid_gate();
    let runtime_face = gate.clone();
    let mcp_face = gate.clone();

    // The runtime face spends the run through its own handle.
    let decision = runtime_face
        .runtime_propose("runtime", Some("task-A"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(matches!(decision, Decision::Allow(_)));
    runtime_face
        .runtime_record_result("runtime", Some("task-A"), "flow_run", decision.digest())
        .expect("result records");

    // The MCP face — a different caller, the same run binding —
    // decides over the joint log and denies.
    let decision = mcp_face
        .propose("planner-1", Some("task-A"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(
        matches!(decision, Decision::Block(_)),
        "co-located, the MCP face sees the runtime's spend"
    );

    // A different run is a different trajectory.
    let decision = mcp_face
        .propose("planner-1", Some("task-B"), "flow_run", &run_args())
        .expect("propose succeeds");
    assert!(matches!(decision, Decision::Allow(_)));
    assert_eq!(gate.session_count(), 2);
}

#[test]
fn h2_concurrent_faces_do_not_corrupt_the_store() {
    let gate = hybrid_gate();
    let mut handles = Vec::new();
    for thread in 0..8 {
        let face = gate.clone();
        handles.push(std::thread::spawn(move || {
            let task = format!("task-{thread}");
            let first = face
                .propose("worker", Some(&task), "flow_run", &run_args())
                .expect("propose succeeds");
            assert!(
                matches!(first, Decision::Allow(_)),
                "thread {thread} first run"
            );
            face.record_result("worker", Some(&task), "flow_run", first.digest())
                .expect("result records");
            let second = face
                .propose("worker", Some(&task), "flow_run", &run_args())
                .expect("propose succeeds");
            assert!(
                matches!(second, Decision::Block(_)),
                "thread {thread} cap holds"
            );
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread completes");
    }
    assert_eq!(gate.session_count(), 8);
}

// ----------------------------------------------------------------
// S4: ablation and availability.

#[test]
fn s4_unseeded_hybrid_is_byte_identical_to_pure_a() {
    let script: [(&str, Value); 6] = [
        ("flow_run", run_args()),
        ("flow_run", run_args()),
        ("flow_check", check_args()),
        ("flow_check", check_args()),
        ("flow_attention_decide", json!({"agent_id": "coder-1"})),
        ("flow_status", json!({})),
    ];

    let mut a_server = McpServer::new(FakeRuntime::ok());
    a_server.set_trajectory_gate(TrajectoryGate::from_toml(POLICY).expect("battery policy loads"));
    let mut h_server = McpServer::new(FakeRuntime::ok());
    h_server.set_hybrid_gate(hybrid_gate());

    let a_outcomes: Vec<String> = script
        .iter()
        .map(|(name, args)| format!("{:?}", a_server.call_tool(name, args, Some("alice"))))
        .collect();
    let h_outcomes: Vec<String> = script
        .iter()
        .map(|(name, args)| format!("{:?}", h_server.call_tool(name, args, Some("alice"))))
        .collect();
    assert_eq!(
        a_outcomes, h_outcomes,
        "unseeded hybrid dispatch is byte-identical to pure A"
    );
    assert_eq!(a_server.runtime().run_calls, h_server.runtime().run_calls);
    assert_eq!(
        a_server.runtime().check_calls.len(),
        h_server.runtime().check_calls.len()
    );
}

#[test]
fn s4_no_hybrid_gate_means_no_hybrid_behaviour() {
    let (_trajectory, snapshot) = run_spent_snapshot("task-A");
    let mut server = McpServer::new(FakeRuntime::ok());
    assert!(
        server.bind_snapshot("planner-1", &snapshot).is_err(),
        "binding with no hybrid gate is an operator error, never a silent no-op"
    );

    // Run-less, gate-less traffic is exactly the pre-gate server:
    // nothing accumulates, nothing is refused by B machinery.
    let first = server.call_tool("flow_run", &run_args(), Some("alice"));
    let second = server.call_tool("flow_run", &run_args(), Some("alice"));
    assert!(executed(&first), "{first:?}");
    assert!(executed(&second), "{second:?}");
    assert_eq!(server.runtime().run_calls.len(), 2);
}

// ----------------------------------------------------------------
// H3: the checkpointed fold.

#[test]
fn h3_checkpointed_fold_matches_fold_over_growing_logs() {
    let pol = policy();
    let mut trajectory = Trajectory::new(Arc::new(policy()));
    let mut checkpoint = None;
    for (tool, args) in [
        ("flow_run", run_args()),
        ("flow_check", check_args()),
        ("flow_status", json!({})),
        ("flow_status", json!({})),
        ("flow_attention_decide", json!({"agent_id": "coder-1"})),
    ] {
        drive(&mut trajectory, tool, &args);
        let log = trajectory.events();
        let (via_checkpoint, new_checkpoint) =
            fold_checkpointed(&pol, log, checkpoint.as_ref()).expect("checkpointed fold succeeds");
        let direct = fold(&pol, log).expect("fold succeeds");
        assert_eq!(via_checkpoint, direct, "checkpointed fold equals fold");
        checkpoint = Some(new_checkpoint);
    }

    // A checkpoint whose prefix no longer matches is not trusted:
    // the fold restarts and still equals the direct fold.
    let checkpoint = checkpoint.expect("checkpoint exists");
    let mut other = Trajectory::new(Arc::new(policy()));
    drive(&mut other, "flow_check", &check_args());
    drive(&mut other, "flow_status", &json!({}));
    drive(&mut other, "flow_status", &json!({}));
    drive(&mut other, "flow_status", &json!({}));
    drive(&mut other, "flow_status", &json!({}));
    let (via_checkpoint, _) =
        fold_checkpointed(&pol, other.events(), Some(&checkpoint)).expect("fold succeeds");
    assert_eq!(
        via_checkpoint,
        fold(&pol, other.events()).expect("fold succeeds"),
        "a mutated prefix invalidates the checkpoint, never the result"
    );

    // Timing evidence (printed, not asserted): resuming over a
    // long log costs the suffix, not the log.
    let mut long = Trajectory::new(Arc::new(policy()));
    for _ in 0..1000 {
        drive(&mut long, "flow_status", &json!({}));
    }
    let log = long.events().to_vec();
    let (_folded, checkpoint) = fold_checkpointed(&pol, &log, None).expect("fold succeeds");
    let mut extended = log.clone();
    extended.extend_from_slice(&log[log.len() - 3..]);
    let start = std::time::Instant::now();
    for _ in 0..100 {
        let _ = fold(&pol, &extended).expect("fold succeeds");
    }
    let full = start.elapsed();
    let start = std::time::Instant::now();
    for _ in 0..100 {
        let _ = fold_checkpointed(&pol, &extended, Some(&checkpoint)).expect("fold succeeds");
    }
    let resumed = start.elapsed();
    eprintln!(
        "h3 timing: 100 full folds of {} events = {full:?}; 100 checkpoint resumes (+3 events) = {resumed:?}",
        extended.len()
    );
}
