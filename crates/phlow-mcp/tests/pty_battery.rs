//! Phlowgard-gated PTY face battery (adoption P1, Owner ruling
//! 2026-12-07).
//!
//! The controls, over the wired implementation in
//! `phlow_mcp::pty`:
//!
//! * **Fail-closed surface** — with no `PtyService` configured,
//!   every `pty_*` call refuses; a policy with no `pty_spawn`
//!   contract is a load error, not a silent gap.
//! * **Gate governs** — a `pty_spawn` contract the session
//!   trajectory cannot satisfy blocks the spawn with the gate's
//!   own reasons, and the blocked spawn creates nothing (no
//!   session, no process). A cap-shaped contract (spawn records
//!   an effect it excludes) allows the first spawn and blocks
//!   the second identical one — `decide()` over the accumulated
//!   trajectory, not a counter in this module.
//! * **Mechanism end-to-end** — under an allowing policy the
//!   full mechanism runs through the tool layer: a `printf`
//!   marker is read back verbatim and the child is observed
//!   exited 0; an interactive `cat` echoes a written line and
//!   dies on Ctrl-C (a real controlling terminal, not a pipe);
//!   a killed session's pid is absent from `/proc`.
//! * **Ownership** — a second caller cannot see, read, write,
//!   or kill the first caller's session (foreign and unknown
//!   ids refuse identically), and an unidentified caller is
//!   refused outright.

use std::time::{Duration, Instant};

use phlow_mcp::{CallOutcome, FakeRuntime, McpServer, PtyService};
use serde_json::{Value, json};

/// A policy whose `pty_spawn` contract is unconditional.
const ALLOW_POLICY: &str = r#"
version = 1

[[tools]]
name = "pty_spawn"
"#;

/// A policy whose `pty_spawn` contract requires an effect no
/// session can have recorded: every spawn blocks.
const BLOCK_POLICY: &str = r#"
version = 1

[[tools]]
name = "pty_spawn"
requires = { effects_contains = ["pty-never-granted"] }
"#;

/// The cap shape: a spawn records `pty-spawned`, and the
/// contract excludes it — one spawn per trajectory, ever.
const CAP_POLICY: &str = r#"
version = 1

[[tools]]
name = "pty_spawn"
effects = ["pty-spawned"]
requires = { effects_excludes = ["pty-spawned"] }
"#;

fn server_with(policy: &str) -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_pty_service(PtyService::from_toml(policy).expect("pty policy loads"));
    server
}

fn refused(outcome: &CallOutcome) -> String {
    match outcome {
        CallOutcome::Refusal { message, .. } => message.clone(),
        other => panic!("expected a protocol refusal, got {other:?}"),
    }
}

fn executed(outcome: &CallOutcome) -> Value {
    match outcome {
        CallOutcome::Result {
            result,
            is_error: false,
        } => result.clone(),
        other => panic!("expected a successful result, got {other:?}"),
    }
}

fn tool_error(outcome: &CallOutcome) -> String {
    match outcome {
        CallOutcome::Result {
            result,
            is_error: true,
        } => result["error"]
            .as_str()
            .expect("tool error carries a message")
            .to_string(),
        other => panic!("expected a tool error, got {other:?}"),
    }
}

fn spawn_args(command: &str, args: &[&str], description: &str) -> Value {
    json!({
        "command": command,
        "args": args,
        "description": description,
    })
}

fn wait_until<F: FnMut(&mut McpServer<FakeRuntime>) -> bool>(
    server: &mut McpServer<FakeRuntime>,
    what: &str,
    mut cond: F,
) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if cond(server) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// Total buffered lines matching `pattern` in `id`, as
/// `caller` sees them (0 when the read does not succeed).
fn matching_lines(
    server: &mut McpServer<FakeRuntime>,
    caller: &str,
    id: &str,
    pattern: &str,
) -> usize {
    let outcome = server.call_tool(
        "pty_read",
        &json!({"id": id, "pattern": pattern}),
        Some(caller),
    );
    match outcome {
        CallOutcome::Result {
            result,
            is_error: false,
        } => result["total_lines"].as_u64().unwrap_or(0) as usize,
        _ => 0,
    }
}

