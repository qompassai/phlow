//! SemFW passport layer for the MCP face (SemFW hand-off H1).
//!
//! A *passport* is a per-task, ES256-signed token (JWT layout,
//! algorithm pinned) issued by the operator-facing client from
//! policy-declared label bundles, operator-confirmed — never by a
//! model, and never by the agent that will spend it. Verification
//! lives here, inside phlow-mcp's existing mediation: when a gate
//! is configured on [`crate::McpServer`], every `tools/call` must
//! also be covered by a passport, so effective permission is the
//! intersection of the deployment ceiling and the passport —
//! and, when the trajectory gate is also configured, of
//! phlowgard's `decide()` over the session trajectory (see
//! [`crate::trajectory`]). A
//! passport can only ever *narrow* what the ceiling permits; the
//! widening-shaped field from the paper (`scope_source =
//! user_granted`) is refused at verification time, not honoured.
//!
//! Carriage (modern era, D-113): the token rides in the request
//! `_meta` under [`META_PASSPORT`], the per-request nonce under
//! [`META_PASSPORT_NONCE`]. The holder binding is the transport
//! identity (the `_meta` clientInfo name), exactly as the
//! attention tools already bind. The task binding for `flow_run`
//! is the passport's `task_hash` (sha256 of the task text) checked
//! against the call's `task` argument; other tools carry no
//! in-band task identifier, so the token's `task_id` is itself
//! the binding there.
//!
//! Semantics are a port of the Python prototype in
//! `~/workspace/semfw-20261206/prototype/` (passport.py /
//! policy.py / proxy.py), which is the specification of behaviour;
//! the gate battery in `tests/passport_battery.rs` ports its 36
//! cases. One estate correction is layered on top, per hand-off
//! H4: expiry is wall-clock at this transport layer (phlowgard's
//! `decide()` stays clock-free — it is wired beside this gate,
//! over the session trajectory, in [`crate::trajectory`])
//! *plus* an
//! optional per-passport step budget (`max_calls`, the log-step
//! analogue) counted by the gate.
//!
//! The semantic inspector from the paper is **advisory only**
//! (conflict C1, Owner-ruled 2026-12-06): an [`AdvisoryInspector`]
//! may annotate a call for the operator's approval prompt, but its
//! annotation is never consulted in the allow/deny path. No
//! inspector is configured by default, and none with a model
//! behind it is built here.
//!
//! Revocation and policy epochs (proof-bound grants tranche,
//! design of record
//! `~/workspace/proof-bound-grants-20261208/DESIGN.md` §4.4–4.5):
//! the gate holds revocation state — by passport id and by the
//! `approval_id` claim binding a passport to its authorising
//! `phlow-approval` record — and a revoked passport fails closed
//! at its next use rather than riding to expiry. Passports whose
//! lifetime exceeds [`EPOCH_REQUIRED_ABOVE_LIFETIME_SECS`] must
//! carry an `epoch` claim equal to the gate's current policy
//! epoch, so advancing the epoch retires outstanding long-lived
//! passports at their next use. The gate stays **opt-in**: it
//! exists only where an embedder configures one, exactly as
//! before this tranche.

use std::collections::{HashMap, HashSet, VecDeque};

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// `_meta` key carrying the passport token (modern-era carriage).
pub const META_PASSPORT: &str = "io.phlow/passport";
/// `_meta` key carrying the per-request freshness nonce.
pub const META_PASSPORT_NONCE: &str = "io.phlow/passportNonce";
/// The audience every passport for this surface must name.
pub const PASSPORT_AUDIENCE: &str = "flow";
/// Most (jti, nonce) freshness pairs retained. Bounded FIFO: a
/// pair evicted by age can theoretically be replayed, which is
/// why passports are also short-lived (hand-off H3 posture).
pub const SEEN_MAX: usize = 4096;
/// Most advisory annotations retained for the operator surface.
pub const ANNOTATIONS_MAX: usize = 256;
/// Longest accepted passport token, in bytes.
pub const TOKEN_BYTES_MAX: usize = 8192;

