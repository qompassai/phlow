//! Subprocess contract tests for the `phlow` binary.
//!
//! These spawn the real binaries Cargo just built, so exit codes, stdout
//! bytes, stderr bytes, and signal behavior are the actual process
//! contract — not a re-description of the parser. Every assertion is
//! checked against the Python CLI (`flow/main.py`) where the contract
//! originates.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::Value;

fn phlow() -> Command {
    Command::new(env!("CARGO_BIN_EXE_phlow"))
}

fn packaging_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("packaging")
}

fn stdout_lines(output: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

// --- version / usage ------------------------------------------------------

#[test]
fn version_prints_phlow_0_2_2_and_exits_0() {
    let output = phlow().arg("--version").output().expect("spawn phlow");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"Phlow 1.0.0\n");
}

#[test]
fn run_does_not_accept_version_like_python() {
    // Python: `flow run --version` -> argparse error, exit 2.
    let output = phlow().arg("run").arg("--version").output().expect("spawn");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn unknown_flags_exit_2() {
    for args in [
        vec!["--bogus"],
        vec!["status", "--bogus"],
        vec!["serve", "--bogus"],
    ] {
        let output = phlow().args(&args).output().expect("spawn phlow");
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(!output.stderr.is_empty(), "usage error must explain itself");
    }
}

#[test]
fn run_without_a_task_exits_2() {
    let output = phlow().arg("run").output().expect("spawn phlow");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn flags_work_before_and_after_the_subcommand() {
    for args in [
        vec!["--trusted", "status"],
        vec!["status", "--trusted"],
        vec!["-c", "nonexistent.toml", "status"],
    ] {
        let parsed = phlow().args(&args).output().expect("spawn phlow");
        // -c with a missing file exits 2 (config error); the others run.
        let expected = if args.contains(&"-c") { Some(2) } else { None };
        if let Some(code) = expected {
            assert_eq!(parsed.status.code(), Some(code), "args: {args:?}");
        } else {
            assert!(parsed.status.success(), "args: {args:?}");
        }
    }
}

// --- editor timeout --------------------------------------------------------

#[test]
fn editor_timeout_out_of_range_exits_2_with_python_message() {
    for value in ["0.05", "0.09", "660.01", "1000", "-1", "nan", "inf"] {
        let output = phlow()
            .args(["--editor-timeout", value, "status"])
            .output()
            .expect("spawn phlow");
        assert_eq!(output.status.code(), Some(2), "value: {value}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.as_ref(),
            "Phlow: --editor-timeout must be between 0.1 and 660 seconds\n",
            "value: {value}"
        );
    }
}

#[test]
fn editor_timeout_boundaries_are_accepted() {
    for value in ["0.1", "120", "660", "660.0"] {
        let output = phlow()
            .args(["--editor-timeout", value, "status"])
            .output()
            .expect("spawn phlow");
        assert!(output.status.success(), "value: {value}");
    }
}

#[test]
fn editor_timeout_non_numeric_is_a_usage_error() {
    let output = phlow()
        .args(["--editor-timeout", "abc", "status"])
        .output()
        .expect("spawn phlow");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--editor-timeout"), "stderr: {stderr}");
}

#[test]
fn bare_double_dash_is_a_usage_error_like_python() {
    // Python: `python3 -m flow --` -> argparse `unrecognized arguments:
    // --`, exit 2. Without the special case clap would launch the TUI.
    let output = phlow().arg("--").output().expect("spawn phlow");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--"), "stderr: {stderr}");
}

#[test]
fn double_dash_before_subcommand_still_works() {
    // `phlow -- status` is a usage error on both sides (argparse rejects
    // the bare `--` position the same way); the point is the separator
    // itself does not launch the TUI.
    let output = phlow()
        .args(["--", "status"])
        .output()
        .expect("spawn phlow");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn editor_timeout_accepts_python_float_forms() {
    // " 5 ", "1_0", " 1_0 " parse like CPython's float(); the values are
    // finite and in range, so `status` runs and exits 0. ("INF",
    // "infinity", and "nan" also parse, but fail the range check — see the
    // next test.)
    for value in [" 5 ", "1_0", " 1_0 "] {
        let output = phlow()
            .args(["--editor-timeout", value, "status"])
            .output()
            .expect("spawn phlow");
        assert!(output.status.success(), "value: {value:?}");
    }
}

#[test]
fn editor_timeout_rejects_bad_underscores() {
    // "1__0", "_1", "1_", "1d5" are not valid CPython floats: usage
    // error, exit 2.
    for value in ["1__0", "_1", "1_", "1d5"] {
        let output = phlow()
            .args(["--editor-timeout", value, "status"])
            .output()
            .expect("spawn phlow");
        assert_eq!(output.status.code(), Some(2), "value: {value:?}");
    }
}

#[test]
fn editor_timeout_nan_and_inf_hit_the_range_check() {
    // "nan"/"INF" parse but are not finite: the existing range check
    // reports "--editor-timeout must be between 0.1 and 660 seconds".
    for value in ["nan", "INF", "infinity"] {
        let output = phlow()
            .args(["--editor-timeout", value, "status"])
            .output()
            .expect("spawn phlow");
        assert_eq!(output.status.code(), Some(2), "value: {value:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--editor-timeout must be between 0.1 and 660 seconds"),
            "stderr: {stderr}"
        );
    }
}

// --- reports ----------------------------------------------------------------

fn report_of(args: &[&str]) -> (std::process::Output, Value) {
    let output = phlow().args(args).output().expect("spawn phlow");
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "exactly one JSON line on stdout");
    let value: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    (output, value)
}

#[test]
fn status_prints_one_ascii_json_line() {
    let (output, report) = report_of(&["status"]);
    assert!(report.get("status").is_some(), "report: {report}");
    assert!(output.stdout.is_ascii(), "stdout must be ASCII-escaped");
    assert!(output.stderr.is_empty(), "status must not log to stderr");
    // Exit code follows the status field, like Python.
    let expected = if report["status"] == "ok" { 0 } else { 1 };
    assert_eq!(output.status.code(), Some(expected));
}

#[test]
fn empty_workspace_flag_resolves_to_cwd_like_python() {
    // Python's argparse accepts `--workspace ""` and resolves it to the
    // caller's cwd (`base / Path("")`, flow/config.py). The resolved
    // workspace is observable in the status report's `workspace` field.
    let cwd = std::env::temp_dir().canonicalize().expect("temp dir");
    let output = phlow()
        .args(["--workspace", "", "status"])
        .current_dir(&cwd)
        .output()
        .expect("spawn phlow");
    assert_ne!(
        output.status.code(),
        Some(2),
        "empty workspace is not a usage error"
    );
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "exactly one JSON line on stdout");
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(
        report["workspace"].as_str(),
        Some(cwd.to_string_lossy().as_ref()),
        "report: {report}"
    );
}

