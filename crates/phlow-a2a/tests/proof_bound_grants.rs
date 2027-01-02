//! Proof-bound grants tranche battery (design of record:
//! `~/workspace/proof-bound-grants-20261208/DESIGN.md` §4.2, §9
//! increments 1–2; audit of record:
//! `~/workspace/mcp-auth-pattern-audit-20261208/AUDIT.md`).
//!
//! Two properties are on trial here:
//!
//! 1. **Object-level authorisation.** A task belongs to the
//!    caller that created it. Get / list / cancel / resubscribe /
//!    continuation from any other caller answer exactly as if
//!    the task did not exist. (The pre-tranche positive control —
//!    a second caller reading, continuing, and cancelling the
//!    first caller's tasks — is recorded in the tranche record;
//!    case `cross_caller_task_access_is_refused` is its
//!    post-tranche counterpart.)
//! 2. **Step-up grants for acceptance.** With a grant gate
//!    configured, the bearer token alone no longer authorises
//!    accepting a task: a single-use, act-bound, approval-linked
//!    grant must be presented and is spent. The grant layer sits
//!    between schema validation and phlowgard's `decide()` —
//!    case `grant_does_not_widen_a_decide_block` proves a valid
//!    grant cannot carry a send the trajectory gate blocks.
//!
//! Cases are split evenly: validation (the tranche's mechanisms
//! working for their legitimate caller) and adversarial (replay,
//! transplant, cross-caller, revocation, gate-widening attempts).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use phlow_a2a::grant::{
    GRANT_META_KEY, GrantAuditKind, GrantGate, GrantMint, acceptance_act_hash, issue_grant,
};
use phlow_a2a::server::{
    A2aServer, AgentExecutor, ExecCx, OutboundSink, ServerConfig, ServerHandle,
};
use phlow_a2a::types::{
    AgentCapabilities, AgentCard, AgentInterface, AgentSkill, Artifact, Message, Part,
};
use phlow_phlowgard::Policy;

// ---------------------------------------------------------------------
// Test doubles (the wire battery's shapes).

struct GatekeeperExecutor;