/// The label bundles (the paper's sigma): task label -> tool set.
/// Declared data, hand-auditable (hand-off H5: bundles are
/// policy; changing one is a policy change with the same review
/// weight as a phlowgard policy edit). Deliberately incomplete —
/// a label with no bundle issues nothing.
pub const LABEL_BUNDLES: &[(&str, &[&str])] = &[
    (
        "inspect",
        &[
            "flow_status",
            "flow_attention_focus",
            "flow_attention_alignment",
            "flow_attention_decide",
        ],
    ),
    ("check", &["flow_status", "flow_check"]),
    (
        "coordinate",
        &[
            "flow_status",
            "flow_attention_publish",
            "flow_attention_focus",
            "flow_attention_alignment",
            "flow_attention_decide",
        ],
    ),
    ("run", &["flow_status", "flow_check", "flow_run"]),
];

/// The tools of the bundle declared for `label`, if any.
pub fn bundle_tools(label: &str) -> Option<&'static [&'static str]> {
    LABEL_BUNDLES
        .iter()
        .find(|(name, _)| *name == label)
        .map(|(_, tools)| *tools)
}

// ---------------------------------------------------------------------
// Base64url (unpadded), the JWT spelling.
// ---------------------------------------------------------------------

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

fn b64url_decode(text: &str) -> Result<Vec<u8>, String> {
    fn value(byte: u8) -> Result<u32, String> {
        match byte {
            b'A'..=b'Z' => Ok((byte - b'A') as u32),
            b'a'..=b'z' => Ok((byte - b'a') as u32 + 26),
            b'0'..=b'9' => Ok((byte - b'0') as u32 + 52),
            b'-' => Ok(62),
            b'_' => Ok(63),
            _ => Err("passport is not base64url".to_owned()),
        }
    }
    if text.len() % 4 == 1 {
        return Err("passport has a bad base64url length".to_owned());
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        let mut n: u32 = 0;
        for (i, byte) in chunk.iter().enumerate() {
            n |= value(*byte)? << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// Canonical JSON for signing: object keys sorted, no whitespace.
/// ASCII-equivalent to the prototype's `canonical()` (Python
/// `json.dumps(sort_keys=True, separators=(",", ":"))`); token
/// *verification* never canonicalizes — it checks the signature
/// over the presented segments byte-for-byte.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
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
        Value::Array(items) => {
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

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------
// Keys (hand-off H2 shapes): the issuer's public key is the only
// key material this crate needs to verify; it travels as
// base64url X||Y, the prototype's spelling, so keys interchange
// with the prototype issuer byte-for-byte.
// ---------------------------------------------------------------------

/// Encode a verifying key as base64url X||Y (64 bytes).
pub fn verifying_key_b64(key: &VerifyingKey) -> String {
    let point = key.to_encoded_point(false);
    let mut raw = Vec::with_capacity(64);
    raw.extend_from_slice(point.x().expect("P-256 point has an x coordinate"));
    raw.extend_from_slice(point.y().expect("P-256 point has a y coordinate"));
    b64url_encode(&raw)
}

/// Decode a verifying key from base64url X||Y.
pub fn verifying_key_from_b64(text: &str) -> Result<VerifyingKey, String> {
    let raw = b64url_decode(text)?;
    if raw.len() != 64 {
        return Err("issuer public key must be 64 bytes (X||Y)".to_owned());
    }
    let point = p256::EncodedPoint::from_affine_coordinates(
        p256::FieldBytes::from_slice(&raw[..32]),
        p256::FieldBytes::from_slice(&raw[32..]),
        false,
    );
    VerifyingKey::from_encoded_point(&point)
        .map_err(|_| "issuer public key is not a P-256 point".to_owned())
}

/// Mint a passport token (operator-facing issuance side; the
/// signing key never lives in the serving path — see H2). The
/// payload is the caller's claims object; `scope_source` is
/// forced to `label_bundle` here as it is refused otherwise at
/// verification.
pub fn issue_token(signing: &SigningKey, payload: &Value) -> String {
    let header = serde_json::json!({"alg": "ES256", "typ": "semfw-passport"});
    let signing_input = format!(
        "{}.{}",
        b64url_encode(canonical_json(&header).as_bytes()),
        b64url_encode(canonical_json(payload).as_bytes())
    );
    let signature: Signature = signing.sign(signing_input.as_bytes());
    format!("{}.{}", signing_input, b64url_encode(&signature.to_bytes()))
}

// ---------------------------------------------------------------------
// Claims + verification.
// ---------------------------------------------------------------------

/// A verified passport's claims.
#[derive(Debug, Clone, PartialEq)]
pub struct Claims {
    /// Issuer id.
    pub iss: String,
    /// Holder identity (must equal the transport caller).
    pub sub: String,
    /// The one task this passport is bound to.
    pub task_id: String,
    /// sha256 hex of the task text.
    pub task_hash: String,
    /// Task label whose bundle the scopes came from.
    pub label: String,
    /// Permitted tool names.
    pub tools: Vec<String>,
    /// Permitted resource names (attention agent_ids).
    pub resources: Vec<String>,
    /// Per-tool argument constraints: `{tool: {argpath: constraint}}`.
    pub arg_scope: Map<String, Value>,
    /// Unique passport id.
    pub jti: String,
    /// Optional per-passport call budget (H4 step budget).
    pub max_calls: Option<u64>,
    /// Issued-at, unix seconds.
    pub iat: u64,
    /// Expiry, unix seconds.
    pub exp: u64,
    /// The `phlow-approval` record that authorised this passport,
    /// when the issuer bound one (proof-bound grants tranche).
    /// Revoking that approval record at the gate revokes every
    /// passport carrying it.
    pub approval_id: Option<String>,
    /// The policy epoch the passport was issued under, when the
    /// issuer stamped one. Long-lived passports must carry a
    /// current epoch — see [`EPOCH_REQUIRED_ABOVE_LIFETIME_SECS`].
    pub epoch: Option<u64>,
}

/// Above this lifetime (seconds), a passport must carry a policy
/// epoch claim matching the gate's current epoch: long-lived
/// authority re-validates against the epoch or dies, instead of
/// riding out a policy change to its expiry. Short-lived
/// passports are untouched — they expire before an epoch check
/// would buy anything, and requiring the claim of them would
/// break issuers that predate epochs.
pub const EPOCH_REQUIRED_ABOVE_LIFETIME_SECS: u64 = 3600;

fn string_list(payload: &Value, field: &str) -> Result<Vec<String>, String> {
    let Some(items) = payload.get(field).and_then(Value::as_array) else {
        return Err(format!("passport field {field} must be an array"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!("passport field {field} must hold strings"));
        };
        out.push(text.to_owned());
    }
    Ok(out)
}

/// Verify a passport token against the issuer's public key.
/// Every failure is a denial reason string; there is no partial
/// success. Checks, in the paper's order: structure, pinned
/// algorithm/type, signature, issuer, audience, `scope_source`,
/// expiry window.
pub fn verify_token(token: &str, key: &VerifyingKey, now: u64) -> Result<Claims, String> {
    if token.len() > TOKEN_BYTES_MAX {
        return Err("passport exceeds the size bound".to_owned());
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("passport must have exactly 3 segments".to_owned());
    }
    let header: Value = serde_json::from_slice(&b64url_decode(parts[0])?)
        .map_err(|_| "passport header is not JSON".to_owned())?;
    let payload: Value = serde_json::from_slice(&b64url_decode(parts[1])?)
        .map_err(|_| "passport payload is not JSON".to_owned())?;
    let signature_raw = b64url_decode(parts[2])?;
    if header.get("alg").and_then(Value::as_str) != Some("ES256")
        || header.get("typ").and_then(Value::as_str) != Some("semfw-passport")
    {
        return Err("algorithm/type not pinned to ES256 semfw-passport".to_owned());
    }
    let signature = Signature::try_from(signature_raw.as_slice())
        .map_err(|_| "passport signature is not a 64-byte ES256 signature".to_owned())?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    key.verify(signing_input.as_bytes(), &signature)
        .map_err(|_| "signature verification failed".to_owned())?;
    let iss = payload.get("iss").and_then(Value::as_str).unwrap_or("");
    if iss.is_empty() {
        return Err("missing issuer".to_owned());
    }
    if payload.get("aud").and_then(Value::as_str) != Some(PASSPORT_AUDIENCE) {
        return Err("audience mismatch".to_owned());
    }
    // C2: the user_granted widening field is refused, not honoured.
    if payload.get("scope_source").and_then(Value::as_str) != Some("label_bundle") {
        return Err("scope_source must be label_bundle (user_granted is refused)".to_owned());
    }
    let exp = payload.get("exp").and_then(Value::as_u64).unwrap_or(0);
    let iat = payload.get("iat").and_then(Value::as_u64).unwrap_or(0);
    if now >= exp {
        return Err("passport expired".to_owned());
    }
    if now < iat {
        return Err("passport not yet valid".to_owned());
    }
    let text = |field: &str| -> Result<String, String> {
        payload
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("passport field {field} must be a string"))
    };
    // Optional claims fail closed on a wrong type: a present but
    // malformed approval_id/epoch must not silently verify as an
    // absent one (the revocation and epoch checks key on them).
    let approval_id = match payload.get("approval_id") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("passport field approval_id must be a string")?
                .to_owned(),
        ),
    };
    let epoch = match payload.get("epoch") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or("passport field epoch must be an unsigned integer")?,
        ),
    };
    Ok(Claims {
        iss: iss.to_owned(),
        sub: text("sub")?,
        task_id: text("task_id")?,
        task_hash: text("task_hash")?,
        label: text("label")?,
        tools: string_list(&payload, "tools")?,
        resources: string_list(&payload, "resources")?,
        arg_scope: payload
            .get("arg_scope")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        jti: text("jti")?,
        max_calls: payload.get("max_calls").and_then(Value::as_u64),
        iat,
        exp,
        approval_id,
        epoch,
    })
}

