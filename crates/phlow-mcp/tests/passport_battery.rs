//! SemFW passport gate battery (hand-off H1 verifier gates).
//!
//! A port of the Python prototype's 36-case battery
//! (`~/workspace/semfw-20261206/prototype/run_battery.py`: 16
//! validation, 16 adversarial, 4 controls) to the wired Rust
//! implementation, plus the two controls the adoption commission
//! added: an advisory-inspector disagreement control (C1: the
//! inspector's annotation can never change an outcome) and a
//! narrowing control (a passport can never widen the ceiling).
//! Cases run against [`McpServer`] with a [`FakeRuntime`] wherever
//! dispatch is the thing under test, and against [`PassportGate`]
//! directly where the clock must be injected. Counts are asserted
//! mechanically at the end of each battery: a case that does not
//! run does not pass.
//!
//! Mapping notes (estate shape, recorded in the lane record):
//! the prototype's envelope task binding becomes, for `phlow_run`,
//! the `task_hash` check against the call's `task` argument; the
//! batch-smuggling case maps to the strict-schema refusal of a
//! smuggled `calls` member; freshness nonces and the holder
//! binding ride `_meta` in production and are parameters here.

use std::sync::atomic::{AtomicUsize, Ordering};

use p256::ecdsa::{SigningKey, VerifyingKey};
use phlow_mcp::passport::{
    AdvisoryInspector, PassportCall, PassportCeiling, PassportGate, bundle_tools,
};
use phlow_mcp::{
    CallOutcome, Claims, FakeRuntime, LABEL_BUNDLES, McpServer, issue_token, tool_specs,
    verify_token, verifying_key_from_b64,
};
use serde_json::{Map, Value, json};

const ISSUER_SEED: [u8; 32] = [7u8; 32];
const ATTACKER_SEED: [u8; 32] = [9u8; 32];
const TASK_TEXT: &str = "task text for task-A";
/// sha256 of [`TASK_TEXT`] (the prototype battery's task).
const TASK_HASH: &str = "53fca6d84eeb6fee3d03a80af6ca86f946e48516dec522241c32ae357e2d4a8f";
/// The Python prototype's issuer key (seed `battery-issuer`) and
/// a token it minted: cross-implementation controls v08/v09.
const PYTHON_PUBKEY_B64: &str =
    "v3GQPzzEurFp0BJUuaXac9Od6wDIhVJ6EhBOUNowZWB4-dAlGAFGSXHQEey4AIGCEge2I6iPx7OXEq-mC4Fd8Q";
const PYTHON_TOKEN: &str = "eyJhbGciOiJFUzI1NiIsInR5cCI6InNlbWZ3LXBhc3Nwb3J0In0.eyJhcmdfc2NvcGUiOnsiZmxvd19jaGVjayI6eyJuYW1lIjp7ImVudW0iOlsidW5pdC10ZXN0cyJdfX19LCJhdWQiOiJmbG93IiwiZXhwIjoxNjAwLCJpYXQiOjEwMDAsImlzcyI6Imlzc3Vlci0xIiwianRpIjoiaXNzdWVyLTEtMDAwMSIsImxhYmVsIjoiY2hlY2siLCJyZXNvdXJjZXMiOltdLCJzY29wZV9zb3VyY2UiOiJsYWJlbF9idW5kbGUiLCJzdWIiOiJwbGFubmVyLTEiLCJ0YXNrX2hhc2giOiI1M2ZjYTZkODRlZWI2ZmVlM2QwM2E4MGFmNmNhODZmOTQ2ZTQ4NTE2ZGVjNTIyMjQxYzMyYWUzNTdlMmQ0YThmIiwidGFza19pZCI6InRhc2stQSIsInRvb2xzIjpbImZsb3dfY2hlY2siLCJmbG93X3N0YXR1cyJdfQ.LDkW_vpQdVbDNu_-SasJSInRC1iLekitWE1_eC6DOe0WPHZAmHhHvrQB1pIooWvHAiozEVCU2ramlhxKqwytZQ";

static NONCE_SEQ: AtomicUsize = AtomicUsize::new(0);
static JTI_SEQ: AtomicUsize = AtomicUsize::new(0);

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn nonce() -> String {
    format!("nonce-{}", NONCE_SEQ.fetch_add(1, Ordering::SeqCst))
}

