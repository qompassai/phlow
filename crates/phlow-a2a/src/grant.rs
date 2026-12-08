//! Type-B step-up grants for the A2A face (proof-bound grants
//! tranche, design of record:
//! `~/workspace/proof-bound-grants-20261208/DESIGN.md` §4.2).
//!
//! Plain words: the static bearer token on this face authenticates
//! *who* is calling and nothing more. Authorising one specific act
//! — accepting one specific task — takes a **step-up grant**: a
//! single-use, short-lived, ES256-signed token (JWT layout,
//! algorithm pinned, the passport layer's spelling) minted by the
//! operator side when the operator approves the act through the
//! approval queue, and spent by this server at acceptance.
//!
//! A grant names exactly one act. Its `act_hash` is the SHA-256 of
//! the canonical descriptor of that act — for task acceptance, the
//! receiving agent's id plus the hash of the exact message payload
//! — so a grant minted for one message cannot be spent on another,
//! and any argument substitution after approval fails the hash.
//! The `approval_id` claim ties the grant to the `phlow-approval`
//! record that authorised it: every spend answers *which human
//! approval, over which exact act, spent when, by whom*.
//!
//! Consumption is exact, not approximate: the gate's spent set
//! holds a grant's `jti` for its whole lifetime (entries are pruned
//! only once the grant itself would be expired, when a replay is
//! refused on expiry anyway). This is the deliberate contrast with
//! the passport layer's bounded-FIFO nonce cache — grants are few
//! and short-lived, so exactness is affordable here. A failed
//! verification does **not** spend the grant (a mistyped
//! presentation must not deny-of-service the approved act), but
//! [`FAILED_PRESENTATIONS_BURN`] failed presentations of one `jti`
//! burn it: online guessing at a grant id is bounded.
//!
//! Composition (design §5): the grant layer sits between strict
//! schema validation and phlowgard's `decide()`. A spent grant
//! authorises the acceptance it names and nothing else — the
//! task's trajectory gate still decides every gated send inside
//! the run, and a grant never widens it.
//!
//! Every lifecycle event the gate decides — spent, refused,
//! burned — is appended to a bounded audit log ([`GrantGate::
//! audit_events`]); an act with no spend event in the log was not
//! authorised by a grant.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `params.metadata` key carrying the grant token on
/// `message/send`.
pub const GRANT_META_KEY: &str = "io.phlow/grant";
/// The audience every A2A grant must name (cross-face spend is
/// refused: the MCP face's audience is `flow`).
pub const GRANT_AUDIENCE: &str = "flow-a2a";
/// The act name for A2A task acceptance, inside the act
/// descriptor.
pub const GRANT_ACT_ACCEPT: &str = "a2a.task.accept";
/// Longest grant lifetime the minter will issue, in seconds.
/// Grants are step-up tokens: minutes, not sessions.
pub const GRANT_TTL_MAX_SECS: u64 = 900;
/// Failed presentations of one `jti` that burn the grant.
pub const FAILED_PRESENTATIONS_BURN: u32 = 3;
/// Most audit events retained (oldest evicted past the bound;
/// the log is an operator surface, not the archive of record).
pub const AUDIT_EVENTS_MAX: usize = 1024;
/// Most failure counters tracked at once; past the bound a new
/// `jti`'s failures go uncounted rather than evicting a live
/// counter (a flood of junk ids must not un-burn a real grant).
pub const FAILURE_COUNTERS_MAX: usize = 4096;
/// Longest accepted grant token, in bytes.
pub const TOKEN_BYTES_MAX: usize = 8192;