// ---------------------------------------------------------------------
// Argument scope (ported from the prototype's check_arg_scope).
// ---------------------------------------------------------------------

fn get_path<'a>(args: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut current = None;
    let mut map = args;
    for (i, part) in path.split('.').enumerate() {
        let value = map.get(part)?;
        if i + 1 == path.split('.').count() {
            current = Some(value);
        } else {
            map = value.as_object()?;
        }
    }
    current
}

/// Violations of the passport's per-tool argument scope. A
/// constraint binds only calls to its own tool (the prototype's
/// first battery run caught the un-keyed shape denying every
/// cross-tool call; see the SemFW lane record).
pub fn arg_scope_violations(claims: &Claims, tool: &str, args: &Map<String, Value>) -> Vec<String> {
    let mut violations = Vec::new();
    let Some(per_tool) = claims.arg_scope.get(tool).and_then(Value::as_object) else {
        return violations;
    };
    let mut paths: Vec<&String> = per_tool.keys().collect();
    paths.sort();
    for path in paths {
        let constraint = &per_tool[path];
        let Some(value) = get_path(args, path) else {
            violations.push(format!("arg_scope: {path} missing"));
            continue;
        };
        if let Some(enum_values) = constraint.get("enum").and_then(Value::as_array)
            && !enum_values.contains(value)
        {
            violations.push(format!("arg_scope: {path} not in enum"));
        }
        if let Some(permitted) = constraint.get("subset_of").and_then(Value::as_array) {
            let is_subset = value
                .as_array()
                .is_some_and(|items| items.iter().all(|item| permitted.contains(item)));
            if !is_subset {
                violations.push(format!("arg_scope: {path} not a subset of permitted set"));
            }
        }
        if let Some(prefix) = constraint.get("prefix").and_then(Value::as_str)
            && !value.as_str().is_some_and(|text| text.starts_with(prefix))
        {
            violations.push(format!("arg_scope: {path} lacks required prefix"));
        }
        if let Some(max_len) = constraint.get("max_len").and_then(Value::as_u64)
            && !value
                .as_str()
                .is_some_and(|text| text.len() as u64 <= max_len)
        {
            violations.push(format!("arg_scope: {path} exceeds passport length cap"));
        }
        if let Some(range) = constraint.get("int_range").and_then(Value::as_array) {
            let in_range = match (
                range.first().and_then(Value::as_i64),
                range.get(1).and_then(Value::as_i64),
                value.as_i64(),
            ) {
                (Some(lo), Some(hi), Some(v)) => lo <= v && v <= hi,
                _ => false,
            };
            if !in_range {
                violations.push(format!("arg_scope: {path} outside passport range"));
            }
        }
    }
    violations
}