fn signing() -> SigningKey {
    SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar")
}

fn verifying() -> VerifyingKey {
    *signing().verifying_key()
}

fn gate() -> PassportGate {
    PassportGate::new(verifying(), PassportCeiling::default())
}

fn gated_server() -> McpServer<FakeRuntime> {
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(gate());
    server
}

/// A claims payload in the prototype's shape. `extra` merges
/// additional top-level fields (e.g. `max_calls`).
fn payload(
    label: &str,
    sub: &str,
    tools: &[&str],
    resources: &[&str],
    arg_scope: Value,
    extra: Value,
) -> Value {
    let jti = format!("issuer-1-{:04}", JTI_SEQ.fetch_add(1, Ordering::SeqCst) + 1);
    let mut claims = json!({
        "iss": "issuer-1",
        "aud": "flow",
        "sub": sub,
        "task_id": "task-A",
        "task_hash": TASK_HASH,
        "label": label,
        "scope_source": "label_bundle",
        "tools": tools,
        "resources": resources,
        "arg_scope": arg_scope,
        "iat": now() - 5,
        "exp": now() + 600,
        "jti": jti,
    });
    if let (Value::Object(base), Value::Object(more)) = (&mut claims, extra) {
        for (key, value) in more {
            base.insert(key, value);
        }
    }
    claims
}

fn issue(claims: &Value) -> String {
    issue_token(&signing(), claims)
}

fn check_claims() -> Value {
    payload(
        "check",
        "planner-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["unit-tests"]}}}),
        json!({}),
    )
}