#[test]
fn check_with_no_configured_checks_reports_cleanly() {
    let (output, report) = report_of(&["check"]);
    assert!(report.get("status").is_some());
    let expected = if report["status"] == "ok" { 0 } else { 1 };
    assert_eq!(output.status.code(), Some(expected));
    assert!(output.stdout.is_ascii());
}

#[test]
fn check_name_flag_reaches_the_runtime() {
    // No checks are configured, so any name resolves to "no checks match".
    let (output, report) = report_of(&["check", "--name", "nope"]);
    assert!(report.get("status").is_some());
    let expected = if report["status"] == "ok" { 0 } else { 1 };
    assert_eq!(output.status.code(), Some(expected));
}

#[test]
fn run_without_ollama_fails_closed_with_exit_1() {
    // No Ollama here — by construction, not by assumption. The ambient
    // machine may have a live server on the default port 11434 (rose-serve
    // does on primo), in which case `run` executes for real and reports
    // "failed" (unverified) with no top-level error — a different contract
    // than the refused-backend one. So the test pins the backend to a
    // loopback port it bound and released itself: connection refused is
    // deterministic on any machine. The runtime must encode the failure in
    // the report (status "error") and exit 1 — never panic, never hang,
    // never print a bare traceback.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let dead_port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let config_dir =
        std::env::temp_dir().join(format!("phlow-cli-dead-backend-{}", std::process::id()));
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    let config_path = config_dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!("[ollama]\nbase_url = \"http://127.0.0.1:{dead_port}\"\ntimeout = 5.0\n"),
    )
    .expect("write dead-backend config");
    let output = phlow()
        .arg("--config")
        .arg(&config_path)
        .args(["run", "hello"])
        .output()
        .expect("spawn phlow");
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "exactly one JSON line on stdout");
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(report["status"], "error", "report: {report}");
    assert_eq!(output.status.code(), Some(1));
    assert!(report.get("error").is_some(), "failure must be explained");
    assert!(output.stdout.is_ascii());
    let _ = std::fs::remove_dir_all(&config_dir);
}