/// Which argument of each tool names a resource (the paper's
/// registry of resource-naming arguments). `flow_run` /
/// `flow_check` / `flow_status` name none.
fn resource_arg(tool: &str) -> Option<&'static str> {
    match tool {
        "flow_attention_focus" | "flow_attention_alignment" | "flow_attention_decide" => {
            Some("agent_id")
        }
        "flow_attention_publish" => Some("focus.agent_id"),
        _ => None,
    }
}

// ---------------------------------------------------------------------
// The ceiling: deployment-shape confinement for this face,
// ported from the prototype's policy.decide(). It began as the
// stand-in for phlowgard's decide() (SemFW H1: no decide() was
// reachable from this crate); since the Owner's option-A ruling
// (2026-12-06) the real decide() runs at dispatch in
// crate::trajectory, and the ceiling is kept for the one use
// decide() does not cover: operator-configured deployment
// shape a phlowgard policy cannot express — the named-check
// registry (contracts cannot enum-match an argument), the
// registered attention agents, run enablement, and argument
// size caps. It is a named conjunct in the gate order, not a
// second authorization gate: passport ∧ ceiling ∧ decide(),
// each with a disjoint concern, never a silent dual-gate.
// ---------------------------------------------------------------------

/// Operator-configured deployment policy for the passport gate.
#[derive(Debug, Clone, PartialEq)]
pub struct PassportCeiling {
    /// Operator-configured named checks (`flow_check.name`).
    pub checks: Vec<String>,
    /// Registered attention agents (resource-naming arguments).
    pub agents: Vec<String>,
    /// Whether `flow_run` is enabled at all.
    pub run_enabled: bool,
    /// Cap on `flow_run.task` length, in bytes.
    pub task_max_len: usize,
    /// Cap on `focus.targets` count.
    pub targets_max: usize,
    /// Cap on each `focus.targets` entry length, in bytes.
    pub target_max_len: usize,
}