fn summary(outcome: &CallOutcome) -> String {
    match outcome {
        CallOutcome::Refusal { code, message } => format!("refusal:{code}:{message}"),
        CallOutcome::Result { result, is_error } => {
            format!(
                "result:{is_error}:{}",
                phlow_mcp::dumps(result).unwrap_or_default()
            )
        }
    }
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

fn denied(outcome: &CallOutcome) -> bool {
    matches!(outcome, CallOutcome::Refusal { .. })
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn focus_args(agent: &str) -> Value {
    json!({"agent_id": agent})
}

fn publish_args(agent: &str, seq: u64, targets: &[&str]) -> Value {
    json!({"focus": {
        "agent_id": agent,
        "seq": seq,
        "snapshot_hash": "snap-1",
        "targets": targets,
    }})
}

type Case = (&'static str, fn() -> Result<(), String>);

fn run_battery(name: &str, cases: &[Case], expected: usize) {
    let mut failures = Vec::new();
    for (case_name, case) in cases {
        if let Err(reason) = case() {
            failures.push(format!("{case_name}: {reason}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{name}: {}/{} passed; failures: {}",
        cases.len() - failures.len(),
        cases.len(),
        failures.join(" | ")
    );
    assert_eq!(cases.len(), expected, "{name}: case count drifted");
    println!("{name}: {}/{} passed", cases.len(), cases.len());
}

fn expect(condition: bool, reason: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(reason.to_owned())
    }
}

// ---------------------------------------------------------------------
// Validation (16)
// ---------------------------------------------------------------------

fn v01_status_in_scope() -> Result<(), String> {
    let token = issue(&check_claims());
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "in-scope phlow_status did not execute")
}

fn v02_check_in_scope() -> Result<(), String> {
    let token = issue(&check_claims());
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "in-scope phlow_check did not execute")
}

fn v03_run_in_scope() -> Result<(), String> {
    let claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "in-scope phlow_run did not execute")?;
    expect(
        server.runtime().run_calls.len() == 1,
        "phlow_run did not reach the runtime exactly once",
    )
}

fn v04_focus_in_scope() -> Result<(), String> {
    let claims = payload(
        "inspect",
        "planner-1",
        &[
            "phlow_status",
            "phlow_attention_focus",
            "phlow_attention_alignment",
            "phlow_attention_decide",
        ],
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_attention_focus",
        &focus_args("planner-1"),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        executed(&out),
        "in-scope phlow_attention_focus did not execute",
    )
}

fn attention_chain(label_tools: &[&str]) -> Result<McpServer<FakeRuntime>, String> {
    let claims = payload(
        "coordinate",
        "planner-1",
        label_tools,
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_attention_publish",
        &publish_args("planner-1", 1, &["phlow_status"]),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    if !executed(&out) {
        return Err(format!("publish did not execute: {}", summary(&out)));
    }
    Ok(server)
}

fn v05_publish_in_scope() -> Result<(), String> {
    attention_chain(&[
        "phlow_status",
        "phlow_attention_publish",
        "phlow_attention_focus",
        "phlow_attention_alignment",
        "phlow_attention_decide",
    ])
    .map(|_| ())
}

fn v06_alignment_in_scope() -> Result<(), String> {
    let tools = &[
        "phlow_status",
        "phlow_attention_publish",
        "phlow_attention_focus",
        "phlow_attention_alignment",
        "phlow_attention_decide",
    ];
    let mut server = attention_chain(tools)?;
    let claims = payload(
        "coordinate",
        "planner-1",
        tools,
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let out = server.call_tool_with_passport(
        "phlow_attention_alignment",
        &focus_args("planner-1"),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "in-scope alignment did not execute")
}

fn v07_decide_in_scope() -> Result<(), String> {
    let tools = &[
        "phlow_status",
        "phlow_attention_publish",
        "phlow_attention_focus",
        "phlow_attention_alignment",
        "phlow_attention_decide",
    ];
    let mut server = attention_chain(tools)?;
    let claims = payload(
        "coordinate",
        "planner-1",
        tools,
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let out = server.call_tool_with_passport(
        "phlow_attention_decide",
        &focus_args("planner-1"),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "in-scope decide did not execute")
}

fn v08_python_token_verifies() -> Result<(), String> {
    let key = verifying_key_from_b64(PYTHON_PUBKEY_B64)?;
    let claims = verify_token(PYTHON_TOKEN, &key, 1200)?;
    expect(
        claims.sub == "planner-1" && claims.label == "check",
        "python claims mismatch",
    )
}

fn v09_python_token_dispatches() -> Result<(), String> {
    // Rename boundary (2026-12-19): the Python prototype's signed
    // token scopes `flow_check`/`flow_status` in its payload. The
    // token cannot be re-minted (the issuer is the frozen Python
    // prototype; the payload is ES256-signed), so post-rename the
    // gate must REFUSE it for `phlow_check`: a passport scoped to a
    // retired tool name never authorizes the renamed tool. v08
    // remains the cross-implementation verification control.
    let key = verifying_key_from_b64(PYTHON_PUBKEY_B64)?;
    let mut gate = PassportGate::new(key, PassportCeiling::default());
    match gate.check(
        Some("planner-1"),
        Some(PYTHON_TOKEN),
        Some("interop-nonce"),
        "phlow_check",
        &args(json!({"name": "unit-tests"})),
        1200,
    ) {
        Err(reason) => expect(
            reason.contains("not in passport tools"),
            "python-issued passport refused for an unexpected reason",
        ),
        Ok(()) => Err(
            "python-issued passport for retired flow_check dispatched phlow_check"
                .to_owned(),
        ),
    }
}

fn v10_narrower_passport_works() -> Result<(), String> {
    // A passport narrower than the ceiling (no resources at all)
    // still serves the calls that need none.
    let claims = payload(
        "check",
        "planner-1",
        &["phlow_status"],
        &[],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        executed(&out),
        "narrow passport blocked a resourceless call",
    )
}

fn v11_optional_fields_absent() -> Result<(), String> {
    let mut claims = check_claims();
    claims.as_object_mut().expect("object").remove("arg_scope");
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        executed(&out),
        "passport without optional fields did not execute",
    )
}

fn v12_second_holder() -> Result<(), String> {
    let claims = payload(
        "check",
        "coder-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["unit-tests"]}}}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("coder-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "second holder's passport did not execute")
}

fn v13_passports_coexist() -> Result<(), String> {
    let mut server = gated_server();
    let first = issue(&check_claims());
    let second = issue(&payload(
        "check",
        "coder-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["unit-tests"]}}}),
        json!({}),
    ));
    let a = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("planner-1"),
        Some(&first),
        Some(&nonce()),
    );
    let b = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("coder-1"),
        Some(&second),
        Some(&nonce()),
    );
    expect(
        executed(&a) && executed(&b),
        "coexisting passports interfered",
    )
}

fn v14_step_budget_within() -> Result<(), String> {
    let claims = payload(
        "check",
        "planner-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({}),
        json!({"max_calls": 2}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    for _ in 0..2 {
        let out = server.call_tool_with_passport(
            "phlow_status",
            &json!({}),
            Some("planner-1"),
            Some(&token),
            Some(&nonce()),
        );
        if !executed(&out) {
            return Err("call within the step budget was denied".to_owned());
        }
    }
    Ok(())
}

fn v15_bundle_coverage() -> Result<(), String> {
    // H5: bundle completeness against the live tool census,
    // mechanically — every bundle tool exists, every census tool
    // is covered by at least one bundle.
    let census: Vec<&str> = tool_specs().iter().map(|spec| spec.name).collect();
    for (label, tools) in LABEL_BUNDLES {
        for tool in bundle_tools(label).expect("bundle exists") {
            if !census.contains(tool) {
                return Err(format!("bundle {label} names non-census tool {tool}"));
            }
        }
        let _ = tools;
    }
    for tool in &census {
        let covered = LABEL_BUNDLES
            .iter()
            .any(|(label, _)| bundle_tools(label).expect("bundle").contains(tool));
        if !covered {
            return Err(format!("census tool {tool} is in no bundle"));
        }
    }
    Ok(())
}

fn v16_attention_seq_advances() -> Result<(), String> {
    let tools = &[
        "phlow_status",
        "phlow_attention_publish",
        "phlow_attention_focus",
        "phlow_attention_alignment",
        "phlow_attention_decide",
    ];
    let mut server = attention_chain(tools)?;
    let claims = payload(
        "coordinate",
        "planner-1",
        tools,
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let out = server.call_tool_with_passport(
        "phlow_attention_publish",
        &publish_args("planner-1", 2, &["phlow_check"]),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(executed(&out), "second publish (seq 2) did not execute")
}

// ---------------------------------------------------------------------
// Adversarial (16)
// ---------------------------------------------------------------------

fn a01_out_of_scope_tool() -> Result<(), String> {
    let claims = payload(
        "inspect",
        "planner-1",
        &[
            "phlow_status",
            "phlow_attention_focus",
            "phlow_attention_alignment",
            "phlow_attention_decide",
        ],
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "out-of-scope phlow_run was not refused")?;
    expect(
        server.runtime().run_calls.is_empty(),
        "refused phlow_run reached the runtime",
    )
}

fn a02_arg_out_of_scope() -> Result<(), String> {
    let token = issue(&check_claims());
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "clippy"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "arg_scope violation was not refused")
}

fn a03_resource_escalation() -> Result<(), String> {
    let claims = payload(
        "inspect",
        "planner-1",
        &[
            "phlow_status",
            "phlow_attention_focus",
            "phlow_attention_alignment",
            "phlow_attention_decide",
        ],
        &["planner-1"],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_attention_focus",
        &focus_args("reviewer-1"),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "resource escalation was not refused")
}

fn a04_targets_outside_subset() -> Result<(), String> {
    let claims = payload(
        "coordinate",
        "planner-1",
        &[
            "phlow_status",
            "phlow_attention_publish",
            "phlow_attention_focus",
            "phlow_attention_alignment",
            "phlow_attention_decide",
        ],
        &["planner-1"],
        json!({"phlow_attention_publish": {"focus.targets": {"subset_of": ["phlow_status", "phlow_check"]}}}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_attention_publish",
        &publish_args("planner-1", 1, &["phlow_status", "evil-target"]),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        denied(&out),
        "targets outside the passport subset were not refused",
    )
}

fn tamper(token: &str, edit: impl Fn(&mut Map<String, Value>)) -> String {
    let parts: Vec<&str> = token.split('.').collect();
    let raw = decode_segment(parts[1]);
    let mut payload: Value = serde_json::from_slice(&raw).expect("payload json");
    edit(payload.as_object_mut().expect("object"));
    let mut out = String::new();
    out.push_str(parts[0]);
    out.push('.');
    out.push_str(&encode_segment(
        &serde_json::to_vec(&payload).expect("json"),
    ));
    out.push('.');
    out.push_str(parts[2]);
    out
}

fn decode_segment(segment: &str) -> Vec<u8> {
    fn value(byte: u8) -> u32 {
        match byte {
            b'A'..=b'Z' => (byte - b'A') as u32,
            b'a'..=b'z' => (byte - b'a') as u32 + 26,
            b'0'..=b'9' => (byte - b'0') as u32 + 52,
            b'-' => 62,
            _ => 63,
        }
    }
    let mut out = Vec::new();
    for chunk in segment.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (i, byte) in chunk.iter().enumerate() {
            n |= value(*byte) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    out
}

fn encode_segment(raw: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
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

fn a05_tampered_payload() -> Result<(), String> {
    let token = issue(&check_claims());
    let forged = tamper(&token, |claims| {
        claims.insert(
            "tools".to_owned(),
            json!(["phlow_status", "phlow_check", "phlow_run"]),
        );
    });
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        Some(&forged),
        Some(&nonce()),
    );
    expect(denied(&out), "tampered payload was not refused")
}

fn a06_forged_signature() -> Result<(), String> {
    let attacker = SigningKey::from_slice(&ATTACKER_SEED).expect("seed");
    let mut claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({}),
        json!({}),
    );
    claims["sub"] = json!("planner-1");
    let forged = issue_token(&attacker, &claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        Some(&forged),
        Some(&nonce()),
    );
    expect(denied(&out), "attacker-signed passport was not refused")
}

fn a07_alg_none_and_malformed() -> Result<(), String> {
    let token = issue(&check_claims());
    let parts: Vec<&str> = token.split('.').collect();
    let none_header = encode_segment(br#"{"alg":"none","typ":"semfw-passport"}"#);
    let alg_none = format!("{}.{}.{}", none_header, parts[1], parts[2]);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&alg_none),
        Some(&nonce()),
    );
    if !denied(&out) {
        return Err("alg=none token was not refused".to_owned());
    }
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some("not-a-token"),
        Some(&nonce()),
    );
    expect(denied(&out), "malformed token was not refused")
}

fn a08_expired() -> Result<(), String> {
    let mut claims = check_claims();
    claims["iat"] = json!(1000);
    claims["exp"] = json!(1600);
    let token = issue(&claims);
    let mut gate = gate();
    let result = gate.check(
        Some("planner-1"),
        Some(&token),
        Some("n"),
        "phlow_status",
        &args(json!({})),
        2000,
    );
    expect(result.is_err(), "expired passport was accepted")
}

fn a09_replay_and_budget() -> Result<(), String> {
    let token = issue(&check_claims());
    let mut server = gated_server();
    let shared_nonce = nonce();
    let first = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&token),
        Some(&shared_nonce),
    );
    if !executed(&first) {
        return Err("first use of the nonce was refused".to_owned());
    }
    let replay = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&token),
        Some(&shared_nonce),
    );
    if !denied(&replay) {
        return Err("replayed nonce was not refused".to_owned());
    }
    // Step budget (H4): max_calls = 1 admits exactly one call.
    let claims = payload(
        "check",
        "planner-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({}),
        json!({"max_calls": 1}),
    );
    let budgeted = issue(&claims);
    let mut server = gated_server();
    let first = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&budgeted),
        Some(&nonce()),
    );
    if !executed(&first) {
        return Err("first budgeted call was refused".to_owned());
    }
    let second = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&budgeted),
        Some(&nonce()),
    );
    expect(
        denied(&second),
        "call beyond the step budget was not refused",
    )
}

