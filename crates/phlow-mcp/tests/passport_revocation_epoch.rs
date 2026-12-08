//! Passport revocation + policy-epoch battery (proof-bound
//! grants tranche, design of record:
//! `~/workspace/proof-bound-grants-20261208/DESIGN.md` §4.4–4.5,
//! §9 increment 2).
//!
//! Two properties are on trial:
//!
//! 1. **Revocation acts at next use, not at expiry.** A passport
//!    revoked by id — or by the `approval_id` of the approval
//!    record that authorised it — is refused at its next
//!    presentation even though it is unexpired, correctly signed,
//!    and otherwise fully valid.
//! 2. **Long-lived passports re-validate against the policy
//!    epoch.** A passport whose lifetime exceeds
//!    `EPOCH_REQUIRED_ABOVE_LIFETIME_SECS` must carry the gate's
//!    current epoch; when the epoch advances, the outstanding
//!    passport dies at its next use. Short-lived passports are
//!    deliberately untouched.
//!
//! The gate's opt-in default is unchanged by the tranche: every
//! case here constructs a gate explicitly, exactly as an
//! embedder that wants one does today.
//!
//! Cases are split: validation first (legitimate passports pass,
//! including under a set epoch), then adversarial (revoked,
//! stale-epoch, epoch-less, and malformed-epoch presentations).

use std::sync::atomic::{AtomicUsize, Ordering};

use p256::ecdsa::{SigningKey, VerifyingKey};
use phlow_mcp::passport::{PassportCeiling, PassportGate};
use phlow_mcp::{issue_token, verify_token};
use serde_json::{Map, Value, json};

const ISSUER_SEED: [u8; 32] = [7u8; 32];
const TASK_HASH: &str = "53fca6d84eeb6fee3d03a80af6ca86f946e48516dec522241c32ae357e2d4a8f";
/// Fixed clock for the whole battery: lifetimes and epochs are
/// computed against it, never against the wall clock.
const NOW: u64 = 1_800_000_000;

static NONCE_SEQ: AtomicUsize = AtomicUsize::new(0);
static JTI_SEQ: AtomicUsize = AtomicUsize::new(0);

fn signing() -> SigningKey {
    SigningKey::from_slice(&ISSUER_SEED).expect("seed is a valid scalar")
}

fn verifying() -> VerifyingKey {
    *signing().verifying_key()
}

fn gate() -> PassportGate {
    PassportGate::new(verifying(), PassportCeiling::default())
}

fn nonce() -> String {
    format!("nonce-{}", NONCE_SEQ.fetch_add(1, Ordering::SeqCst))
}

/// A passport payload in the battery's shape, with explicit
/// lifetime and any extra claims merged in.
fn payload(lifetime: u64, extra: Value) -> Value {
    let jti = format!("issuer-2-{:04}", JTI_SEQ.fetch_add(1, Ordering::SeqCst) + 1);
    let mut claims = json!({
        "iss": "issuer-1",
        "aud": "flow",
        "sub": "planner-1",
        "task_id": "task-A",
        "task_hash": TASK_HASH,
        "label": "check",
        "scope_source": "label_bundle",
        "tools": ["flow_status", "flow_check"],
        "resources": [],
        "arg_scope": {"flow_check": {"name": {"enum": ["unit-tests"]}}},
        "iat": NOW - 5,
        "exp": NOW - 5 + lifetime,
        "jti": jti,
    });
    if let (Value::Object(base), Value::Object(more)) = (&mut claims, extra) {
        for (key, value) in more {
            base.insert(key, value);
        }
    }
    claims
}

fn args() -> Map<String, Value> {
    json!({"name": "unit-tests"})
        .as_object()
        .expect("object")
        .clone()
}

/// Present a token to the gate for one in-scope call.
fn check(gate: &mut PassportGate, token: &str) -> Result<(), String> {
    gate.check(
        Some("planner-1"),
        Some(token),
        Some(&nonce()),
        "flow_check",
        &args(),
        NOW,
    )
}

// ---------------------------------------------------------------------
// Validation.

#[test]
fn short_lived_passport_passes_without_an_epoch() {
    let mut gate = gate();
    gate.set_policy_epoch(3);
    let token = issue_token(&signing(), &payload(600, json!({})));
    check(&mut gate, &token).expect("short-lived passports are not epoch-checked");
}