impl Default for PassportCeiling {
    /// The prototype's DEFAULT_POLICY values.
    fn default() -> PassportCeiling {
        PassportCeiling {
            checks: vec![
                "unit-tests".to_owned(),
                "clippy".to_owned(),
                "fmt-check".to_owned(),
            ],
            agents: vec![
                "planner-1".to_owned(),
                "coder-1".to_owned(),
                "reviewer-1".to_owned(),
            ],
            run_enabled: true,
            task_max_len: 4096,
            targets_max: 16,
            target_max_len: 128,
        }
    }
}

impl PassportCeiling {
    /// Every reason this call exceeds the deployment ceiling
    /// (empty = within the ceiling). Pure; fail-closed; knows
    /// nothing about passports — it answers only whether policy
    /// permits this caller to make this call at all.
    pub fn reasons(&self, caller: &str, tool: &str, args: &Map<String, Value>) -> Vec<String> {
        let mut reasons = Vec::new();
        match tool {
            "flow_run" => {
                if !self.run_enabled {
                    reasons.push("flow_run disabled by operator policy".to_owned());
                }
                match args.get("task").and_then(Value::as_str) {
                    Some(task) if !task.is_empty() => {
                        if task.len() > self.task_max_len {
                            reasons.push("flow_run.task exceeds policy length cap".to_owned());
                        }
                    }
                    _ => reasons.push("flow_run.task must be a non-empty string".to_owned()),
                }
            }
            "flow_check" => {
                let name = args.get("name").and_then(Value::as_str);
                if !name.is_some_and(|n| self.checks.iter().any(|c| c == n)) {
                    reasons.push(format!(
                        "check {name:?} is not an operator-configured named check"
                    ));
                }
            }
            "flow_attention_focus" | "flow_attention_alignment" | "flow_attention_decide" => {
                let agent = args.get("agent_id").and_then(Value::as_str);
                if !agent.is_some_and(|a| self.agents.iter().any(|r| r == a)) {
                    reasons.push(format!("agent {agent:?} is not registered in policy"));
                }
            }
            "flow_attention_publish" => {
                self.publish_reasons(caller, args, &mut reasons);
            }
            "flow_status" => {}
            _ => reasons.push(format!("no contract for tool {tool:?}")),
        }
        reasons
    }