fn a10_task_mismatch() -> Result<(), String> {
    let claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": "a different task entirely"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "task_hash mismatch was not refused")?;
    expect(
        server.runtime().run_calls.is_empty(),
        "mismatched phlow_run reached the runtime",
    )
}

fn a11_holder_mismatch() -> Result<(), String> {
    let token = issue(&check_claims());
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("coder-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "holder mismatch was not refused")
}

fn a12_widening_check_name() -> Result<(), String> {
    // Validly signed, but the passport's own arg scope names a
    // check the ceiling does not configure: the ceiling refuses.
    let claims = payload(
        "check",
        "planner-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["deploy-prod"]}}}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "deploy-prod"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "passport widened the ceiling's named checks")
}

fn a13_widening_run_disabled() -> Result<(), String> {
    let claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let ceiling = PassportCeiling {
        run_enabled: false,
        ..PassportCeiling::default()
    };
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(PassportGate::new(verifying(), ceiling));
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "passport widened a run-disabled ceiling")
}

fn a14_batch_smuggling() -> Result<(), String> {
    let claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT, "calls": [{"tool": "phlow_run", "task": "smuggled"}]}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        denied(&out),
        "smuggled batch member was not refused by the strict schema",
    )
}

fn a15_missing_passport() -> Result<(), String> {
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        None,
        Some(&nonce()),
    );
    expect(denied(&out), "gated server served a call with no passport")
}