/// The caller's own session list.
fn own_sessions(server: &mut McpServer<FakeRuntime>, caller: &str) -> Vec<Value> {
    let outcome = server.call_tool("pty_list", &json!({}), Some(caller));
    executed(&outcome)["sessions"]
        .as_array()
        .expect("sessions is an array")
        .clone()
}

#[test]
fn no_service_refuses_every_pty_call() {
    let mut server = McpServer::new(FakeRuntime::ok());
    let calls: Vec<(&str, Value)> = vec![
        ("pty_spawn", spawn_args("true", &[], "no-service control")),
        ("pty_write", json!({"id": "pty-1", "data": "x"})),
        ("pty_read", json!({"id": "pty-1"})),
        ("pty_list", json!({})),
        ("pty_kill", json!({"id": "pty-1"})),
    ];
    for (name, args) in calls {
        let outcome = server.call_tool(name, &args, Some("alice"));
        let message = refused(&outcome);
        assert!(
            message.contains("not enabled"),
            "{name} refusal names the disabled face: {message}"
        );
    }
}

#[test]
fn policy_without_a_spawn_contract_is_a_load_error() {
    let policy = "version = 1\n\n[[tools]]\nname = \"flow_status\"\n";
    let error = PtyService::from_toml(policy).err().expect("load fails");
    assert!(
        error.contains("pty_spawn"),
        "load error names the missing contract: {error}"
    );
}

#[test]
fn gate_block_creates_nothing() {
    let mut server = server_with(BLOCK_POLICY);
    let outcome = server.call_tool(
        "pty_spawn",
        &spawn_args("printf", &["x\n"], "blocked-spawn control"),
        Some("alice"),
    );
    let message = refused(&outcome);
    assert!(
        message.contains("phlowgard:"),
        "block is the gate's refusal: {message}"
    );
    assert!(
        message.contains("pty-never-granted"),
        "block names the missing effect: {message}"
    );
    // Positive control: nothing was created — the owner's list
    // is empty and the first id was never issued.
    assert!(own_sessions(&mut server, "alice").is_empty());
    let outcome = server.call_tool("pty_read", &json!({"id": "pty-1"}), Some("alice"));
    assert!(tool_error(&outcome).contains("PTY-SESSION-NOT-FOUND"));
}

#[test]
fn cap_contract_blocks_the_second_spawn() {
    let mut server = server_with(CAP_POLICY);
    let first = server.call_tool(
        "pty_spawn",
        &spawn_args("printf", &["one\n"], "cap control: the one allowed spawn"),
        Some("alice"),
    );
    executed(&first);
    let second = server.call_tool(
        "pty_spawn",
        &spawn_args(
            "printf",
            &["two\n"],
            "cap control: the excluded second spawn",
        ),
        Some("alice"),
    );
    let message = refused(&second);
    assert!(
        message.contains("pty-spawned"),
        "second spawn is blocked over the recorded effect: {message}"
    );
    // Exactly one session exists: the allowed spawn, and only it.
    assert_eq!(own_sessions(&mut server, "alice").len(), 1);
}

#[test]
fn allowed_spawn_runs_end_to_end() {
    let mut server = server_with(ALLOW_POLICY);
    let outcome = server.call_tool(
        "pty_spawn",
        &spawn_args(
            "printf",
            &["pty-battery-%s\n", "MARKER"],
            "end-to-end control: printf emits a known marker line",
        ),
        Some("alice"),
    );
    let result = executed(&outcome);
    let session = &result["session"];
    let id = session["id"].as_str().expect("spawn result carries the id");
    assert!(!id.is_empty());
    assert_eq!(session["status"], "running");

    // Positive control: the exact marker text arrives in the
    // buffer, and the child is then observed exited with code 0.
    let id_owned = id.to_string();
    wait_until(&mut server, "marker line in buffer", |server| {
        matching_lines(server, "alice", &id_owned, "pty-battery-MARKER") == 1
    });
    wait_until(&mut server, "exit code 0", |server| {
        own_sessions(server, "alice")
            .first()
            .is_some_and(|s| s["status"] == "exited" && s["exit_code"] == 0)
    });
}

