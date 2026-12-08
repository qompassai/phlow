//! Contract tests for the pty-sessions mechanism. Every test that
//! asserts a behaviour also plants a positive control: a condition that
//! must hold if the mechanism really ran (echoed marker text, a real
//! exit code, a killed pid), so a green run cannot be a no-op.
//!
//! Adoption delta (P1): the output-arrival wait bound is 30 s here,
//! not the intake build's 5-6 s — on primo's shared host the shorter
//! bound starved twice in full-workspace runs (named in
//! ADOPTION-P1.md). The bound changes no assertion.

use phlow_pty::{Manager, SpawnRequest, Status};
use std::time::{Duration, Instant};

fn wait_for<F: Fn() -> bool>(what: &str, timeout: Duration, cond: F) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

fn req(command: &str, args: &[&str], description: &str) -> SpawnRequest {
    SpawnRequest {
        command: command.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        description: description.to_string(),
        ..SpawnRequest::default()
    }
}

#[test]
fn spawn_echo_read_roundtrip() {
    let mgr = Manager::new();
    let info = mgr
        .spawn(&req(
            "printf",
            &["pty-marker-%s\n", "ALPHA"],
            "positive control: printf emits a known marker line",
        ))
        .expect("spawn printf");
    assert_eq!(info.status, Status::Running);
    // Adoption delta control (P1): spawn's own result carries the
    // session id — the adopting server's tool layer returns it as
    // the spawn result's handle, so it must match the listed id.
    assert!(!info.id.is_empty(), "spawn result must carry the id");
    let id = mgr.list()[0].id.clone();
    assert_eq!(info.id, id);

    // Positive control: the exact marker text must arrive in the buffer.
    wait_for("marker line in buffer", Duration::from_secs(30), || {
        let r = mgr
            .read(&id, None, None, Some("pty-marker-ALPHA"), false)
            .unwrap();
        r.total_lines == 1
    });
    // And the child must be observed exited with code 0.
    wait_for("exit code 0", Duration::from_secs(30), || {
        let s = &mgr.list()[0];
        s.status == Status::Exited && s.exit_code == Some(0)
    });
}

#[test]
fn interactive_write_read_and_ctrl_c() {
    let mgr = Manager::new();
    mgr.spawn(&req(
        "cat",
        &[],
        "positive control: cat echoes what pty_write sends",
    ))
    .expect("spawn cat");
    let id = mgr.list()[0].id.clone();

    mgr.write(&id, "hello-pty\n").expect("write line");
    wait_for("echoed line", Duration::from_secs(30), || {
        mgr.read(&id, None, None, Some("hello-pty"), false)
            .map(|r| r.total_lines >= 1)
            .unwrap_or(false)
    });

    // Ctrl-C must terminate the foreground cat (proves a real PTY with a
    // controlling terminal, not a pipe).
    mgr.write(&id, "\u{3}").expect("write ctrl-c");
    wait_for("cat exited after ctrl-c", Duration::from_secs(30), || {
        mgr.list()[0].status != Status::Running
    });
}

#[test]
fn read_paging_and_case_filter() {
    let mgr = Manager::new();
    mgr.spawn(&req(
        "printf",
        &["one\nTwo\nthree\nTWO\n"],
        "paging/filter control",
    ))
    .expect("spawn printf");
    let id = mgr.list()[0].id.clone();
    wait_for("four lines", Duration::from_secs(30), || {
        mgr.read(&id, None, None, None, false)
            .map(|r| r.total_lines == 4)
            .unwrap_or(false)
    });
    let page = mgr.read(&id, Some(1), Some(2), None, false).unwrap();
    assert_eq!(page.lines, vec!["Two".to_string(), "three".to_string()]);
    assert!(page.has_more);
    let ci = mgr.read(&id, None, None, Some("two"), true).unwrap();
    assert_eq!(ci.total_lines, 2);
    let cs = mgr.read(&id, None, None, Some("two"), false).unwrap();
    assert_eq!(cs.total_lines, 0);
}

#[test]
fn kill_terminates_and_marks_status() {
    let mgr = Manager::new();
    mgr.spawn(&req("sleep", &["60"], "kill control"))
        .expect("spawn sleep");
    let id = mgr.list()[0].id.clone();
    let killed = mgr.kill(&id, false).expect("kill");
    assert_eq!(killed.status, Status::Killed);
    // Positive control: the pid is really gone.
    let alive = std::path::Path::new(&format!("/proc/{}/stat", killed.pid)).exists();
    assert!(
        !alive,
        "killed child pid {} still present in /proc",
        killed.pid
    );
    // Writes to a dead session refuse by name.
    let err = mgr.write(&id, "x").unwrap_err();
    assert_eq!(err.code, "PTY-SESSION-NOT-RUNNING");
}

#[test]
fn timeout_marks_timed_out() {
    let mgr = Manager::new();
    let mut r = req("sleep", &["60"], "timeout control");
    r.timeout_seconds = Some(1);
    mgr.spawn(&r).expect("spawn sleep with timeout");
    wait_for("timed out kill", Duration::from_secs(30), || {
        let s = &mgr.list()[0];
        s.timed_out && s.status != Status::Running
    });
}

#[test]
fn refusals_are_named() {
    let mgr = Manager::new();
    assert_eq!(
        mgr.spawn(&req("", &[], "d")).unwrap_err().code,
        "PTY-COMMAND-EMPTY"
    );
    assert_eq!(
        mgr.spawn(&req("true", &[], "")).unwrap_err().code,
        "PTY-DESCRIPTION-REQUIRED"
    );
    let mut bad_dir = req("true", &[], "d");
    bad_dir.workdir = Some("/nonexistent-dir-xyz".to_string());
    assert_eq!(mgr.spawn(&bad_dir).unwrap_err().code, "PTY-WORKDIR-INVALID");
    let mut bad_env = req("true", &[], "d");
    bad_env.env = vec![("BAD=KEY".to_string(), "v".to_string())];
    assert_eq!(mgr.spawn(&bad_env).unwrap_err().code, "PTY-ENV-INVALID");
    assert_eq!(
        mgr.read("pty-999", None, None, None, false)
            .unwrap_err()
            .code,
        "PTY-SESSION-NOT-FOUND"
    );
    assert_eq!(
        mgr.spawn(&req("/nonexistent-program-xyz", &[], "d"))
            .unwrap_err()
            .code,
        "PTY-SPAWN-FAILED"
    );
}

#[test]
fn schemas_are_complete_and_annotated() {
    let schemas = phlow_pty::tool_schemas();
    for name in ["pty_spawn", "pty_write", "pty_read", "pty_list", "pty_kill"] {
        assert!(
            schemas.contains(&format!("\"name\": \"{name}\"")),
            "missing {name}"
        );
    }
    // Every tool carries a full object schema with explicit properties
    // and behaviour annotations (tiger-style Rules 3 and 5).
    assert_eq!(schemas.matches("\"inputSchema\"").count(), 5);
    assert_eq!(schemas.matches("\"properties\"").count(), 5);
    assert_eq!(schemas.matches("\"annotations\"").count(), 5);
    assert!(schemas.contains("\"readOnlyHint\": true"));
    assert!(schemas.contains("\"destructiveHint\": true"));
}