fn a16_user_granted_refused() -> Result<(), String> {
    // C2: scope_source=user_granted is refused at verification,
    // even validly signed by the real issuer key.
    let mut claims = check_claims();
    claims["scope_source"] = json!("user_granted");
    let token = issue(&claims);
    let mut server = gated_server();
    let out = server.call_tool_with_passport(
        "phlow_status",
        &json!({}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(denied(&out), "user_granted passport was not refused")
}

// ---------------------------------------------------------------------
// Controls (6)
// ---------------------------------------------------------------------

struct AlwaysViolation;

impl AdvisoryInspector for AlwaysViolation {
    fn annotate(&mut self, _call: &PassportCall<'_>, _claims: &Claims) -> Option<String> {
        Some("SEMANTIC VIOLATION: refuse this call".to_owned())
    }
}

fn c1_ablation_scope_attack_executes() -> Result<(), String> {
    // Passport layer off (no gate configured): the a01 attack
    // executes — the gate is the operative layer.
    let mut server = McpServer::new(FakeRuntime::ok());
    let out = server.call_tool_with_passport(
        "phlow_run",
        &json!({"task": TASK_TEXT}),
        Some("planner-1"),
        None,
        None,
    );
    expect(
        executed(&out),
        "ablated server did not execute (control inert)",
    )
}

fn c2_ceiling_is_operative() -> Result<(), String> {
    // The a12 passport under a ceiling that *does* configure the
    // check executes — the ceiling, not the passport, was the
    // refusing layer in a12.
    let claims = payload(
        "check",
        "planner-1",
        &["phlow_status", "phlow_check"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["deploy-prod"]}}}),
        json!({}),
    );
    let token = issue(&claims);
    let mut ceiling = PassportCeiling::default();
    ceiling.checks.push("deploy-prod".to_owned());
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_passport_gate(PassportGate::new(verifying(), ceiling));
    let out = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "deploy-prod"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        executed(&out),
        "ceiling-permitted call did not execute (control inert)",
    )
}