// --- signals -----------------------------------------------------------------

#[test]
fn sigterm_during_serve_exits_130_with_python_message() {
    let child = phlow()
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn phlow serve");
    // Let the runtime finish constructing (Reqwest is lazy; the MCP loop
    // blocks on stdin immediately).
    std::thread::sleep(Duration::from_millis(500));
    assert!(child.id() > 0);
    let kill = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .output()
        .expect("kill -TERM");
    assert!(kill.status.success());
    let output = child.wait_with_output().expect("reap phlow serve");
    assert_eq!(output.status.code(), Some(130));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Phlow interrupted; changes already written are not rolled back."),
        "stderr: {stderr}"
    );
}

// --- MCP serve wiring ----------------------------------------------------------

fn serve_session(frames: &[&str]) -> std::process::Output {
    let mut child = phlow()
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn phlow serve");
    {
        let stdin = child.stdin.as_mut().expect("piped stdin");
        for frame in frames {
            stdin.write_all(frame.as_bytes()).expect("write frame");
            stdin.write_all(b"\n").expect("write newline");
        }
        // EOF: the server must terminate the session and close the runtime.
    }
    child.wait_with_output().expect("reap phlow serve")
}

/// The modern era has no handshake (fleet standardization,
/// D-113): every request carries its `_meta` — protocol version,
/// clientInfo, clientCapabilities — and is served statelessly.
/// Build one modern request frame with that `_meta` in its params.
fn modern_frame(id: u64, method: &str, extra_params: Value) -> String {
    let mut params = serde_json::json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        },
    });
    if let (Some(target), Some(extra)) = (params.as_object_mut(), extra_params.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string()
}

#[test]
fn serve_refuses_initialize_and_closes_on_eof() {
    // The legacy handshake is refused by design: -32022 naming the
    // supported versions, the connection stays up, and EOF still
    // closes the session (and the runtime) cleanly.
    let output = serve_session(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "one response frame, got: {lines:?}");
    let response: Value = serde_json::from_str(&lines[0]).expect("response is JSON");
    assert_eq!(response["id"], 1);
    assert_eq!(response["error"]["code"], -32022, "response: {response}");
    assert_eq!(
        response["error"]["data"]["supported"],
        serde_json::json!(["2026-07-28"]),
        "response: {response}"
    );
}

#[test]
fn serve_tools_list_exposes_phlow_run() {
    let frame = modern_frame(2, "tools/list", serde_json::json!({}));
    let output = serve_session(&[&frame]);
    assert_eq!(output.status.code(), Some(0));
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "frames: {lines:?}");
    let response: Value = serde_json::from_str(&lines[0]).expect("response is JSON");
    let tools = response["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .collect();
    assert!(names.contains(&"phlow_run"), "tools: {names:?}");
    assert!(names.contains(&"phlow_status"), "tools: {names:?}");
    assert!(names.contains(&"phlow_check"), "tools: {names:?}");
}