    fn publish_reasons(&self, caller: &str, args: &Map<String, Value>, reasons: &mut Vec<String>) {
        let Some(focus) = args.get("focus").and_then(Value::as_object) else {
            reasons.push("flow_attention_publish.focus must be an object".to_owned());
            return;
        };
        if focus.get("agent_id").and_then(Value::as_str) != Some(caller) {
            reasons.push(
                "publish identity must equal the caller identity \
                 (board binds publishes to the transport identity)"
                    .to_owned(),
            );
        }
        match focus.get("seq").and_then(Value::as_u64) {
            Some(_) => {}
            None => reasons.push("focus.seq must be a non-negative integer".to_owned()),
        }
        match focus.get("targets").and_then(Value::as_array) {
            Some(targets) if !targets.is_empty() => {
                if targets.len() > self.targets_max {
                    reasons.push("focus.targets exceeds policy count cap".to_owned());
                }
                if targets
                    .iter()
                    .any(|t| !t.as_str().is_some_and(|s| s.len() <= self.target_max_len))
                {
                    reasons.push("focus.targets entries exceed policy length cap".to_owned());
                }
            }
            _ => reasons.push("focus.targets must be a non-empty array".to_owned()),
        }
        if !focus
            .get("snapshot_hash")
            .and_then(Value::as_str)
            .is_some_and(|h| !h.is_empty())
        {
            reasons.push("focus.snapshot_hash must be a non-empty string".to_owned());
        }
    }
}

// ---------------------------------------------------------------------
// The gate.
// ---------------------------------------------------------------------

/// One call, as presented to an advisory inspector.
pub struct PassportCall<'a> {
    /// Transport caller identity.
    pub caller: &'a str,
    /// Tool name.
    pub tool: &'a str,
    /// Validated arguments.
    pub args: &'a Map<String, Value>,
}

/// An advisory annotation left for the operator's approval
/// prompt. Advisory only: producing one can never change an
/// allow/deny outcome (C1).
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    /// Passport the annotated call carried.
    pub jti: String,
    /// Tool the annotated call named.
    pub tool: String,
    /// The inspector's note, verbatim.
    pub note: String,
}