/// Wall-clock now, unix seconds (0 if the clock is before the
/// epoch — verification then refuses everything, fail-closed).
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------
// Base64url + canonical JSON + sha256: the passport layer's
// spellings, duplicated in-crate (phlow-mcp's copies are private
// to that crate; the wire formats must agree byte-for-byte).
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
            _ => Err("grant is not base64url".to_owned()),
        }
    }
    if text.len() % 4 == 1 {
        return Err("grant has a bad base64url length".to_owned());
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

/// Canonical JSON for hashing and signing: object keys sorted, no
/// whitespace (the passport layer's `canonical_json` spelling).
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
// Act binding.
// ---------------------------------------------------------------------

/// The act hash for one task acceptance: SHA-256 over the
/// canonical descriptor `{act, agent, face, payload_hash}`, where
/// `payload_hash` is the SHA-256 of the canonical form of the
/// exact `message` value the caller presented (already schema-
/// validated by the time the gate sees it). Any change to the
/// message — a part, a context id, a metadata field — changes the
/// hash and with it the act the grant covers.
pub fn acceptance_act_hash(agent_id: &str, message: &Value) -> String {
    let payload_hash = sha256_hex(&canonical_json(message));
    let descriptor = serde_json::json!({
        "act": GRANT_ACT_ACCEPT,
        "agent": agent_id,
        "face": GRANT_AUDIENCE,
        "payload_hash": payload_hash,
    });
    sha256_hex(&canonical_json(&descriptor))
}

// ---------------------------------------------------------------------
// Claims, minting, verification.
// ---------------------------------------------------------------------

/// A verified grant's claims.
#[derive(Debug, Clone, PartialEq)]
pub struct GrantClaims {
    /// Issuer id.
    pub iss: String,
    /// The caller identity the grant may be spent by.
    pub sub: String,
    /// Unique grant id.
    pub jti: String,
    /// The `phlow-approval` record that authorised this grant.
    pub approval_id: String,
    /// SHA-256 hex of the canonical act descriptor.
    pub act_hash: String,
    /// Issued-at, unix seconds.
    pub iat: u64,
    /// Expiry, unix seconds.
    pub exp: u64,
}

/// What a minting names: the grant's whole identity, grouped
/// so the operator-side call site reads as one decision rather
/// than a row of positional strings.
#[derive(Debug, Clone, Copy)]
pub struct GrantMint<'a> {
    /// Issuer id.
    pub iss: &'a str,
    /// The caller identity the grant may be spent by.
    pub subject: &'a str,
    /// The `phlow-approval` record that authorised this grant.
    pub approval_id: &'a str,
    /// SHA-256 hex of the canonical act descriptor.
    pub act_hash: &'a str,
    /// Unique grant id.
    pub jti: &'a str,
    /// Lifetime in seconds, within `1..=GRANT_TTL_MAX_SECS`.
    pub ttl_secs: u64,
}

/// Mint a step-up grant (operator-facing issuance side; the
/// signing key never lives in the serving path). The grant is
/// minted only against an approval record: `mint.approval_id` is
/// the `phlow-approval` queue id of the operator's decision, and
/// minting without one is refused here, not merely discouraged.
///
/// # Errors
///
/// A reason string when the lifetime exceeds
/// [`GRANT_TTL_MAX_SECS`] or a required field is empty.
pub fn issue_grant(signing: &SigningKey, mint: &GrantMint<'_>, now: u64) -> Result<String, String> {
    if mint.iss.is_empty()
        || mint.subject.is_empty()
        || mint.approval_id.is_empty()
        || mint.jti.is_empty()
    {
        return Err("grant fields iss/sub/approval_id/jti must be non-empty".to_owned());
    }
    if mint.act_hash.len() != 64 || !mint.act_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("act_hash must be a sha256 hex digest".to_owned());
    }
    if mint.ttl_secs == 0 || mint.ttl_secs > GRANT_TTL_MAX_SECS {
        return Err(format!(
            "grant ttl must be within 1..={GRANT_TTL_MAX_SECS} seconds"
        ));
    }
    let payload = serde_json::json!({
        "iss": mint.iss,
        "sub": mint.subject,
        "aud": GRANT_AUDIENCE,
        "jti": mint.jti,
        "approval_id": mint.approval_id,
        "act_hash": mint.act_hash,
        "iat": now,
        "exp": now + mint.ttl_secs,
    });
    let header = serde_json::json!({"alg": "ES256", "typ": "phlow-grant"});
    let signing_input = format!(
        "{}.{}",
        b64url_encode(canonical_json(&header).as_bytes()),
        b64url_encode(canonical_json(&payload).as_bytes())
    );
    let signature: Signature = signing.sign(signing_input.as_bytes());
    Ok(format!(
        "{}.{}",
        signing_input,
        b64url_encode(&signature.to_bytes())
    ))
}