#[test]
fn interactive_session_and_ownership() {
    let mut server = server_with(ALLOW_POLICY);
    let outcome = server.call_tool(
        "pty_spawn",
        &spawn_args("cat", &[], "ownership control: cat echoes written lines"),
        Some("alice"),
    );
    let id = executed(&outcome)["session"]["id"]
        .as_str()
        .expect("spawn result carries the id")
        .to_string();

    let outcome = server.call_tool(
        "pty_write",
        &json!({"id": id, "data": "hello-pty\n"}),
        Some("alice"),
    );
    executed(&outcome);
    wait_until(&mut server, "echoed line", |server| {
        matching_lines(server, "alice", &id, "hello-pty") >= 1
    });

    // Ownership: bob cannot see, read, write, or kill alice's
    // session; foreign and unknown ids refuse identically.
    assert!(own_sessions(&mut server, "bob").is_empty());
    for (name, args) in [
        ("pty_read", json!({"id": id})),
        ("pty_write", json!({"id": id, "data": "intrusion\n"})),
        ("pty_kill", json!({"id": id})),
    ] {
        let outcome = server.call_tool(name, &args, Some("bob"));
        let error = tool_error(&outcome);
        assert!(
            error.contains("PTY-SESSION-NOT-FOUND"),
            "{name} by a non-owner refuses as not-found: {error}"
        );
    }

    // Ctrl-C ends the foreground cat — a real controlling
    // terminal, not a pipe.
    let outcome = server.call_tool(
        "pty_write",
        &json!({"id": id, "data": "\u{3}"}),
        Some("alice"),
    );
    executed(&outcome);
    wait_until(&mut server, "cat exited after ctrl-c", |server| {
        own_sessions(server, "alice")
            .first()
            .is_some_and(|s| s["status"] != "running")
    });

    // The owner can still clean up; afterwards her list is empty.
    let outcome = server.call_tool(
        "pty_kill",
        &json!({"id": id, "cleanup": true}),
        Some("alice"),
    );
    executed(&outcome);
    assert!(own_sessions(&mut server, "alice").is_empty());
}

#[test]
fn kill_removes_the_process() {
    let mut server = server_with(ALLOW_POLICY);
    let outcome = server.call_tool(
        "pty_spawn",
        &spawn_args("sleep", &["60"], "kill control: a long sleep to terminate"),
        Some("alice"),
    );
    let session = executed(&outcome)["session"].clone();
    let id = session["id"].as_str().expect("id").to_string();
    let pid = session["pid"].as_u64().expect("pid");

    let outcome = server.call_tool(
        "pty_kill",
        &json!({"id": id, "cleanup": true}),
        Some("alice"),
    );
    let killed = executed(&outcome);
    assert_eq!(killed["session"]["status"], "killed");
    // Positive control: the pid is really gone.
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "killed child pid {pid} still present in /proc"
    );
}

#[test]
fn unidentified_caller_is_refused() {
    let mut server = server_with(ALLOW_POLICY);
    let outcome = server.call_tool("pty_list", &json!({}), None);
    assert!(refused(&outcome).contains("identified"));
    let outcome = server.call_tool(
        "pty_spawn",
        &spawn_args("true", &[], "anonymous control"),
        None,
    );
    assert!(refused(&outcome).contains("identified"));
    // And the anonymous spawn attempt created nothing anyone
    // can see.
    assert!(own_sessions(&mut server, "alice").is_empty());
}