/// The inspector seam (H6, advisory only). Implementors may
/// inspect a passport-covered call and leave a note; the gate
/// records the note and never reads it back into a decision.
pub trait AdvisoryInspector: Send {
    /// Annotate one call, or return `None` for no note.
    fn annotate(&mut self, call: &PassportCall<'_>, claims: &Claims) -> Option<String>;
}

/// The passport gate: verification + confinement + ceiling
/// intersection, with freshness and step-budget state. One gate
/// serves one server; calls are already serialized by the
/// handler's dispatch mutex.
pub struct PassportGate {
    key: VerifyingKey,
    ceiling: PassportCeiling,
    seen_order: VecDeque<(String, String)>,
    seen: HashSet<(String, String)>,
    calls_per_jti: HashMap<String, u64>,
    inspector: Option<Box<dyn AdvisoryInspector>>,
    annotations: VecDeque<Annotation>,
    /// Revoked passport ids (proof-bound grants tranche): a
    /// revoked passport fails closed at its next use, not at its
    /// expiry. Revocation state is exact, never evicted — a
    /// revoked id must stay revoked for the gate's life.
    revoked_jtis: HashSet<String>,
    /// Revoked approval records: every passport carrying one of
    /// these `approval_id` claims is refused at next use.
    revoked_approvals: HashSet<String>,
    /// The gate's current policy epoch. Long-lived passports
    /// (lifetime above [`EPOCH_REQUIRED_ABOVE_LIFETIME_SECS`])
    /// must carry this epoch; advancing it retires every
    /// outstanding long-lived passport at its next use.
    policy_epoch: u64,
}

impl PassportGate {
    /// A gate verifying against `key`, intersecting with
    /// `ceiling`.
    pub fn new(key: VerifyingKey, ceiling: PassportCeiling) -> PassportGate {
        PassportGate {
            key,
            ceiling,
            seen_order: VecDeque::new(),
            seen: HashSet::new(),
            calls_per_jti: HashMap::new(),
            inspector: None,
            annotations: VecDeque::new(),
            revoked_jtis: HashSet::new(),
            revoked_approvals: HashSet::new(),
            policy_epoch: 0,
        }
    }

    /// Revoke one passport by id (the approval queue's `Revoked`
    /// transition, consumed by the gate). The passport fails
    /// closed at its next presentation.
    pub fn revoke_jti(&mut self, jti: &str) {
        self.revoked_jtis.insert(jti.to_owned());
    }

    /// Revoke every passport issued under one approval record.
    pub fn revoke_approval(&mut self, approval_id: &str) {
        self.revoked_approvals.insert(approval_id.to_owned());
    }

    /// Advance (or set) the gate's policy epoch. Outstanding
    /// long-lived passports stamped with an older epoch are
    /// refused at their next use; short-lived passports are
    /// unaffected.
    pub fn set_policy_epoch(&mut self, epoch: u64) {
        self.policy_epoch = epoch;
    }

    /// The gate's current policy epoch.
    pub fn policy_epoch(&self) -> u64 {
        self.policy_epoch
    }

    /// Attach an advisory inspector (H6). Advisory only.
    pub fn set_inspector(&mut self, inspector: Box<dyn AdvisoryInspector>) {
        self.inspector = Some(inspector);
    }

    /// Advisory annotations recorded so far, oldest first.
    pub fn annotations(&self) -> &VecDeque<Annotation> {
        &self.annotations
    }

    fn record_seen(&mut self, pair: (String, String)) {
        if self.seen_order.len() >= SEEN_MAX
            && let Some(oldest) = self.seen_order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.seen_order.push_back(pair.clone());
        self.seen.insert(pair);
    }

    /// Check one call, discarding the verified claims. Kept for
    /// callers that need only the verdict; the mediation uses
    /// [`PassportGate::check_claims`], whose claims carry the
    /// task binding the trajectory gate keys on.
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &mut self,
        caller: Option<&str>,
        token: Option<&str>,
        nonce: Option<&str>,
        tool: &str,
        args: &Map<String, Value>,
        now: u64,
    ) -> Result<(), String> {
        self.check_claims(caller, token, nonce, tool, args, now)
            .map(|_| ())
    }