/// Verify a grant token's structure, pinned algorithm/type,
/// signature, audience, and expiry window. Gate-state checks
/// (spent, burned, revoked, subject, act) live in
/// [`GrantGate::spend`]; this function is the pure token half.
fn verify_grant(token: &str, key: &VerifyingKey, now: u64) -> Result<GrantClaims, String> {
    if token.len() > TOKEN_BYTES_MAX {
        return Err("grant exceeds the size bound".to_owned());
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("grant must have exactly 3 segments".to_owned());
    }
    let header: Value = serde_json::from_slice(&b64url_decode(parts[0])?)
        .map_err(|_| "grant header is not JSON".to_owned())?;
    let payload: Value = serde_json::from_slice(&b64url_decode(parts[1])?)
        .map_err(|_| "grant payload is not JSON".to_owned())?;
    let signature_raw = b64url_decode(parts[2])?;
    if header.get("alg").and_then(Value::as_str) != Some("ES256")
        || header.get("typ").and_then(Value::as_str) != Some("phlow-grant")
    {
        return Err("algorithm/type not pinned to ES256 phlow-grant".to_owned());
    }
    let signature = Signature::try_from(signature_raw.as_slice())
        .map_err(|_| "grant signature is not a 64-byte ES256 signature".to_owned())?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    key.verify(signing_input.as_bytes(), &signature)
        .map_err(|_| "signature verification failed".to_owned())?;
    let iss = payload.get("iss").and_then(Value::as_str).unwrap_or("");
    if iss.is_empty() {
        return Err("missing issuer".to_owned());
    }
    if payload.get("aud").and_then(Value::as_str) != Some(GRANT_AUDIENCE) {
        return Err("audience mismatch".to_owned());
    }
    let exp = payload.get("exp").and_then(Value::as_u64).unwrap_or(0);
    let iat = payload.get("iat").and_then(Value::as_u64).unwrap_or(0);
    if now >= exp {
        return Err("grant expired".to_owned());
    }
    if now < iat {
        return Err("grant not yet valid".to_owned());
    }
    let text = |field: &str| -> Result<String, String> {
        payload
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("grant field {field} must be a string"))
    };
    Ok(GrantClaims {
        iss: iss.to_owned(),
        sub: text("sub")?,
        jti: text("jti")?,
        approval_id: text("approval_id")?,
        act_hash: text("act_hash")?,
        iat,
        exp,
    })
}

/// The `jti` a presented token *claims*, read from its payload
/// segment without verification. Used only for failure accounting
/// (the burn counter) — never trusted for any decision.
fn claimed_jti(token: &str) -> Option<String> {
    let payload_segment = token.split('.').nth(1)?;
    let payload: Value = serde_json::from_slice(&b64url_decode(payload_segment).ok()?).ok()?;
    payload
        .get("jti")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

// ---------------------------------------------------------------------
// The gate: spent set, burn counter, revocation, audit.
// ---------------------------------------------------------------------

/// What the gate decided, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantAuditKind {
    /// A grant verified and was spent on its act.
    Spent,
    /// A presentation was refused (reason in the event).
    Refused,
    /// A `jti` hit the failed-presentation bound and was burned.
    Burned,
}

