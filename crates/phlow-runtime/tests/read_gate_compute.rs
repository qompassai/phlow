//! M3 (actionable deny) + M2 (code-mode compute) integration tests.
//!
//! Covers the commissioned cases end-to-end through
//! [`Runtime::call_tool`], against scripted fake transports (no
//! network, no Neovim; the compute cases run real confined
//! `/usr/bin/python3` children, the sandbox of record):
//!
//! 1. an oversize unranged `file_read` denies, naming every
//!    applicable alternative;
//! 2. a ranged `file_read` does not deny and returns the exact
//!    window plus `total_bytes`;
//! 3. a computation over a staged input prints a bounded result;
//! 4. adversarial computations (network socket, outside-path read,
//!    deadline overrun) are refused or contained, with the observed
//!    evidence asserted.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phlow_config::{FlowConfig, LoadOptions, load_config};
use phlow_editor::{CALL_LUA, EditorTransport, SCHEMAS_LUA, TransportError};
use phlow_llm::{LlmError, LlmTransport};
use phlow_runtime::Runtime;
use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Test infrastructure (the pregate.rs pattern)
// ---------------------------------------------------------------------------

/// Unique scratch directory (canonicalized: `/tmp` may be a symlink).
fn testdir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "phlow-read-gate-compute-test-{}-{}-{}",
        std::process::id(),
        name,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("testdir");
    std::fs::canonicalize(&dir).expect("canonical testdir")
}

fn load_test_config(dir: &std::path::Path, toml: &str) -> FlowConfig {
    std::fs::write(dir.join("config.toml"), toml).expect("config.toml");
    load_config(&LoadOptions {
        config_path: Some(dir.join("config.toml")),
        workspace: Some(dir.to_path_buf()),
        trusted: false,
        model: None,
    })
    .expect("test config loads")
}

/// Scripted model transport: `call_tool` never reaches the model, so
/// this only has to exist; it answers a fixed completion if asked.
#[derive(Clone)]
struct FakeLlm {
    script: Arc<Mutex<VecDeque<Result<Value, LlmError>>>>,
}

impl FakeLlm {
    fn new() -> Self {
        FakeLlm {
            script: Arc::new(Mutex::new(VecDeque::new())),
        }
    }
}

impl LlmTransport for FakeLlm {
    fn post_chat(
        &mut self,
        _base_url: &str,
        _payload: &Map<String, Value>,
        _timeout: Duration,
    ) -> Result<Value, LlmError> {
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Ok(json!({"choices": [{"message": {"role": "assistant", "content": "Done."}}]}))
            })
    }

    fn get_tags(&mut self, _base_url: &str, _timeout: Duration) -> Result<Value, LlmError> {
        Ok(json!({"models": []}))
    }
}

/// Scripted editor transport: no editor tools, every call ok.
#[derive(Clone)]
struct FakeEditor {
    shared: Arc<Mutex<HashMap<String, Value>>>,
}

