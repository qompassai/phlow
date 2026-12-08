//! Dispatch-overhead bench for the SemFW hybrid lane: one mode
//! per process invocation, measured under the hyperfine
//! convention. Modes:
//!
//! * `none` — no gates configured (pre-gate dispatch baseline).
//! * `a` — passport gate + option A's `TrajectoryGate`.
//! * `hybrid` — passport gate + `HybridGate`, no snapshot bound.
//! * `hybrid-seeded` — passport gate + `HybridGate` seeded from a
//!   600-event runtime snapshot.
//! * `fold` / `foldckpt` — stage H3 evidence: 200 full folds of a
//!   3,000-event log vs 200 checkpoint resumes over the same log
//!   extended by 3 events.
//!
//! Every server mode dispatches the same N `flow_status` calls
//! with the same passport shape, so the only difference between
//! arms is the trajectory machinery under test.

use std::sync::Arc;

use p256::ecdsa::SigningKey;
use phlow_phlowgard::trajectory::fold;
use phlow_phlowgard::{
    Decision, Policy, ProposedAction, Trajectory, export_snapshot, fold_checkpointed,
};
use phlow_mcp::passport::PassportCeiling;
use phlow_mcp::{FakeRuntime, HybridGate, McpServer, PassportGate, TrajectoryGate, issue_token};
use serde_json::{Value, json};

const ISSUER_SEED: [u8; 32] = [7u8; 32];
const TASK_HASH: &str = "f51c362d5cc7defb17b2b1290bb8e9b5a4d7e1319f85b90741ff3f8578fc6bba";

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

fn passport() -> String {
    let signing = SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let claims = json!({
        "iss": "issuer-1",
        "aud": "flow",
        "sub": "bench-1",
        "task_id": "task-A",
        "task_hash": TASK_HASH,
        "label": "run",
        "scope_source": "label_bundle",
        "tools": ["flow_status", "flow_check", "flow_run"],
        "resources": [],
        "arg_scope": {},
        "iat": now - 5,
        "exp": now + 3600,
        "jti": "issuer-bench-0001",
    });
    issue_token(&signing, &claims)
}

fn verifying() -> p256::ecdsa::VerifyingKey {
    *SigningKey::from_slice(&ISSUER_SEED)
        .expect("seed is a valid scalar")
        .verifying_key()
}

fn dispatch_loop(server: &mut McpServer<FakeRuntime>, token: Option<&str>, n: usize) -> usize {
    let args: Value = json!({});
    let mut executed = 0usize;
    for i in 0..n {
        let nonce = format!("bench-nonce-{i}");
        let outcome = server.call_tool_with_passport(
            "flow_status",
            &args,
            Some("bench-1"),
            token,
            Some(&nonce),
        );
        if matches!(
            outcome,
            phlow_mcp::CallOutcome::Result {
                is_error: false,
                ..
            }
        ) {
            executed += 1;
        }
    }
    executed
}

fn server_with_passport() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(PassportGate::new(verifying(), PassportCeiling::default()));
    server
}

fn long_log() -> (Policy, Vec<phlow_phlowgard::Event>) {
    let pol = Policy::from_toml(POLICY).expect("policy parses");
    let mut trajectory =
        Trajectory::new(Arc::new(Policy::from_toml(POLICY).expect("policy parses")));
    let args: Value = json!({});
    for _ in 0..1000 {
        let action = ProposedAction::ToolCall {
            tool: "flow_status".to_string(),
            args: args.clone(),
        };
        let decision = trajectory.propose(&action).expect("propose succeeds");
        assert!(matches!(decision, Decision::Allow(_)));
        let digest = decision.digest().to_string();
        trajectory
            .record_tool_result("flow_status", &digest)
            .expect("result records");
    }
    let events = trajectory.events().to_vec();
    (pol, events)
}

fn main() {
    let mut argv = std::env::args().skip(1);
    let mode = argv.next().unwrap_or_else(|| "a".to_string());
    let n: usize = argv
        .next()
        .and_then(|text| text.parse().ok())
        .unwrap_or(400);

    match mode.as_str() {
        "none" => {
            let mut server = McpServer::new(FakeRuntime::ok());
            let done = dispatch_loop(&mut server, None, n);
            eprintln!("none: {done}/{n} executed");
        }
        "a" => {
            let mut server = server_with_passport();
            server.set_trajectory_gate(TrajectoryGate::from_toml(POLICY).expect("policy loads"));
            let token = passport();
            let done = dispatch_loop(&mut server, Some(&token), n);
            eprintln!("a: {done}/{n} executed");
        }
        "hybrid" => {
            let mut server = server_with_passport();
            server.set_hybrid_gate(HybridGate::from_toml(POLICY).expect("policy loads"));
            let token = passport();
            let done = dispatch_loop(&mut server, Some(&token), n);
            eprintln!("hybrid: {done}/{n} executed");
        }
        "hybrid-seeded" => {
            let pol = Policy::from_toml(POLICY).expect("policy parses");
            let mut runtime = Trajectory::new(Arc::new(pol));
            let args: Value = json!({});
            for _ in 0..200 {
                let action = ProposedAction::ToolCall {
                    tool: "flow_status".to_string(),
                    args: args.clone(),
                };
                let decision = runtime.propose(&action).expect("propose succeeds");
                let digest = decision.digest().to_string();
                runtime
                    .record_tool_result("flow_status", &digest)
                    .expect("result records");
            }
            let snapshot = export_snapshot(&runtime, "task-A").expect("export succeeds");
            let mut server = server_with_passport();
            server.set_hybrid_gate(HybridGate::from_toml(POLICY).expect("policy loads"));
            server
                .bind_snapshot("bench-1", &snapshot)
                .expect("snapshot binds");
            let token = passport();
            let done = dispatch_loop(&mut server, Some(&token), n);
            eprintln!("hybrid-seeded: {done}/{n} executed");
        }
        "fold" => {
            let (pol, log) = long_log();
            let mut sink = 0usize;
            for _ in 0..200 {
                sink += fold(&pol, &log).expect("fold succeeds").effects.len();
            }
            eprintln!("fold: 200 full folds of {} events, sink {sink}", log.len());
        }
        "foldckpt" => {
            let (pol, log) = long_log();
            let (_folded, checkpoint) = fold_checkpointed(&pol, &log, None).expect("fold succeeds");
            let mut extended = log.clone();
            extended.extend_from_slice(&log[log.len() - 3..]);
            let mut sink = 0usize;
            for _ in 0..200 {
                sink += fold_checkpointed(&pol, &extended, Some(&checkpoint))
                    .expect("fold succeeds")
                    .0
                    .effects
                    .len();
            }
            eprintln!(
                "foldckpt: 200 checkpoint resumes over {} events, sink {sink}",
                extended.len()
            );
        }
        other => {
            eprintln!("unknown mode {other}");
            std::process::exit(2);
        }
    }
}