/// One audit-log entry: the envelope for a grant lifecycle event.
#[derive(Debug, Clone, PartialEq)]
pub struct GrantAuditEvent {
    /// What happened.
    pub kind: GrantAuditKind,
    /// The grant id, when one was presented or claimed.
    pub jti: Option<String>,
    /// The approval record the grant carried, when verified.
    pub approval_id: Option<String>,
    /// The caller identity that presented the grant.
    pub subject: Option<String>,
    /// The act hash the grant covered (spent events) or was
    /// checked against.
    pub act_hash: Option<String>,
    /// Refusal reason (refused/burned events).
    pub reason: Option<String>,
    /// Wall-clock time of the event, unix seconds.
    pub at: u64,
}

/// The step-up grant gate: verification plus the consumption
/// state. One gate serves one server; the server serialises
/// calls behind its mutex.
pub struct GrantGate {
    key: VerifyingKey,
    /// jti -> exp. Exact for the grant's lifetime: an entry is
    /// pruned only once `exp` has passed, when a replay would be
    /// refused on expiry regardless.
    spent: HashMap<String, u64>,
    /// Claimed jti -> (failed presentations, first failure time).
    failures: HashMap<String, (u32, u64)>,
    /// jti -> burn time. A burned grant can never be spent.
    burned: HashMap<String, u64>,
    /// Approval records revoked by the operator (the approval
    /// queue's `Revoked` transition, consumed here).
    revoked_approvals: HashSet<String>,
    audit: VecDeque<GrantAuditEvent>,
}

impl GrantGate {
    /// A gate verifying against the issuer's public key.
    pub fn new(key: VerifyingKey) -> GrantGate {
        GrantGate {
            key,
            spent: HashMap::new(),
            failures: HashMap::new(),
            burned: HashMap::new(),
            revoked_approvals: HashSet::new(),
            audit: VecDeque::new(),
        }
    }

    /// Revoke every grant carrying `approval_id` (the operator's
    /// revocation of the underlying approval record). Grants
    /// already spent stay spent — revocation acts on the next
    /// presentation, which is refused.
    pub fn revoke_approval(&mut self, approval_id: &str) {
        self.revoked_approvals.insert(approval_id.to_owned());
    }

    /// Has this `jti` been spent?
    pub fn is_spent(&self, jti: &str) -> bool {
        self.spent.contains_key(jti)
    }

    /// The audit log, oldest first.
    pub fn audit_events(&self) -> &VecDeque<GrantAuditEvent> {
        &self.audit
    }

    fn record_audit(&mut self, event: GrantAuditEvent) {
        if self.audit.len() >= AUDIT_EVENTS_MAX {
            self.audit.pop_front();
        }
        self.audit.push_back(event);
    }

    fn prune(&mut self, now: u64) {
        self.spent.retain(|_, exp| *exp > now);
        // Failure and burn state only matters while a grant with
        // that jti could still be live; minting caps lifetimes at
        // GRANT_TTL_MAX_SECS, so state older than twice that is
        // dead weight and is dropped.
        let horizon = GRANT_TTL_MAX_SECS.saturating_mul(2);
        self.failures
            .retain(|_, (_, first)| now.saturating_sub(*first) <= horizon);
        self.burned
            .retain(|_, at| now.saturating_sub(*at) <= horizon);
    }

    fn note_failure(&mut self, jti: &str, caller: Option<&str>, now: u64) {
        if self.burned.contains_key(jti) {
            return;
        }
        if !self.failures.contains_key(jti) && self.failures.len() >= FAILURE_COUNTERS_MAX {
            return;
        }
        let entry = self.failures.entry(jti.to_owned()).or_insert((0, now));
        entry.0 += 1;
        if entry.0 >= FAILED_PRESENTATIONS_BURN {
            self.burned.insert(jti.to_owned(), now);
            self.record_audit(GrantAuditEvent {
                kind: GrantAuditKind::Burned,
                jti: Some(jti.to_owned()),
                approval_id: None,
                subject: caller.map(str::to_owned),
                act_hash: None,
                reason: Some(format!("{FAILED_PRESENTATIONS_BURN} failed presentations")),
                at: now,
            });
        }
    }