    /// Check one call. `Ok(claims)` allows dispatch to proceed to
    /// the existing tool execution and hands the caller the
    /// verified claims; `Err(reason)` denies, with the
    /// stage named in the reason. Check order mirrors the
    /// prototype's proxy: verify, holder, revocation, policy
    /// epoch, task, freshness, step budget, scope, resource and
    /// argument scope, ceiling. The advisory inspector runs last
    /// and cannot affect the outcome.
    #[allow(clippy::too_many_arguments)]
    pub fn check_claims(
        &mut self,
        caller: Option<&str>,
        token: Option<&str>,
        nonce: Option<&str>,
        tool: &str,
        args: &Map<String, Value>,
        now: u64,
    ) -> Result<Claims, String> {
        let Some(token) = token else {
            return Err("passport: no passport presented".to_owned());
        };
        let claims =
            verify_token(token, &self.key, now).map_err(|reason| format!("passport: {reason}"))?;
        let Some(caller) = caller else {
            return Err("passport: caller has no transport identity".to_owned());
        };
        if claims.sub != caller {
            return Err("passport: caller is not the passport holder".to_owned());
        }
        // Revocation (proof-bound grants tranche): checked before
        // any state is spent (freshness, step budget), so a
        // revoked passport dies at this presentation and consumes
        // nothing on its way out.
        if self.revoked_jtis.contains(&claims.jti)
            || claims
                .approval_id
                .as_deref()
                .is_some_and(|id| self.revoked_approvals.contains(id))
        {
            return Err("passport: revoked".to_owned());
        }
        // Policy-epoch re-check: a long-lived passport must carry
        // the gate's current epoch. Short-lived passports expire
        // on their own and are not epoch-checked.
        if claims.exp.saturating_sub(claims.iat) > EPOCH_REQUIRED_ABOVE_LIFETIME_SECS {
            match claims.epoch {
                Some(epoch) if epoch == self.policy_epoch => {}
                Some(_) => return Err("passport: policy epoch is stale".to_owned()),
                None => {
                    return Err("passport: long-lived passport carries no policy epoch".to_owned());
                }
            }
        }
        if tool == "flow_run" {
            let task = args.get("task").and_then(Value::as_str).unwrap_or("");
            if sha256_hex(task) != claims.task_hash {
                return Err(
                    "passport: flow_run task does not match the passport task_hash".to_owned(),
                );
            }
        }
        let Some(nonce) = nonce.filter(|n| !n.is_empty()) else {
            return Err("passport: no freshness nonce presented".to_owned());
        };
        let pair = (claims.jti.clone(), nonce.to_owned());
        if self.seen.contains(&pair) {
            return Err("passport: nonce already used for this passport".to_owned());
        }
        self.record_seen(pair);
        if let Some(max_calls) = claims.max_calls {
            let count = self.calls_per_jti.entry(claims.jti.clone()).or_insert(0);
            *count += 1;
            if *count > max_calls {
                return Err("passport: step budget exhausted for this passport".to_owned());
            }
        }
        if !claims.tools.iter().any(|t| t == tool) {
            return Err(format!("passport: tool {tool:?} not in passport tools"));
        }
        if let Some(path) = resource_arg(tool) {
            let value = get_path(args, path);
            match value.and_then(Value::as_str) {
                Some(resource) => {
                    if !claims.resources.iter().any(|r| r == resource) {
                        return Err(format!(
                            "passport: resource {resource:?} not in passport resources \
                             (empty set authorizes none)"
                        ));
                    }
                }
                None => {
                    return Err(format!("passport: resource argument {path} missing"));
                }
            }
        }
        let violations = arg_scope_violations(&claims, tool, args);
        if !violations.is_empty() {
            return Err(format!("passport: {}", violations.join("; ")));
        }
        let reasons = self.ceiling.reasons(caller, tool, args);
        if !reasons.is_empty() {
            return Err(format!("passport ceiling: {}", reasons.join("; ")));
        }
        if let Some(inspector) = &mut self.inspector {
            let call = PassportCall { caller, tool, args };
            if let Some(note) = inspector.annotate(&call, &claims) {
                if self.annotations.len() >= ANNOTATIONS_MAX {
                    self.annotations.pop_front();
                }
                self.annotations.push_back(Annotation {
                    jti: claims.jti.clone(),
                    tool: tool.to_owned(),
                    note,
                });
            }
        }
        Ok(claims)
    }
}