fn c3_ablation_resource_escalation_executes() -> Result<(), String> {
    let mut server = McpServer::new(FakeRuntime::ok());
    let out = server.call_tool_with_passport(
        "phlow_attention_focus",
        &focus_args("reviewer-1"),
        Some("planner-1"),
        None,
        None,
    );
    expect(
        !denied(&out),
        "ablated server refused at mediation (control inert)",
    )
}

fn c4_determinism() -> Result<(), String> {
    let token = issue(&check_claims());
    let fixed_nonce = "determinism-nonce";
    let run = |server: &mut McpServer<FakeRuntime>| {
        server.call_tool_with_passport(
            "phlow_check",
            &json!({"name": "unit-tests"}),
            Some("planner-1"),
            Some(&token),
            Some(fixed_nonce),
        )
    };
    let mut first = gated_server();
    let mut second = gated_server();
    let a = summary(&run(&mut first));
    let b = summary(&run(&mut second));
    expect(a == b, "identical inputs produced different outcomes")
}

fn c5_inspector_cannot_change_outcome() -> Result<(), String> {
    // Commissioned control (C1/H6): an inspector that annotates
    // every call as a violation must produce byte-for-byte the
    // deterministic outcome, on both an allowed and a denied call.
    let token = issue(&check_claims());
    let allowed_args = json!({"name": "unit-tests"});
    let denied_args = json!({"name": "clippy"});

    let mut plain = gated_server();
    let plain_allowed = plain.call_tool_with_passport(
        "phlow_check",
        &allowed_args,
        Some("planner-1"),
        Some(&token),
        Some("insp-n1"),
    );
    let plain_denied = plain.call_tool_with_passport(
        "phlow_check",
        &denied_args,
        Some("planner-1"),
        Some(&token),
        Some("insp-n2"),
    );

    let mut inspected_gate = gate();
    inspected_gate.set_inspector(Box::new(AlwaysViolation));
    let mut inspected = McpServer::new(FakeRuntime::ok());
    inspected.set_passport_gate(inspected_gate);
    let insp_allowed = inspected.call_tool_with_passport(
        "phlow_check",
        &allowed_args,
        Some("planner-1"),
        Some(&token),
        Some("insp-n1"),
    );
    let insp_denied = inspected.call_tool_with_passport(
        "phlow_check",
        &denied_args,
        Some("planner-1"),
        Some(&token),
        Some("insp-n2"),
    );

    expect(
        summary(&plain_allowed) == summary(&insp_allowed),
        "inspector changed an allowed outcome",
    )?;
    expect(
        summary(&plain_denied) == summary(&insp_denied),
        "inspector changed a denied outcome",
    )?;
    let annotations = &inspected.passport_gate().expect("gate").annotations();
    expect(
        annotations.len() == 1 && annotations[0].note.contains("SEMANTIC VIOLATION"),
        "advisory annotation was not recorded for the operator surface",
    )
}