    fn refuse(
        &mut self,
        jti: Option<String>,
        caller: Option<&str>,
        act_hash: &str,
        reason: String,
        now: u64,
    ) -> String {
        self.record_audit(GrantAuditEvent {
            kind: GrantAuditKind::Refused,
            jti,
            approval_id: None,
            subject: caller.map(str::to_owned),
            act_hash: Some(act_hash.to_owned()),
            reason: Some(reason.clone()),
            at: now,
        });
        format!("grant: {reason}")
    }

    /// Verify and spend one presented grant for the act named by
    /// `expected_act_hash`, presented by `caller`. `Ok(claims)` —
    /// the grant is spent; the caller may proceed to the next
    /// layer (the trajectory gate). `Err(reason)` — refused, and
    /// the grant is *not* spent unless the refusal is the spend
    /// itself (already-spent and burned refusals leave the state
    /// exactly as final as it already was).
    ///
    /// Check order: presence → burned → token verification
    /// (structure, signature, audience, expiry) → revocation →
    /// spent → holder → act binding. Verification failures count
    /// toward the burn bound; state refusals (spent, revoked,
    /// burned) do not — they are the gate working, not a guess.
    pub fn spend(
        &mut self,
        token: Option<&str>,
        caller: Option<&str>,
        expected_act_hash: &str,
        now: u64,
    ) -> Result<GrantClaims, String> {
        self.prune(now);
        let Some(token) = token else {
            return Err(self.refuse(
                None,
                caller,
                expected_act_hash,
                "no grant presented".to_owned(),
                now,
            ));
        };
        let claimed = claimed_jti(token);
        if let Some(jti) = &claimed
            && self.burned.contains_key(jti)
        {
            return Err(self.refuse(
                claimed.clone(),
                caller,
                expected_act_hash,
                "grant burned by repeated failed presentations".to_owned(),
                now,
            ));
        }
        let claims = match verify_grant(token, &self.key, now) {
            Ok(claims) => claims,
            Err(reason) => {
                if let Some(jti) = &claimed {
                    self.note_failure(jti, caller, now);
                }
                return Err(self.refuse(claimed, caller, expected_act_hash, reason, now));
            }
        };
        if self.revoked_approvals.contains(&claims.approval_id) {
            return Err(self.refuse(
                Some(claims.jti.clone()),
                caller,
                expected_act_hash,
                "approval revoked".to_owned(),
                now,
            ));
        }
        if self.spent.contains_key(&claims.jti) {
            return Err(self.refuse(
                Some(claims.jti.clone()),
                caller,
                expected_act_hash,
                "grant already spent".to_owned(),
                now,
            ));
        }
        let Some(caller) = caller else {
            return Err(self.refuse(
                Some(claims.jti.clone()),
                None,
                expected_act_hash,
                "caller has no transport identity".to_owned(),
                now,
            ));
        };
        if claims.sub != caller {
            self.note_failure(&claims.jti.clone(), Some(caller), now);
            return Err(self.refuse(
                Some(claims.jti.clone()),
                Some(caller),
                expected_act_hash,
                "caller is not the grant subject".to_owned(),
                now,
            ));
        }
        if claims.act_hash != expected_act_hash {
            self.note_failure(&claims.jti.clone(), Some(caller), now);
            return Err(self.refuse(
                Some(claims.jti.clone()),
                Some(caller),
                expected_act_hash,
                "grant does not cover this act (act_hash mismatch)".to_owned(),
                now,
            ));
        }
        self.spent.insert(claims.jti.clone(), claims.exp);
        self.record_audit(GrantAuditEvent {
            kind: GrantAuditKind::Spent,
            jti: Some(claims.jti.clone()),
            approval_id: Some(claims.approval_id.clone()),
            subject: Some(caller.to_owned()),
            act_hash: Some(claims.act_hash.clone()),
            reason: None,
            at: now,
        });
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER_SEED: [u8; 32] = [7u8; 32];
    const NOW: u64 = 1_800_000_000;

    fn signing() -> SigningKey {
        SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar")
    }

    fn gate() -> GrantGate {
        GrantGate::new(*signing().verifying_key())
    }

    fn message() -> Value {
        serde_json::json!({"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "hi"}]})
    }

    fn mint(subject: &str, act_hash: &str, jti: &str) -> String {
        issue_grant(
            &signing(),
            &GrantMint {
                iss: "operator-client",
                subject,
                approval_id: "apr-1-0",
                act_hash,
                jti,
                ttl_secs: 300,
            },
            NOW,
        )
        .expect("mint")
    }

    #[test]
    fn act_hash_binds_every_message_field() {
        let base = acceptance_act_hash("agent-1", &message());
        let mut changed = message();
        changed["parts"][0]["text"] = Value::from("different");
        assert_ne!(base, acceptance_act_hash("agent-1", &changed));
        assert_ne!(base, acceptance_act_hash("agent-2", &message()));
        // Key order in the presented JSON does not change the act.
        let reordered: Value = serde_json::from_str(
            r#"{"parts":[{"text":"hi"}],"role":"ROLE_USER","messageId":"m1"}"#,
        )
        .expect("json");
        assert_eq!(base, acceptance_act_hash("agent-1", &reordered));
    }

    #[test]
    fn spend_then_replay_is_refused() {
        let mut gate = gate();
        let act = acceptance_act_hash("agent-1", &message());
        let token = mint("alice", &act, "g-1");
        gate.spend(Some(&token), Some("alice"), &act, NOW)
            .expect("first spend");
        let replay = gate
            .spend(Some(&token), Some("alice"), &act, NOW)
            .expect_err("replay must be refused");
        assert!(replay.contains("already spent"), "replay: {replay}");
    }

    #[test]
    fn failed_presentations_burn_the_jti() {
        let mut gate = gate();
        let act = acceptance_act_hash("agent-1", &message());
        let genuine = mint("alice", &act, "g-2");
        // A forgery claiming the same jti, presented repeatedly:
        // flip the signature segment's first character (a
        // significant digit — the segment's last character
        // carries padding bits a flip there might not disturb).
        let mut forged = genuine.clone();
        let sig_start = forged.rfind('.').expect("segments") + 1;
        let first = forged.as_bytes()[sig_start] as char;
        forged.replace_range(sig_start..=sig_start, if first == 'A' { "B" } else { "A" });
        for _ in 0..FAILED_PRESENTATIONS_BURN {
            assert!(gate.spend(Some(&forged), Some("alice"), &act, NOW).is_err());
        }
        // The genuine grant is now burned: even a perfect
        // presentation is refused.
        let after = gate
            .spend(Some(&genuine), Some("alice"), &act, NOW)
            .expect_err("a burned grant must be refused");
        assert!(after.contains("burned"), "after burn: {after}");
    }

    #[test]
    fn one_failed_presentation_does_not_spend_or_burn() {
        let mut gate = gate();
        let act = acceptance_act_hash("agent-1", &message());
        let token = mint("alice", &act, "g-3");
        // Wrong act: a failed presentation, counted but not spent.
        let wrong_act = acceptance_act_hash("agent-1", &serde_json::json!({"other": true}));
        assert!(
            gate.spend(Some(&token), Some("alice"), &wrong_act, NOW)
                .is_err()
        );
        assert!(!gate.is_spent("g-3"));
        // The genuine act still spends.
        gate.spend(Some(&token), Some("alice"), &act, NOW)
            .expect("spend after one failure");
    }

    #[test]
    fn revoked_approval_refuses_the_next_presentation() {
        let mut gate = gate();
        let act = acceptance_act_hash("agent-1", &message());
        let token = mint("alice", &act, "g-4");
        gate.revoke_approval("apr-1-0");
        let refused = gate
            .spend(Some(&token), Some("alice"), &act, NOW)
            .expect_err("a grant under a revoked approval must be refused");
        assert!(refused.contains("approval revoked"), "revoked: {refused}");
    }
}
