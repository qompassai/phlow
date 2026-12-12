//! Two-party elicitation proof: a scripted MCP server that
//! answers `server/discover` at the modern era and then, inside
//! a `tools/call`, sends `elicitation/create` back to phlow's
//! client. The tool result echoes what the server received, so
//! each test reads the whole round trip — advertisement,
//! governance, presentation, answer — from the server's side of
//! the wire, and the decide() round-trip from the responder's
//! trajectory log.
//!
//! Cases: form accept (gate allows, presenter answers), form
//! decline by gate block (presenter never reached), form
//! decline and cancel by the presenter, URL accept on explicit
//! confirmation only, URL decline without it, and the plain
//! client advertising no elicitation capability at all.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phlow_mcp::{
    ElicitationPresenter, ElicitationPrompt, GovernedResponder, McpClient, McpServerConfig,
    PresenterOutcome,
};
use phlow_phlowgard::Event;
use serde_json::{Value, json};

/// Policy declaring the test destination with public readers:
/// a clean trajectory may answer.
const POLICY_ALLOW: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]

[[destinations]]
name = "server:fake"
readers = ["public"]
"#;

/// The destination is never declared: the gate fails closed.
const POLICY_BLOCK: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]
"#;

/// A presenter with one scripted outcome, recording how often
/// it was reached.
struct ScriptedPresenter {
    outcome: PresenterOutcome,
    seen: Mutex<Vec<String>>,
}