#[test]
fn long_lived_passport_with_the_current_epoch_passes() {
    let mut gate = gate();
    gate.set_policy_epoch(7);
    let claims = payload(7200, json!({"epoch": 7, "approval_id": "apr-ok-1"}));
    let token = issue_token(&signing(), &claims);
    check(&mut gate, &token).expect("current epoch, unrevoked approval");
    // The verified claims carry the new fields through.
    let verified = verify_token(&token, &verifying(), NOW).expect("verify");
    assert_eq!(verified.epoch, Some(7));
    assert_eq!(verified.approval_id.as_deref(), Some("apr-ok-1"));
    assert_eq!(verified.iat, NOW - 5);
}

#[test]
fn pre_tranche_passports_still_verify() {
    // A passport minted exactly as the pre-tranche issuer minted
    // (no approval_id, no epoch, short-lived) verifies and
    // passes: the new claims are additive, never required of the
    // existing fleet.
    let mut gate = gate();
    let token = issue_token(&signing(), &payload(600, json!({})));
    let verified = verify_token(&token, &verifying(), NOW).expect("verify");
    assert_eq!(verified.approval_id, None);
    assert_eq!(verified.epoch, None);
    check(&mut gate, &token).expect("legacy passport passes");
}

// ---------------------------------------------------------------------
// Adversarial.

#[test]
fn revoked_jti_fails_closed_at_next_use() {
    let mut gate = gate();
    let claims = payload(600, json!({}));
    let jti = claims["jti"].as_str().expect("jti").to_string();
    let token = issue_token(&signing(), &claims);
    check(&mut gate, &token).expect("first use is legitimate");
    gate.revoke_jti(&jti);
    let refused = check(&mut gate, &token).expect_err("a revoked passport must be refused");
    assert!(refused.contains("revoked"), "revoked jti: {refused}");
}

#[test]
fn revoked_approval_fails_every_passport_under_it() {
    let mut gate = gate();
    let first = issue_token(
        &signing(),
        &payload(600, json!({"approval_id": "apr-batch-9"})),
    );
    let second = issue_token(
        &signing(),
        &payload(600, json!({"approval_id": "apr-batch-9"})),
    );
    let bystander = issue_token(
        &signing(),
        &payload(600, json!({"approval_id": "apr-other-1"})),
    );
    gate.revoke_approval("apr-batch-9");
    assert!(
        check(&mut gate, &first).is_err_and(|reason| reason.contains("revoked")),
        "first under the revoked approval"
    );
    assert!(
        check(&mut gate, &second).is_err_and(|reason| reason.contains("revoked")),
        "second under the revoked approval"
    );
    check(&mut gate, &bystander).expect("a different approval is untouched");
}

#[test]
fn stale_epoch_long_lived_passport_dies_when_the_epoch_advances() {
    let mut gate = gate();
    gate.set_policy_epoch(1);
    let claims = payload(7200, json!({"epoch": 1}));
    let token = issue_token(&signing(), &claims);
    check(&mut gate, &token).expect("epoch 1 is current");
    gate.set_policy_epoch(2);
    let refused = check(&mut gate, &token).expect_err("a stale-epoch passport must be refused");
    assert!(
        refused.contains("policy epoch is stale"),
        "stale epoch: {refused}"
    );
    // Re-issuance under the new epoch lives: the passport died,
    // the holder's route did not.
    let renewed = issue_token(&signing(), &payload(7200, json!({"epoch": 2})));
    check(&mut gate, &renewed).expect("re-issued under epoch 2");
}

#[test]
fn long_lived_passport_without_an_epoch_is_refused() {
    let mut gate = gate();
    let token = issue_token(&signing(), &payload(7200, json!({})));
    let refused =
        check(&mut gate, &token).expect_err("an epoch-less long-lived passport must be refused");
    assert!(
        refused.contains("no policy epoch"),
        "epoch-less long-lived: {refused}"
    );
}

#[test]
fn malformed_epoch_claim_fails_verification() {
    // A present-but-wrong-typed epoch must not silently verify
    // as an absent one.
    let token = issue_token(&signing(), &payload(7200, json!({"epoch": "1"})));
    let refused = verify_token(&token, &verifying(), NOW)
        .expect_err("a malformed epoch claim must fail verification");
    assert!(
        refused.contains("epoch must be an unsigned integer"),
        "malformed epoch: {refused}"
    );
}