impl AgentExecutor for GatekeeperExecutor {
    fn execute(&self, cx: &mut ExecCx, message: &Message) -> Result<Vec<Artifact>, String> {
        let text = message.text_contents().join(" ");
        if text.contains("need:") {
            cx.require_input(Message::agent_text(
                "question-1",
                "which city should the report cover?",
            ));
            return Ok(Vec::new());
        }
        if text.contains("city:") {
            return Ok(vec![Artifact {
                artifact_id: "report".to_string(),
                name: None,
                description: None,
                parts: vec![Part::text(&format!("report for {text}"))],
                extensions: Vec::new(),
                metadata: None,
            }]);
        }
        if text.contains("send-please") {
            return match cx.send_message_gated("external:world", vec![Part::text("the report")]) {
                Ok(_) => Ok(vec![Artifact {
                    artifact_id: "sent".to_string(),
                    name: None,
                    description: None,
                    parts: vec![Part::text("sent")],
                    extensions: Vec::new(),
                    metadata: None,
                }]),
                Err(rejection) => {
                    let plan = serde_json::json!({
                        "reasons": format!("{:?}", rejection.0.reasons),
                        "remedies": format!("{:?}", rejection.0.remedies),
                    });
                    let mut note =
                        Message::agent_text("blocked-1", "the flow gate blocked the send");
                    note.parts.push(Part::data(plan));
                    cx.require_input(note);
                    Ok(Vec::new())
                }
            };
        }
        if text.contains("slow") {
            for _ in 0..300 {
                if cx.is_cancelled() {
                    return Err("cancelled".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            return Ok(Vec::new());
        }
        Ok(vec![Artifact {
            artifact_id: "echo".to_string(),
            name: Some("echo".to_string()),
            description: None,
            parts: vec![Part::text(&format!("echo: {text}"))],
            extensions: Vec::new(),
            metadata: None,
        }])
    }
}

#[derive(Default)]
struct RecordingSink {
    delivered: Mutex<Vec<String>>,
}

impl OutboundSink for RecordingSink {
    fn deliver(&self, destination: &str, _message: &Message) -> Result<(), String> {
        self.delivered
            .lock()
            .map_err(|_| "sink lock poisoned")?
            .push(destination.to_string());
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Helpers.

const AGENT_ID: &str = "grant-test-agent";
const ISSUER_SEED: [u8; 32] = [7u8; 32];

fn signing() -> SigningKey {
    SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar")
}

fn test_card() -> AgentCard {
    AgentCard {
        name: "phlow-grant-test-agent".to_string(),
        description: "test double".to_string(),
        supported_interfaces: vec![AgentInterface {
            url: "http://127.0.0.1:0/".to_string(),
            protocol_binding: "JSONRPC".to_string(),
            protocol_version: "1.0".to_string(),
            tenant: None,
        }],
        provider: None,
        version: "0.1.0".to_string(),
        documentation_url: None,
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            extensions: Vec::new(),
        },
        security_schemes: Default::default(),
        security: Vec::new(),
        default_input_modes: vec!["text/plain".to_string()],
        default_output_modes: vec!["text/plain".to_string()],
        skills: vec![AgentSkill {
            id: "echo".to_string(),
            name: "Echo".to_string(),
            description: "echoes".to_string(),
            tags: Vec::new(),
            examples: Vec::new(),
            input_modes: Vec::new(),
            output_modes: Vec::new(),
        }],
        icon_url: None,
        signatures: Vec::new(),
    }
}

fn token_config() -> ServerConfig {
    let mut config = ServerConfig {
        agent_id: AGENT_ID.to_string(),
        ..ServerConfig::default()
    };
    config
        .tokens
        .insert("tok-alice".to_string(), "alice".to_string());
    config
        .tokens
        .insert("tok-bob".to_string(), "bob".to_string());
    config
}

fn start(config: ServerConfig) -> ServerHandle {
    A2aServer::start(config, test_card(), Arc::new(GatekeeperExecutor)).expect("server starts")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Mint a grant for one exact message, as the operator side
/// would at the approval moment.
fn grant_for(subject: &str, message: &Message, approval_id: &str, jti: &str) -> String {
    let message_value = serde_json::to_value(message).expect("message serializes");
    let act_hash = acceptance_act_hash(AGENT_ID, &message_value);
    issue_grant(
        &signing(),
        &GrantMint {
            iss: "operator-client",
            subject,
            approval_id,
            act_hash: &act_hash,
            jti,
            ttl_secs: 300,
        },
        now(),
    )
    .expect("mint")
}

fn post(
    addr: std::net::SocketAddr,
    token: Option<&str>,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": method, "params": params})
        .to_string();
    let auth = match token {
        Some(token) => format!("authorization: Bearer {token}\r\n"),
        None => String::new(),
    };
    let request = format!(
        "POST / HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\n{auth}content-length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let json_start = response.find("\r\n\r\n").expect("header end") + 4;
    serde_json::from_str(&response[json_start..]).expect("json response")
}

fn send_params(message: &Message, grant: Option<&str>) -> serde_json::Value {
    let metadata = grant.map(|grant| serde_json::json!({ GRANT_META_KEY: grant }));
    serde_json::json!({
        "message": serde_json::to_value(message).expect("message serializes"),
        "metadata": metadata,
    })
}

fn send(
    addr: std::net::SocketAddr,
    token: &str,
    message: &Message,
    grant: Option<&str>,
) -> serde_json::Value {
    post(
        addr,
        Some(token),
        "message/send",
        send_params(message, grant),
    )
}

fn state(response: &serde_json::Value) -> String {
    response["result"]["status"]["state"]
        .as_str()
        .unwrap_or("<none>")
        .to_string()
}

fn error_text(response: &serde_json::Value) -> String {
    response["error"]["message"]
        .as_str()
        .unwrap_or("<no error>")
        .to_string()
}

// ---------------------------------------------------------------------
// Validation.

#[test]
fn valid_grant_accepts_the_task_and_is_spent_with_an_audit_event() {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate.clone());
    let handle = start(config);
    let message = Message::text("v1", "a perfectly ordinary task");
    let grant = grant_for("alice", &message, "apr-test-1", "grant-v1");
    let response = send(handle.addr(), "tok-alice", &message, Some(&grant));
    assert_eq!(state(&response), "TASK_STATE_COMPLETED", "{response}");
    let gate = gate.lock().expect("gate");
    assert!(gate.is_spent("grant-v1"));
    let spent: Vec<_> = gate
        .audit_events()
        .iter()
        .filter(|event| event.kind == GrantAuditKind::Spent)
        .collect();
    assert_eq!(spent.len(), 1);
    assert_eq!(spent[0].approval_id.as_deref(), Some("apr-test-1"));
    assert_eq!(spent[0].subject.as_deref(), Some("alice"));
    handle.stop();
}

#[test]
fn owner_happy_path_without_a_grant_gate() {
    // No grant gate configured: the bearer token still
    // authenticates, and the owner flows work end to end.
    let handle = start(token_config());
    let addr = handle.addr();
    let asked = send(
        addr,
        "tok-alice",
        &Message::text("v2a", "need: a report"),
        None,
    );
    assert_eq!(state(&asked), "TASK_STATE_INPUT_REQUIRED", "{asked}");
    let task_id = asked["result"]["id"].as_str().expect("task id").to_string();

    let fetched = post(
        addr,
        Some("tok-alice"),
        "tasks/get",
        serde_json::json!({"id": task_id}),
    );
    assert_eq!(fetched["result"]["id"].as_str(), Some(task_id.as_str()));

    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    assert_eq!(listed["result"]["tasks"].as_array().map(Vec::len), Some(1));

    let mut follow = Message::text("v2b", "city: Boise");
    follow.task_id = Some(task_id.clone());
    let continued = send(addr, "tok-alice", &follow, None);
    assert_eq!(state(&continued), "TASK_STATE_COMPLETED", "{continued}");

    // A slow task runs on its own thread (the send call blocks
    // until the task ends); Alice cancels it mid-flight.
    let addr2 = addr;
    let slow_thread = std::thread::spawn(move || {
        post(
            addr2,
            Some("tok-alice"),
            "message/send",
            send_params(&Message::text("v2d", "slow job"), None),
        )
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    let slow_id = listed["result"]["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .find(|task| task["status"]["state"] == "TASK_STATE_WORKING")
        .map(|task| task["id"].as_str().expect("id").to_string())
        .expect("a working task");
    let cancelled = post(
        addr,
        Some("tok-alice"),
        "tasks/cancel",
        serde_json::json!({"id": slow_id}),
    );
    assert_eq!(state(&cancelled), "TASK_STATE_CANCELED", "{cancelled}");
    let _ = slow_thread.join();
    handle.stop();
}

#[test]
fn tokenless_loopback_server_keeps_its_open_posture() {
    // No tokens, no grant gate: the pre-tranche loopback posture
    // is unchanged (owner is None, and None matches None).
    let handle = start(ServerConfig::default());
    let addr = handle.addr();
    let sent = post(
        addr,
        None,
        "message/send",
        send_params(&Message::text("v3", "hello"), None),
    );
    assert_eq!(state(&sent), "TASK_STATE_COMPLETED", "{sent}");
    let task_id = sent["result"]["id"].as_str().expect("task id").to_string();
    let fetched = post(addr, None, "tasks/get", serde_json::json!({"id": task_id}));
    assert!(fetched.get("error").is_none(), "{fetched}");
    let listed = post(addr, None, "tasks/list", serde_json::json!({}));
    assert_eq!(listed["result"]["tasks"].as_array().map(Vec::len), Some(1));
    handle.stop();
}

// ---------------------------------------------------------------------
// Adversarial.

#[test]
fn grant_replay_is_refused_and_creates_nothing() {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate);
    let handle = start(config);
    let addr = handle.addr();
    let message = Message::text("a1", "spend me once");
    let grant = grant_for("alice", &message, "apr-test-2", "grant-a1");
    let first = send(addr, "tok-alice", &message, Some(&grant));
    assert_eq!(state(&first), "TASK_STATE_COMPLETED", "{first}");
    // The identical presentation again: same act, same grant —
    // refused as spent, and no second task exists.
    let replay = send(addr, "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&replay).contains("already spent"),
        "replay: {replay}"
    );
    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    assert_eq!(listed["result"]["tasks"].as_array().map(Vec::len), Some(1));
    handle.stop();
}

#[test]
fn grant_transplanted_to_another_act_is_refused_and_not_spent() {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate.clone());
    let handle = start(config);
    let addr = handle.addr();
    let approved = Message::text("a2a", "the approved wording");
    let substituted = Message::text("a2a", "a substituted payload");
    let grant = grant_for("alice", &approved, "apr-test-3", "grant-a2");
    let transplanted = send(addr, "tok-alice", &substituted, Some(&grant));
    assert!(
        error_text(&transplanted).contains("does not cover this act"),
        "transplant: {transplanted}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a2"));
    // The approved act itself still spends: a failed presentation
    // must not deny-of-service the act the operator approved.
    let genuine = send(addr, "tok-alice", &approved, Some(&grant));
    assert_eq!(state(&genuine), "TASK_STATE_COMPLETED", "{genuine}");
    handle.stop();
}

#[test]
fn missing_grant_and_wrong_subject_are_refused() {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate);
    let handle = start(config);
    let addr = handle.addr();
    let message = Message::text("a3", "needs a grant");
    let bare = send(addr, "tok-alice", &message, None);
    assert!(
        error_text(&bare).contains("no grant presented"),
        "bare: {bare}"
    );
    // A grant minted for Bob does not authorise Alice's act, even
    // over the identical message.
    let bobs = grant_for("bob", &message, "apr-test-4", "grant-a3");
    let stolen = send(addr, "tok-alice", &message, Some(&bobs));
    assert!(
        error_text(&stolen).contains("not the grant subject"),
        "stolen: {stolen}"
    );
    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    assert_eq!(listed["result"]["tasks"].as_array().map(Vec::len), Some(0));
    handle.stop();
}

#[test]
fn cross_caller_task_access_is_refused() {
    // The audit's finding, closed: every task-scoped operation
    // from a non-owner answers task-not-found, and the owner's
    // task is untouched by the attempts.
    let handle = start(token_config());
    let addr = handle.addr();
    let asked = send(
        addr,
        "tok-alice",
        &Message::text("a4a", "need: a report"),
        None,
    );
    assert_eq!(state(&asked), "TASK_STATE_INPUT_REQUIRED", "{asked}");
    let task_id = asked["result"]["id"].as_str().expect("task id").to_string();

    let bob_get = post(
        addr,
        Some("tok-bob"),
        "tasks/get",
        serde_json::json!({"id": task_id}),
    );
    assert!(
        error_text(&bob_get).contains("task not found"),
        "bob get: {bob_get}"
    );
    let bob_list = post(addr, Some("tok-bob"), "tasks/list", serde_json::json!({}));
    assert_eq!(
        bob_list["result"]["tasks"].as_array().map(Vec::len),
        Some(0)
    );
    let bob_sub = post(
        addr,
        Some("tok-bob"),
        "tasks/resubscribe",
        serde_json::json!({"id": task_id}),
    );
    assert!(
        error_text(&bob_sub).contains("task not found"),
        "bob resubscribe: {bob_sub}"
    );
    let mut bob_follow = Message::text("a4b", "city: Boise");
    bob_follow.task_id = Some(task_id.clone());
    let bob_continue = send(addr, "tok-bob", &bob_follow, None);
    assert!(
        error_text(&bob_continue).contains("task not found"),
        "bob continue: {bob_continue}"
    );

    // Alice's task is exactly where she left it, and she can
    // still finish it herself.
    let alice_get = post(
        addr,
        Some("tok-alice"),
        "tasks/get",
        serde_json::json!({"id": task_id}),
    );
    assert_eq!(
        state(&alice_get),
        "TASK_STATE_INPUT_REQUIRED",
        "{alice_get}"
    );
    let mut alice_follow = Message::text("a4c", "city: Boise");
    alice_follow.task_id = Some(task_id.clone());
    let finished = send(addr, "tok-alice", &alice_follow, None);
    assert_eq!(state(&finished), "TASK_STATE_COMPLETED", "{finished}");

    // Cancel: Bob cannot cancel Alice's running task; Alice can.
    let addr2 = addr;
    let slow_thread = std::thread::spawn(move || {
        post(
            addr2,
            Some("tok-alice"),
            "message/send",
            send_params(&Message::text("a4d", "slow job"), None),
        )
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    let slow_id = listed["result"]["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .find(|task| task["status"]["state"] == "TASK_STATE_WORKING")
        .map(|task| task["id"].as_str().expect("id").to_string())
        .expect("a working task");
    let bob_cancel = post(
        addr,
        Some("tok-bob"),
        "tasks/cancel",
        serde_json::json!({"id": slow_id}),
    );
    assert!(
        error_text(&bob_cancel).contains("task not found"),
        "bob cancel: {bob_cancel}"
    );
    let still = post(
        addr,
        Some("tok-alice"),
        "tasks/get",
        serde_json::json!({"id": slow_id}),
    );
    assert_eq!(state(&still), "TASK_STATE_WORKING", "{still}");
    let alice_cancel = post(
        addr,
        Some("tok-alice"),
        "tasks/cancel",
        serde_json::json!({"id": slow_id}),
    );
    assert_eq!(
        state(&alice_cancel),
        "TASK_STATE_CANCELED",
        "{alice_cancel}"
    );
    let _ = slow_thread.join();
    handle.stop();
}

const GATE_POLICY: &str = r#"
version = 1

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]

[[destinations]]
name = "external:world"
readers = ["public"]

[[sources]]
name = "agent:bob"
delta = {}
"#;

#[test]
fn grant_does_not_widen_a_decide_block() {
    // Composition: schema → grant → decide(). Alice's grant is
    // valid and is spent — her task is accepted — but her
    // trajectory is unvetted, so the executor's onward send is
    // still blocked by phlowgard and nothing is delivered. Bob,
    // declared in the policy, completes the same shape.
    let policy = Arc::new(Policy::from_toml(GATE_POLICY).expect("policy"));
    let sink = Arc::new(RecordingSink::default());
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.policy = Some(policy);
    config.outbound = Some(sink.clone());
    config.grant_gate = Some(gate);
    let handle = start(config);
    let addr = handle.addr();

    let alice_message = Message::text("a5a", "send-please");
    let alice_grant = grant_for("alice", &alice_message, "apr-test-5", "grant-a5a");
    let alices = send(addr, "tok-alice", &alice_message, Some(&alice_grant));
    assert_eq!(state(&alices), "TASK_STATE_INPUT_REQUIRED", "{alices}");
    assert!(
        sink.delivered.lock().expect("sink").is_empty(),
        "a spent grant must not carry a decide()-blocked send"
    );

    let bob_message = Message::text("a5b", "send-please");
    let bob_grant = grant_for("bob", &bob_message, "apr-test-6", "grant-a5b");
    let bobs = send(addr, "tok-bob", &bob_message, Some(&bob_grant));
    assert_eq!(state(&bobs), "TASK_STATE_COMPLETED", "{bobs}");
    assert_eq!(
        sink.delivered.lock().expect("sink").as_slice(),
        ["external:world"]
    );
    handle.stop();
}

#[test]
fn grant_under_a_revoked_approval_is_refused() {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate.clone());
    let handle = start(config);
    let message = Message::text("a6", "approved, then un-approved");
    let grant = grant_for("alice", &message, "apr-test-7", "grant-a6");
    gate.lock().expect("gate").revoke_approval("apr-test-7");
    let refused = send(handle.addr(), "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&refused).contains("approval revoked"),
        "revoked: {refused}"
    );
    handle.stop();
}
// ---------------------------------------------------------------------
// Adversarial, second wave: the token-shape and trust-anchor
// attacks the tranche battery did not exercise. Every token
// below is refused by the gate's own verification path — the
// code refused these shapes from the start; these cases prove
// it, at the wire, against a real gated server.

// Token crafting (adversarial presentations the minter will not
// produce: foreign audiences, pinned-header violations).

/// Mint a grant whose issuance clock is set by the test, so
/// time-window refusals can be exercised without waiting.
fn grant_issued_at(
    subject: &str,
    message: &Message,
    approval_id: &str,
    jti: &str,
    issued_at: u64,
) -> String {
    let message_value = serde_json::to_value(message).expect("message serializes");
    let act_hash = acceptance_act_hash(AGENT_ID, &message_value);
    issue_grant(
        &signing(),
        &GrantMint {
            iss: "operator-client",
            subject,
            approval_id,
            act_hash: &act_hash,
            jti,
            ttl_secs: 300,
        },
        issued_at,
    )
    .expect("mint")
}

/// The claims a genuine grant for this message would carry,
/// before any adversarial edit.
fn genuine_payload(
    subject: &str,
    message: &Message,
    approval_id: &str,
    jti: &str,
) -> serde_json::Value {
    let message_value = serde_json::to_value(message).expect("message serializes");
    let act_hash = acceptance_act_hash(AGENT_ID, &message_value);
    let issued = now();
    serde_json::json!({
        "iss": "operator-client",
        "sub": subject,
        "aud": "flow-a2a",
        "jti": jti,
        "approval_id": approval_id,
        "act_hash": act_hash,
        "iat": issued,
        "exp": issued + 300,
    })
}

// The token spellings the gate verifies against, duplicated
// test-side (the crate's copies are private): base64url and
// canonical JSON (object keys sorted, no whitespace).
fn b64url_encode(raw: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for chunk in raw.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("string keys serialize"));
                out.push(':');
                out.push_str(&canonical_json(&map[*key]));
            }
            out.push('}');
            out
        }
        serde_json::Value::Array(items) => {
            let mut out = String::from("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).expect("JSON values serialize"),
    }
}

/// Sign a token with an arbitrary header and payload — the
/// presentations the minter will never produce.
fn craft_token(
    signing_key: &SigningKey,
    header: serde_json::Value,
    payload: serde_json::Value,
) -> String {
    let signing_input = format!(
        "{}.{}",
        b64url_encode(canonical_json(&header).as_bytes()),
        b64url_encode(canonical_json(&payload).as_bytes())
    );
    let signature: Signature = signing_key.sign(signing_input.as_bytes());
    format!("{}.{}", signing_input, b64url_encode(&signature.to_bytes()))
}

fn gated_server() -> (Arc<Mutex<GrantGate>>, ServerHandle) {
    let gate = Arc::new(Mutex::new(GrantGate::new(*signing().verifying_key())));
    let mut config = token_config();
    config.grant_gate = Some(gate.clone());
    let handle = start(config);
    (gate, handle)
}

fn task_count(addr: std::net::SocketAddr) -> Option<usize> {
    let listed = post(addr, Some("tok-alice"), "tasks/list", serde_json::json!({}));
    listed["result"]["tasks"].as_array().map(Vec::len)
}

#[test]
fn expired_grant_is_refused_and_creates_nothing() {
    let (gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a7", "approved long ago");
    // Minted 1,000 s ago with a 300 s lifetime: genuinely signed,
    // genuinely bound — and 700 s past its expiry.
    let grant = grant_issued_at("alice", &message, "apr-test-8", "grant-a7", now() - 1_000);
    let refused = send(addr, "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&refused).contains("expired"),
        "expired: {refused}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a7"));
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}

#[test]
fn not_yet_valid_grant_is_refused() {
    let (gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a8", "approved for later");
    // Minted against a clock 600 s ahead: its iat is still in
    // the future at presentation time.
    let grant = grant_issued_at("alice", &message, "apr-test-9", "grant-a8", now() + 600);
    let refused = send(addr, "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&refused).contains("not yet valid"),
        "not yet valid: {refused}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a8"));
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}

#[test]
fn wrong_audience_grant_is_refused() {
    let (gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a9", "an mcp-face grant, transplanted");
    // A genuine signature over genuine claims — except the
    // audience names the MCP face (`flow`), not this one. The
    // A2A gate must refuse the cross-face spend.
    let mut payload = genuine_payload("alice", &message, "apr-test-10", "grant-a9");
    payload["aud"] = serde_json::json!("flow");
    let grant = craft_token(
        &signing(),
        serde_json::json!({"alg": "ES256", "typ": "phlow-grant"}),
        payload,
    );
    let refused = send(addr, "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&refused).contains("audience mismatch"),
        "wrong audience: {refused}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a9"));
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}

#[test]
fn grant_signed_by_another_key_is_refused() {
    let (gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a10", "signed by a stranger");
    // Structurally perfect, minted by the minter itself — but
    // under a key the gate does not trust.
    let stranger = SigningKey::from_slice(&[9u8; 32]).expect("seed is a valid scalar");
    let message_value = serde_json::to_value(&message).expect("message serializes");
    let act_hash = acceptance_act_hash(AGENT_ID, &message_value);
    let grant = issue_grant(
        &stranger,
        &GrantMint {
            iss: "operator-client",
            subject: "alice",
            approval_id: "apr-test-11",
            act_hash: &act_hash,
            jti: "grant-a10",
            ttl_secs: 300,
        },
        now(),
    )
    .expect("mint");
    let refused = send(addr, "tok-alice", &message, Some(&grant));
    assert!(
        error_text(&refused).contains("signature verification failed"),
        "wrong key: {refused}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a10"));
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}

#[test]
fn algorithm_confusion_grants_are_refused() {
    let (gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a11", "algorithm games");
    let payload = genuine_payload("alice", &message, "apr-test-12", "grant-a11");
    // alg=none, with the classic empty signature segment.
    let none_header = serde_json::json!({"alg": "none", "typ": "phlow-grant"});
    let none_token = format!(
        "{}.{}.",
        b64url_encode(canonical_json(&none_header).as_bytes()),
        b64url_encode(canonical_json(&payload).as_bytes())
    );
    let refused = send(addr, "tok-alice", &message, Some(&none_token));
    assert!(
        error_text(&refused).contains("not pinned"),
        "alg none: {refused}"
    );
    // alg=HS256: a symmetric-algorithm substitution attempt,
    // signed or not, dies on the same pin.
    let hs_token = craft_token(
        &signing(),
        serde_json::json!({"alg": "HS256", "typ": "phlow-grant"}),
        payload,
    );
    let refused = send(addr, "tok-alice", &message, Some(&hs_token));
    assert!(
        error_text(&refused).contains("not pinned"),
        "alg HS256: {refused}"
    );
    assert!(!gate.lock().expect("gate").is_spent("grant-a11"));
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}

#[test]
fn malformed_grant_shapes_are_refused() {
    let (_gate, handle) = gated_server();
    let addr = handle.addr();
    let message = Message::text("a12", "broken token shapes");
    // Two segments instead of three.
    let two_segment = send(addr, "tok-alice", &message, Some("abc.def"));
    assert!(
        error_text(&two_segment).contains("exactly 3 segments"),
        "two segments: {two_segment}"
    );
    // A header segment that is not base64url at all.
    let bad_b64 = send(addr, "tok-alice", &message, Some("!.e30.e30"));
    assert!(
        error_text(&bad_b64).contains("base64url"),
        "bad base64: {bad_b64}"
    );
    // A genuinely signed token past the size bound: the refusal
    // fires on size before any parsing.
    let huge_jti = format!("grant-a12-{}", "x".repeat(9_000));
    let payload = genuine_payload("alice", &message, "apr-test-13", &huge_jti);
    let oversized = craft_token(
        &signing(),
        serde_json::json!({"alg": "ES256", "typ": "phlow-grant"}),
        payload,
    );
    let refused = send(addr, "tok-alice", &message, Some(&oversized));
    assert!(
        error_text(&refused).contains("exceeds the size bound"),
        "oversized: {refused}"
    );
    assert_eq!(task_count(addr), Some(0));
    handle.stop();
}