impl ScriptedPresenter {
    fn new(outcome: PresenterOutcome) -> Arc<ScriptedPresenter> {
        Arc::new(ScriptedPresenter {
            outcome,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen_count(&self) -> usize {
        self.seen.lock().expect("seen").len()
    }
}

impl ElicitationPresenter for ScriptedPresenter {
    fn present(&self, prompt: &ElicitationPrompt) -> PresenterOutcome {
        self.seen
            .lock()
            .expect("seen")
            .push(prompt.message().to_string());
        self.outcome.clone()
    }
}

fn governed(policy: &str, presenter: &Arc<ScriptedPresenter>) -> Arc<GovernedResponder> {
    let presenter_dyn: Arc<dyn ElicitationPresenter> = Arc::clone(presenter) as _;
    Arc::new(
        GovernedResponder::from_toml(policy, "server:fake".to_string(), presenter_dyn)
            .expect("policy loads"),
    )
}

/// The message-kind sequence in a responder's trajectory log:
/// the decide() round-trip, distilled.
fn message_kinds(responder: &GovernedResponder) -> Vec<&'static str> {
    responder
        .events()
        .iter()
        .filter_map(|event| match event {
            Event::MessageProposed { .. } => Some("proposed"),
            Event::MessageAllowed { .. } => Some("allowed"),
            Event::MessageBlocked { .. } => Some("blocked"),
            _ => None,
        })
        .collect()
}

/// A scripted fake MCP server (python3) that elicits from its
/// client in the middle of a tool call.
fn fake_server_config(dir: &Path) -> McpServerConfig {
    let script = dir.join("eliciting_mcp.py");
    std::fs::write(
        &script,
        r#"
import json, sys

discover_raw = ""

def send(payload):
    sys.stdout.write(json.dumps(payload) + "\n")
    sys.stdout.flush()

def result_for(req, result):
    send({"jsonrpc": "2.0", "id": req["id"], "result": result})

def elicit(params):
    send({"jsonrpc": "2.0", "id": "srv-elicit-1",
          "method": "elicitation/create", "params": params})
    for line in sys.stdin:
        msg = json.loads(line)
        if msg.get("id") == "srv-elicit-1":
            if "error" in msg:
                return {"action": "error", "content": None}
            result = msg.get("result") or {}
            return {"action": result.get("action"),
                    "content": result.get("content")}
    return {"action": "no-response", "content": None}

for line in sys.stdin:
    req = json.loads(line)
    method = req.get("method")
    if "id" not in req:
        continue
    if method == "server/discover":
        discover_raw = line
        result_for(req, {"resultType": "complete",
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "instructions": "fake",
            "ttlMs": 3600000, "cacheScope": "public",
            "_meta": {"io.modelcontextprotocol/serverInfo":
                      {"name": "fake", "version": "0"}}})
    elif method == "tools/list":
        result_for(req, {"resultType": "complete",
            "tools": [{"name": "elicit_demo", "description": "fake",
                       "inputSchema": {"type": "object",
                           "properties": {"case": {"type": "string"}}}}]})
    elif method == "tools/call":
        case = (req.get("params") or {}).get("arguments", {}).get("case")
        if case == "form":
            outcome = elicit({"mode": "form",
                "message": "Please provide your details",
                "requestedSchema": {"type": "object",
                    "properties": {"name": {"type": "string"},
                                   "subscribe": {"type": "boolean"}},
                    "required": ["name"]}})
        elif case == "url":
            outcome = elicit({"mode": "url",
                "message": "Complete the consent flow",
                "url": "https://example.test/consent",
                "elicitationId": "el-1"})
        else:
            outcome = {"action": "none", "content": None}
        outcome["saw_elicitation"] = "elicitation" in discover_raw
        result_for(req, {"resultType": "complete",
            "content": [{"type": "text", "text": json.dumps(outcome)}],
            "isError": False})
    else:
        send({"jsonrpc": "2.0", "id": req["id"],
              "error": {"code": -32601, "message": "Method not found"}})
"#,
    )
    .unwrap();
    McpServerConfig {
        name: "fake".to_string(),
        command: "python3".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: Vec::new(),
    }
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("phlow-elicit-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn call_case(client: &mut McpClient, case: &str) -> Value {
    client
        .call_tool(
            "elicit_demo",
            json!({"case": case}),
            Duration::from_secs(30),
        )
        .expect("tool call completes")
}

#[test]
fn validation_form_elicitation_accepts_through_decide() {
    let dir = test_dir("form-accept");
    let presenter = ScriptedPresenter::new(PresenterOutcome::Answered(Some(
        json!({"name": "Ada", "subscribe": true}),
    )));
    let responder = governed(POLICY_ALLOW, &presenter);
    let mut client = McpClient::connect_with_responder(
        &fake_server_config(&dir),
        "phlow-test",
        responder.clone(),
    )
    .expect("connect");
    let value = call_case(&mut client, "form");
    assert_eq!(value["action"], json!("accept"));
    assert_eq!(value["content"]["name"], json!("Ada"));
    assert_eq!(value["content"]["subscribe"], json!(true));
    // The capability was advertised at discover.
    assert_eq!(value["saw_elicitation"], json!(true));
    // The decide() round-trip: proposed, then allowed.
    assert_eq!(message_kinds(&responder), vec!["proposed", "allowed"]);
    assert_eq!(presenter.seen_count(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn adversarial_gate_block_declines_before_the_presenter() {
    let dir = test_dir("form-block");
    let presenter =
        ScriptedPresenter::new(PresenterOutcome::Answered(Some(json!({"name": "Ada"}))));
    let responder = governed(POLICY_BLOCK, &presenter);
    let mut client = McpClient::connect_with_responder(
        &fake_server_config(&dir),
        "phlow-test",
        responder.clone(),
    )
    .expect("connect");
    let value = call_case(&mut client, "form");
    assert_eq!(value["action"], json!("decline"));
    assert_eq!(message_kinds(&responder), vec!["proposed", "blocked"]);
    // A blocked act is never presented for answering.
    assert_eq!(presenter.seen_count(), 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn validation_presenter_decline_and_cancel_reach_the_server() {
    let dir = test_dir("form-decline");
    let presenter = ScriptedPresenter::new(PresenterOutcome::Declined);
    let responder = governed(POLICY_ALLOW, &presenter);
    let mut client =
        McpClient::connect_with_responder(&fake_server_config(&dir), "phlow-test", responder)
            .expect("connect");
    let value = call_case(&mut client, "form");
    assert_eq!(value["action"], json!("decline"));
    drop(client);

    let dir = test_dir("form-cancel");
    let presenter = ScriptedPresenter::new(PresenterOutcome::Cancelled);
    let responder = governed(POLICY_ALLOW, &presenter);
    let mut client =
        McpClient::connect_with_responder(&fake_server_config(&dir), "phlow-test", responder)
            .expect("connect");
    let value = call_case(&mut client, "form");
    assert_eq!(value["action"], json!("cancel"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn validation_url_elicitation_accepts_on_explicit_confirmation() {
    let dir = test_dir("url-accept");
    let presenter = ScriptedPresenter::new(PresenterOutcome::Answered(None));
    let responder = governed(POLICY_ALLOW, &presenter);
    let mut client = McpClient::connect_with_responder(
        &fake_server_config(&dir),
        "phlow-test",
        responder.clone(),
    )
    .expect("connect");
    let value = call_case(&mut client, "url");
    assert_eq!(value["action"], json!("accept"));
    // URL acceptance carries no content payload.
    assert_eq!(value["content"], Value::Null);
    assert_eq!(message_kinds(&responder), vec!["proposed", "allowed"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn adversarial_url_elicitation_declines_without_confirmation() {
    let dir = test_dir("url-decline");
    let presenter = ScriptedPresenter::new(PresenterOutcome::Declined);
    let responder = governed(POLICY_ALLOW, &presenter);
    let mut client =
        McpClient::connect_with_responder(&fake_server_config(&dir), "phlow-test", responder)
            .expect("connect");
    let value = call_case(&mut client, "url");
    assert_eq!(value["action"], json!("decline"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn adversarial_plain_connect_advertises_no_elicitation() {
    let dir = test_dir("plain");
    let mut client = McpClient::connect(&fake_server_config(&dir), "phlow-test").expect("connect");
    let value = call_case(&mut client, "form");
    // No capability was advertised, and the handler's default
    // declines the ask.
    assert_eq!(value["saw_elicitation"], json!(false));
    assert_eq!(value["action"], json!("decline"));
    std::fs::remove_dir_all(&dir).ok();
}