impl FakeEditor {
    fn new() -> Self {
        FakeEditor {
            shared: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl EditorTransport for FakeEditor {
    fn exec(
        &mut self,
        expression: &str,
        args: &[Value],
        _timeout: Duration,
    ) -> Result<Value, TransportError> {
        if expression == SCHEMAS_LUA {
            Ok(json!([]))
        } else if expression == CALL_LUA {
            let name = args.first().and_then(|arg| arg.as_str()).unwrap_or("");
            Ok(self
                .shared
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or(json!({"status": "ok"})))
        } else {
            Err(TransportError::Failed("unexpected expression".to_owned()))
        }
    }

    fn close(&mut self) {}
}

fn runtime(dir: &std::path::Path, toml: &str) -> Runtime<FakeLlm, FakeEditor> {
    let config = load_test_config(dir, toml);
    Runtime::new(config, FakeLlm::new(), FakeEditor::new(), None).expect("runtime builds")
}

const COMPUTE_TOML: &str = "[compute]\nenabled = true\ninterpreter = [\"/usr/bin/python3\"]\ntimeout_ms = 10000\noutput_bytes_max = 16384\n";

fn write_big_file(dir: &std::path::Path, size: usize) {
    std::fs::write(dir.join("big.txt"), vec![b'x'; size]).expect("big file");
}

// ---------------------------------------------------------------------------
// M3 — the actionable deny
// ---------------------------------------------------------------------------

#[test]
fn oversize_unranged_read_denies_with_range_alternative() {
    // Commissioned case 1 (compute disabled): the deny payload names
    // the range alternative, and only that alternative.
    let dir = testdir("deny-range");
    write_big_file(&dir, 40_000);
    let mut rt = runtime(&dir, "");
    let result = rt.call_tool("file_read", &json!({"path": "big.txt"}), "planner");
    assert_eq!(result["status"], "denied");
    assert_eq!(result["kind"], "oversize_unranged_read");
    assert_eq!(result["bytes"], 40_000);
    let alternatives = result["alternatives"].as_array().expect("alternatives");
    assert_eq!(alternatives.len(), 1);
    assert_eq!(alternatives[0]["kind"], "range");
    assert_eq!(alternatives[0]["parameters"]["limit"], 16_384);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oversize_unranged_read_names_compute_when_enabled() {
    // Commissioned case 1 (compute enabled): every applicable
    // alternative is named — range and compute.
    let dir = testdir("deny-compute");
    write_big_file(&dir, 40_000);
    let mut rt = runtime(&dir, COMPUTE_TOML);
    let result = rt.call_tool("file_read", &json!({"path": "big.txt"}), "planner");
    assert_eq!(result["status"], "denied");
    let kinds: Vec<&str> = result["alternatives"]
        .as_array()
        .expect("alternatives")
        .iter()
        .map(|alt| alt["kind"].as_str().expect("kind"))
        .collect();
    assert_eq!(kinds, ["range", "compute"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ranged_read_returns_exact_window_and_total() {
    // Commissioned case 2: a ranged read does not deny; it returns
    // the exact window plus the paging facts.
    let dir = testdir("ranged");
    let content: String = (0..1_000).map(|i| (b'0' + (i % 10) as u8) as char).collect();
    std::fs::write(dir.join("digits.txt"), &content).expect("digits file");
    let mut rt = runtime(&dir, "");
    let page = rt.call_tool(
        "file_read",
        &json!({"path": "digits.txt", "offset": 10, "limit": 25}),
        "planner",
    );
    assert_eq!(page["status"], "ok");
    assert_eq!(page["content"], content[10..35]);
    assert_eq!(page["bytes"], 25);
    assert_eq!(page["total_bytes"], 1_000);
    assert_eq!(page["offset"], 10);
    // The next page continues exactly where the first stopped.
    let page2 = rt.call_tool(
        "file_read",
        &json!({"path": "digits.txt", "offset": 35, "limit": 25}),
        "planner",
    );
    assert_eq!(page2["content"], content[35..60]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn small_and_missing_reads_behave_exactly_as_before() {
    // Validation: a small unranged read is the plain read shape,
    // unchanged by the gate.
    let dir = testdir("small");
    std::fs::write(dir.join("small.txt"), "hello\n").expect("small file");
    let mut rt = runtime(&dir, "");
    let result = rt.call_tool("file_read", &json!({"path": "small.txt"}), "planner");
    assert_eq!(result["status"], "ok");
    assert_eq!(result["content"], "hello\n");
    assert_eq!(result["bytes"], 6);
    // Adversarial: a missing file yields the canonical error, never
    // a deny (the probe abstains; dispatch owns the error).
    let missing = rt.call_tool("file_read", &json!({"path": "nope.txt"}), "planner");
    assert_eq!(missing["status"], "error");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// M2 — the compute surface
// ---------------------------------------------------------------------------

#[test]
fn compute_is_invisible_until_enabled() {
    // Validation: with no [compute] section the tool is in no role's
    // schema and a direct call is refused as unavailable.
    let dir = testdir("disabled");
    let mut rt = runtime(&dir, "");
    let names: Vec<String> = rt
        .schemas("planner")
        .iter()
        .map(|s| s["function"]["name"].as_str().expect("name").to_owned())
        .collect();
    assert!(!names.contains(&"compute".to_owned()));
    let result = rt.call_tool("compute", &json!({"code": "print(1)"}), "planner");
    assert_eq!(result["status"], "error");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compute_runs_over_a_staged_input() {
    // Validation: the computation sees only its named input, staged
    // at its workspace-relative path, and only its print returns.
    let dir = testdir("compute-sum");
    std::fs::write(dir.join("data.txt"), "1 2 3\n").expect("data file");
    let mut rt = runtime(&dir, COMPUTE_TOML);
    let names: Vec<String> = rt
        .schemas("planner")
        .iter()
        .map(|s| s["function"]["name"].as_str().expect("name").to_owned())
        .collect();
    assert!(names.contains(&"compute".to_owned()));
    let result = rt.call_tool(
        "compute",
        &json!({
            "code": "print(sum(int(x) for x in open('data.txt').read().split()))",
            "inputs": ["data.txt"],
        }),
        "planner",
    );
    assert_eq!(result["status"], "ok", "result: {result}");
    assert_eq!(result["stdout"], "6\n");
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["stdout_truncated"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compute_output_is_bounded_by_the_configured_cap() {
    // Commissioned case 3: a computation printing far past the cap
    // returns a result bounded by output_bytes_max, flagged.
    let dir = testdir("compute-cap");
    let toml = "[compute]\nenabled = true\ninterpreter = [\"/usr/bin/python3\"]\ntimeout_ms = 10000\noutput_bytes_max = 1024\n";
    let mut rt = runtime(&dir, toml);
    let result = rt.call_tool(
        "compute",
        &json!({"code": "print('y' * 100000)"}),
        "planner",
    );
    assert_eq!(result["status"], "ok", "result: {result}");
    let stdout = result["stdout"].as_str().expect("stdout");
    assert!(
        stdout.len() <= 1024,
        "stdout is {} bytes, over the 1024 cap",
        stdout.len()
    );
    assert_eq!(result["stdout_truncated"], true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compute_cannot_reach_the_network_or_the_host_filesystem() {
    // Commissioned case 4 (adversarial): escape attempts are refused
    // or contained, with the evidence in the result itself.
    let dir = testdir("compute-escape");
    let mut rt = runtime(&dir, COMPUTE_TOML);
    // An IP socket is denied at creation by the egress filter.
    let net = rt.call_tool(
        "compute",
        &json!({
            "code": "import socket\ntry:\n    socket.create_connection(('127.0.0.1', 9), timeout=2)\n    print('CONNECTED')\nexcept OSError as e:\n    print('REFUSED', e.errno)",
        }),
        "planner",
    );
    assert_eq!(net["status"], "ok", "result: {net}");
    let stdout = net["stdout"].as_str().expect("stdout");
    assert!(stdout.contains("REFUSED"), "stdout: {stdout}");
    assert!(!stdout.contains("CONNECTED"), "stdout: {stdout}");
    // The host filesystem is not there to read: the confined root
    // holds only /usr, /work and the staged inputs.
    let fs = rt.call_tool(
        "compute",
        &json!({"code": "print(open('/etc/passwd').read())"}),
        "planner",
    );
    assert_eq!(fs["status"], "ok", "result: {fs}");
    assert_ne!(fs["exit_code"], 0);
    assert!(
        !fs["stdout"].as_str().expect("stdout").contains("root:"),
        "stdout leaked host content: {fs}"
    );
    // Writes land in the staging directory, never the workspace:
    // after the call the workspace holds no new file.
    let write = rt.call_tool(
        "compute",
        &json!({"code": "open('evil.txt', 'w').write('x')"}),
        "planner",
    );
    assert_eq!(write["status"], "ok", "result: {write}");
    assert!(!dir.join("evil.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compute_deadline_kills_the_process_group() {
    // Commissioned case 4 (adversarial): a computation that runs
    // past its deadline is killed and surfaces as a tool error
    // naming the deadline — the call returns in deadline time, not
    // in the computation's time.
    let dir = testdir("compute-deadline");
    let toml = "[compute]\nenabled = true\ninterpreter = [\"/usr/bin/python3\"]\ntimeout_ms = 500\noutput_bytes_max = 16384\n";
    let mut rt = runtime(&dir, toml);
    let started = std::time::Instant::now();
    let result = rt.call_tool(
        "compute",
        &json!({"code": "import time; time.sleep(30)"}),
        "planner",
    );
    assert_eq!(result["status"], "error", "result: {result}");
    assert!(
        result["error"]
            .as_str()
            .expect("error message")
            .contains("deadline"),
        "error: {result}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the deadline kill took {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