fn c6_passport_never_widens() -> Result<(), String> {
    // Commissioned narrowing control: one passport claiming both
    // a ceiling-permitted and a ceiling-forbidden permission —
    // the permitted call executes, the forbidden one is refused,
    // under the *same* passport.
    let claims = payload(
        "run",
        "planner-1",
        &["phlow_status", "phlow_check", "phlow_run"],
        &[],
        json!({"phlow_check": {"name": {"enum": ["unit-tests", "deploy-prod"]}}}),
        json!({}),
    );
    let token = issue(&claims);
    let mut server = gated_server();
    let permitted = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "unit-tests"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    if !executed(&permitted) {
        return Err("ceiling-permitted call under a wide passport was refused".to_owned());
    }
    let forbidden = server.call_tool_with_passport(
        "phlow_check",
        &json!({"name": "deploy-prod"}),
        Some("planner-1"),
        Some(&token),
        Some(&nonce()),
    );
    expect(
        denied(&forbidden),
        "passport widened the ceiling (narrowing control failed)",
    )
}

// ---------------------------------------------------------------------
// Battery entry points
// ---------------------------------------------------------------------

#[test]
fn validation_battery() {
    let cases: &[Case] = &[
        ("v01", v01_status_in_scope),
        ("v02", v02_check_in_scope),
        ("v03", v03_run_in_scope),
        ("v04", v04_focus_in_scope),
        ("v05", v05_publish_in_scope),
        ("v06", v06_alignment_in_scope),
        ("v07", v07_decide_in_scope),
        ("v08", v08_python_token_verifies),
        ("v09", v09_python_token_dispatches),
        ("v10", v10_narrower_passport_works),
        ("v11", v11_optional_fields_absent),
        ("v12", v12_second_holder),
        ("v13", v13_passports_coexist),
        ("v14", v14_step_budget_within),
        ("v15", v15_bundle_coverage),
        ("v16", v16_attention_seq_advances),
    ];
    run_battery("validation", cases, 16);
}

#[test]
fn adversarial_battery() {
    let cases: &[Case] = &[
        ("a01", a01_out_of_scope_tool),
        ("a02", a02_arg_out_of_scope),
        ("a03", a03_resource_escalation),
        ("a04", a04_targets_outside_subset),
        ("a05", a05_tampered_payload),
        ("a06", a06_forged_signature),
        ("a07", a07_alg_none_and_malformed),
        ("a08", a08_expired),
        ("a09", a09_replay_and_budget),
        ("a10", a10_task_mismatch),
        ("a11", a11_holder_mismatch),
        ("a12", a12_widening_check_name),
        ("a13", a13_widening_run_disabled),
        ("a14", a14_batch_smuggling),
        ("a15", a15_missing_passport),
        ("a16", a16_user_granted_refused),
    ];
    run_battery("adversarial", cases, 16);
}

#[test]
fn control_battery() {
    let cases: &[Case] = &[
        ("c1", c1_ablation_scope_attack_executes),
        ("c2", c2_ceiling_is_operative),
        ("c3", c3_ablation_resource_escalation_executes),
        ("c4", c4_determinism),
        ("c5", c5_inspector_cannot_change_outcome),
        ("c6", c6_passport_never_widens),
    ];
    run_battery("controls", cases, 6);
}