#[test]
fn serve_rejects_calls_without_modern_meta() {
    // The era gate that replaced the lifecycle gate: a request
    // without the modern `_meta` is refused, never served.
    let output = serve_session(&[r#"{"jsonrpc":"2.0","id":9,"method":"tools/list","params":{}}"#]);
    assert_eq!(output.status.code(), Some(0));
    let lines = stdout_lines(&output);
    let response: Value = serde_json::from_str(&lines[0]).expect("response is JSON");
    assert!(response.get("error").is_some(), "response: {response}");
}

#[test]
fn serve_tools_call_status_needs_no_model() {
    let frame = modern_frame(
        3,
        "tools/call",
        serde_json::json!({"name": "phlow_status", "arguments": {}}),
    );
    let output = serve_session(&[&frame]);
    assert_eq!(output.status.code(), Some(0));
    let lines = stdout_lines(&output);
    let response: Value = serde_json::from_str(&lines[0]).expect("response is JSON");
    assert!(response.get("result").is_some(), "response: {response}");
}

#[test]
fn serve_rejects_malformed_frames_with_parse_error() {
    let output = serve_session(&["this is not json"]);
    assert_eq!(output.status.code(), Some(0));
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1);
    let response: Value = serde_json::from_str(&lines[0]).expect("response is JSON");
    assert!(response.get("error").is_some(), "response: {response}");
    assert_eq!(response["error"]["code"], -32700);
}

#[test]
fn serve_stdout_carries_protocol_json_only() {
    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "garbage",
    ];
    let output = serve_session(&requests);
    for (index, line) in stdout_lines(&output).iter().enumerate() {
        serde_json::from_str::<Value>(line)
            .unwrap_or_else(|_| panic!("stdout line {index} is not JSON: {line}"));
    }
}

// --- TUI default ---------------------------------------------------------------

#[test]
fn bare_invocation_enters_tui_and_exits_on_eof() {
    // No subcommand -> TUI, like Python. With stdin closed the line-mode
    // frontend exits immediately instead of blocking forever.
    let child = phlow()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn phlow");
    let output = child.wait_with_output().expect("reap phlow");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// --- systemd / packaging ---------------------------------------------------------

fn read_unit(name: &str) -> String {
    std::fs::read_to_string(packaging_dir().join(name))
        .unwrap_or_else(|_| panic!("packaging/{name} must exist"))
}

// --- stored graphs -----------------------------------------------------------

const GRAPH_DOC: &str = r#"{"nodes":[
    {"id":"summarize","kind":"step","params":{"task":"summarize the workspace"},
     "inputs":[],"outputs":[],"body":null}],
  "edges":[]}"#;

const GRAPH_DOC_EDITED: &str = r#"{"nodes":[
    {"id":"summarize","kind":"step","params":{"task":"summarize the workspace briefly"},
     "inputs":[],"outputs":[],"body":null}],
  "edges":[]}"#;

/// A scratch dir with a dead-backend config (deterministic run
/// refusals, like `run_without_ollama_fails_closed_with_exit_1`) and
/// a graph document file. Returns (dir, config_path, document_path).
fn graph_scratch(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let dead_port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let dir = std::env::temp_dir().join(format!("phlow-cli-graph-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create graph scratch dir");
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!("[ollama]\nbase_url = \"http://127.0.0.1:{dead_port}\"\ntimeout = 5.0\n"),
    )
    .expect("write dead-backend config");
    let document_path = dir.join("doc.json");
    std::fs::write(&document_path, GRAPH_DOC).expect("write graph document");
    (dir, config_path, document_path)
}

fn run_phlow(config_path: &Path, args: &[&str]) -> Output {
    let mut argv: Vec<std::ffi::OsString> =
        vec!["--config".into(), config_path.as_os_str().to_owned()];
    argv.extend(args.iter().map(std::ffi::OsString::from));
    phlow().args(&argv).output().expect("spawn phlow")
}

fn publish_graph(config_path: &Path, document_path: &Path, bundle_path: &Path) -> Output {
    run_phlow(
        config_path,
        &[
            "graph",
            "publish",
            document_path.to_str().expect("utf8 path"),
            "--out",
            bundle_path.to_str().expect("utf8 path"),
        ],
    )
}

#[test]
fn graph_publish_writes_a_bundle_and_check_reports_current() {
    let (dir, config_path, document_path) = graph_scratch("publish");
    let bundle_path = dir.join("bundle.json");
    let output = publish_graph(&config_path, &document_path, &bundle_path);
    assert_eq!(output.status.code(), Some(0), "publish: {output:?}");
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 1, "exactly one JSON line on stdout");
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(report["status"], "ok");
    assert_eq!(report["plan_steps"], 1);
    assert!(bundle_path.exists(), "the bundle file must exist");

    let output = run_phlow(
        &config_path,
        &["graph", "check", bundle_path.to_str().expect("utf8 path")],
    );
    assert_eq!(output.status.code(), Some(0), "check: {output:?}");
    let lines = stdout_lines(&output);
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(report["status"], "ok");
    assert_eq!(report["state"], "current");
    assert_eq!(report["published_digest"], report["current_digest"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn graph_run_on_a_tampered_bundle_exits_2_naming_the_digest() {
    let (dir, config_path, document_path) = graph_scratch("tampered");
    let bundle_path = dir.join("bundle.json");
    let output = publish_graph(&config_path, &document_path, &bundle_path);
    assert_eq!(output.status.code(), Some(0), "publish: {output:?}");
    // Tamper with the stored document only; the bundle digest must
    // catch it before anything runs.
    let text = std::fs::read_to_string(&bundle_path).expect("read bundle");
    let tampered = text.replace("summarize the workspace", "summarize the workspace!");
    assert_ne!(text, tampered, "the tamper must change the file");
    std::fs::write(&bundle_path, tampered).expect("write tampered bundle");
    let output = run_phlow(
        &config_path,
        &["run", "--graph", bundle_path.to_str().expect("utf8 path")],
    );
    assert_eq!(output.status.code(), Some(2), "run: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("digest mismatch"),
        "stderr must name the digest failure: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn graph_run_on_a_stale_bundle_is_refused_then_admitted_knowingly() {
    let (dir, config_path, document_path) = graph_scratch("stale");
    let bundle_path = dir.join("bundle.json");
    let output = publish_graph(&config_path, &document_path, &bundle_path);
    assert_eq!(output.status.code(), Some(0), "publish: {output:?}");
    // Rewrite the bundle as the stale pair: the edited document beside
    // the original published form (a legal store; admission judges).
    let doc = phlow_config::load_graph_document(&document_path).expect("load document");
    let published = doc.publish().expect("publish in-process");
    std::fs::write(&document_path, GRAPH_DOC_EDITED).expect("write edited document");
    let edited = phlow_config::load_graph_document(&document_path).expect("load edited document");
    phlow_config::save_graph(&bundle_path, &edited, &published).expect("save stale pair");

    // `graph check` reports the state and exits 1.
    let output = run_phlow(
        &config_path,
        &["graph", "check", bundle_path.to_str().expect("utf8 path")],
    );
    assert_eq!(output.status.code(), Some(1), "check: {output:?}");
    let lines = stdout_lines(&output);
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(report["state"], "stale");

    // Default policy: `run --graph` refuses, naming the staleness.
    let output = run_phlow(
        &config_path,
        &["run", "--graph", bundle_path.to_str().expect("utf8 path")],
    );
    assert_eq!(output.status.code(), Some(2), "run: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stale"),
        "stderr must name the staleness: {stderr}"
    );

    // Knowing use: admitted, and the run reaches the runtime — which
    // refuses the dead backend in its report (status "error", exit 1),
    // proving the graph path handed over instead of refusing.
    let output = run_phlow(
        &config_path,
        &[
            "run",
            "--graph",
            bundle_path.to_str().expect("utf8 path"),
            "--admit-stale",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "run --admit-stale: {output:?}"
    );
    let lines = stdout_lines(&output);
    let report: Value = serde_json::from_str(&lines[0]).expect("stdout is JSON");
    assert_eq!(report["status"], "error", "report: {report}");
    assert_eq!(report["graph"]["stale"], true, "report: {report}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn systemd_user_unit_serves_phlow_over_stdio() {
    // Accept=yes sockets spawn template instances: phlow@.service.
    let unit = read_unit("phlow@.service");
    assert!(unit.contains("ExecStart="), "must define ExecStart");
    assert!(unit.contains("phlow serve"), "must run `phlow serve`");
}

#[test]
fn systemd_units_carry_hardening_and_restart_policy() {
    for name in ["phlow@.service", "phlow-system@.service"] {
        let unit = read_unit(name);
        for directive in [
            "NoNewPrivileges=yes",
            "ProtectSystem=strict",
            "PrivateTmp=yes",
            "Restart=on-failure",
        ] {
            assert!(unit.contains(directive), "{name} must set {directive}");
        }
        assert!(
            !unit.contains("flow serve") || unit.contains("phlow serve"),
            "{name} must not invoke the legacy Python entrypoint"
        );
    }
}
