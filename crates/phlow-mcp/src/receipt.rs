//! The phlowgard decision-receipt extension:
//! `ai.qompass/phlowgard-receipt`, revision `"1"`.
//!
//! The estate's first MCP vendor extension, minted under the
//! discipline the MCP extensions audit recorded (negotiation-only,
//! an `ai.qompass/<name>` identifier, a written settings schema, a
//! `revision` string from day one, graceful fallback to core
//! behaviour). The full specification an independent implementer
//! can build against is `docs/PHLOWGARD-RECEIPT-EXTENSION.md`.
//!
//! Plain words: when a client negotiates this extension and the
//! operator has configured a receipt signer, every phlowgard
//! `decide()` outcome in the session — allow or block — carries a
//! signed receipt stating the decision, the deciding component,
//! a hash of the decision inputs, and the issue time. The receipt
//! never carries the inputs themselves (the action's arguments,
//! the session log): the inputs hash binds the receipt to them
//! without leaking them, so a receipt is safe to forward and a
//! third party holding the signer's public keys can verify it
//! without trusting the session transcript.
//!
//! When the extension is not negotiated — or no signer is
//! configured — nothing here runs: no receipts, no errors, no
//! changed shapes. The extension is a carriage, never a gate:
//! it cannot allow, block, or alter any call.

use std::path::Path;

use ed25519_dalek::{Signer as _, SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey};
use ml_dsa::{
    Keypair as _, MlDsa65, Signature as MlDsaSignature, SigningKey as MlSigningKey, Verifier as _,
};
use rmcp::model::{ExtensionCapabilities, RequestMetaObject};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use phlow_phlowgard::Decision;

/// The extension identifier, advertised in the server's
/// capabilities and requested in the client's.
pub const EXTENSION_ID: &str = "ai.qompass/phlowgard-receipt";

/// The extension revision. A peer that receives a revision it
/// does not know must not enable the extension; an absent
/// revision means this initial one (the framework's rule).
pub const EXTENSION_REVISION: &str = "1";

/// The deciding component every receipt names. The exact policy
/// is identified by the receipt's `policy_fingerprint`, not here:
/// this field answers "what decided", the fingerprint answers
/// "under what".
pub const DECIDER: &str = "phlow-phlowgard";

/// The settings the server advertises for the extension in
/// `server/discover`: the revision on offer.
pub fn advertised_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "revision".to_string(),
        Value::String(EXTENSION_REVISION.to_string()),
    );
    settings
}

/// The capability map `server/discover` carries when a receipt
/// signer is configured: this one extension, at this revision.
pub fn advertised_extensions() -> ExtensionCapabilities {
    let mut extensions = ExtensionCapabilities::new();
    extensions.insert(EXTENSION_ID.to_string(), advertised_settings());
    extensions
}

/// Did the client negotiate the extension on this request? The
/// modern era carries client capabilities per request in `_meta`;
/// the extension is negotiated when the client's capability map
/// names it with a revision this server knows (an absent
/// revision is the initial revision, `"1"`).
pub fn negotiated(meta: &RequestMetaObject) -> bool {
    let Some(capabilities) = meta.client_capabilities() else {
        return false;
    };
    let Some(extensions) = capabilities.extensions else {
        return false;
    };
    let Some(settings) = extensions.get(EXTENSION_ID) else {
        return false;
    };
    match settings.get("revision") {
        None => true,
        Some(revision) => revision.as_str() == Some(EXTENSION_REVISION),
    }
}

/// Fold the caller's transport identity into a trajectory's
/// decision-inputs digest. The digest a [`phlow_phlowgard`]
/// trajectory computes binds (policy, log, action); the session
/// those belong to is keyed by the caller, so the receipt's
/// inputs hash binds the caller too — as a hash, never in clear.
pub fn inputs_hash(trajectory_inputs_digest: &str, caller: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(trajectory_inputs_digest.as_bytes());
    hasher.update(b"\n");
    hasher.update(caller.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// The signer's public half: everything a third party needs to
/// verify receipts without trusting the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceiptVerifyingKeys {
    /// Ed25519 verifying key, hex (32 bytes).
    pub ed25519: String,
    /// ML-DSA-65 verifying key, hex (1952 bytes).
    pub mldsa65: String,
    /// SHA-256 over `ed25519_pk || mldsa65_pk`, hex: the short
    /// name a receipt's `signer` field carries.
    pub fingerprint: String,
}

/// The receipt signer: the operator-side key pair every receipt
/// is signed under. Configured by the operator (a key file named
/// in the environment), never by the client being gated — the
/// same posture as the passport and trajectory layers.
///
/// Signatures follow the estate's hybrid pattern (the
/// phlow-experiment registry's shape): Ed25519 signs the
/// canonical receipt, and ML-DSA-65 signs
/// `canonical || ed25519_signature`, so an attacker must break
/// both. Both signature schemes are deterministic, so the same
/// decision at the same second under the same keys always
/// produces the identical receipt.
pub struct ReceiptIssuer {
    ed: EdSigningKey,
    pq: MlSigningKey<MlDsa65>,
    keys: ReceiptVerifyingKeys,
}

impl ReceiptIssuer {
    /// Build a signer from the two 32-byte seeds (the Ed25519
    /// secret seed and the ML-DSA-65 key seed).
    pub fn from_seeds(ed_seed: &[u8; 32], pq_seed: &[u8; 32]) -> ReceiptIssuer {
        let ed = EdSigningKey::from_bytes(ed_seed);
        let pq = MlSigningKey::<MlDsa65>::from_seed(&ml_dsa::Seed::from(*pq_seed));
        let ed_pk = ed.verifying_key().to_bytes();
        let pq_pk = pq.verifying_key().encode();
        let mut hasher = Sha256::new();
        hasher.update(ed_pk);
        hasher.update(pq_pk.as_slice());
        let keys = ReceiptVerifyingKeys {
            ed25519: hex_encode(&ed_pk),
            mldsa65: hex_encode(pq_pk.as_slice()),
            fingerprint: format!("{:x}", hasher.finalize()),
        };
        ReceiptIssuer { ed, pq, keys }
    }

    /// Load a signer from the operator's key file: a JSON object
    /// `{"ed25519_seed": "<64 hex>", "mldsa65_seed": "<64 hex>"}`.
    /// A missing file, malformed JSON, or a wrong-length seed is
    /// an error — a configured-but-broken signer is a startup
    /// failure, never a silent disable (the estate's operator
    /// configuration rule).
    pub fn from_key_file(path: &Path) -> Result<ReceiptIssuer, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("receipt key file {}: {err}", path.display()))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|err| format!("receipt key file {}: {err}", path.display()))?;
        let seed = |field: &str| -> Result<[u8; 32], String> {
            let raw = parsed
                .get(field)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("receipt key file: {field} is missing or not a string"))?;
            let bytes = hex_decode(raw)
                .filter(|bytes| bytes.len() == 32)
                .ok_or_else(|| format!("receipt key file: {field} is not 32 bytes of hex"))?;
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            Ok(seed)
        };
        Ok(ReceiptIssuer::from_seeds(
            &seed("ed25519_seed")?,
            &seed("mldsa65_seed")?,
        ))
    }

    /// The public keys receipts under this signer verify against.
    pub fn verifying_keys(&self) -> &ReceiptVerifyingKeys {
        &self.keys
    }

    /// Issue the receipt for one `decide()` outcome. `gate` names
    /// the dispatch layer that produced the decision
    /// (`"trajectory"` or `"hybrid"`); `inputs_hash` is the
    /// caller-bound commitment to the decision inputs (see
    /// [`inputs_hash`]); `issued_at` is the issue time in Unix
    /// seconds. The returned value is the complete receipt: the
    /// canonical fields plus both signatures.
    pub fn issue(
        &self,
        decision: &Decision,
        gate: &str,
        policy_fingerprint: &str,
        inputs_hash: &str,
        issued_at: u64,
    ) -> Value {
        let canonical = canonical_receipt(
            decision,
            gate,
            policy_fingerprint,
            inputs_hash,
            issued_at,
            &self.keys.fingerprint,
        );
        let canonical_bytes = canonical.to_string().into_bytes();
        let ed_signature = self.ed.sign(&canonical_bytes);
        let mut pq_message = canonical_bytes.clone();
        pq_message.extend_from_slice(&ed_signature.to_bytes());
        let pq_signature = self.pq.sign(&pq_message);
        let mut receipt = canonical;
        let fields = receipt
            .as_object_mut()
            .expect("the canonical receipt is an object");
        fields.insert(
            "signature_ed25519".to_string(),
            Value::String(hex_encode(&ed_signature.to_bytes())),
        );
        fields.insert(
            "signature_mldsa65".to_string(),
            Value::String(hex_encode(&pq_signature.encode())),
        );
        receipt
    }
}

/// The receipt's canonical form: every field except the two
/// signatures, in the one field order the signatures cover.
/// Verification rebuilds exactly this value from a presented
/// receipt and re-checks both signatures over it, so any edit to
/// any covered field — decision, inputs hash, timestamp, signer —
/// fails verification.
fn canonical_receipt(
    decision: &Decision,
    gate: &str,
    policy_fingerprint: &str,
    inputs_hash: &str,
    issued_at: u64,
    signer_fingerprint: &str,
) -> Value {
    json!({
        "extension": EXTENSION_ID,
        "revision": EXTENSION_REVISION,
        "decision": if decision.is_allow() { "allow" } else { "block" },
        "decider": DECIDER,
        "gate": gate,
        "policy_fingerprint": policy_fingerprint,
        "action_digest": decision.digest(),
        "inputs_hash": inputs_hash,
        "issued_at": issued_at,
        "signer": signer_fingerprint,
    })
}

/// Rebuild the canonical form from a presented receipt: the
/// covered fields, in canonical order, signatures excluded.
/// Extra fields a receipt carries are not covered and are
/// dropped here — they cannot smuggle meaning past the signature.
fn canonical_of(receipt: &Value) -> Option<Value> {
    let field = |name: &str| receipt.get(name).cloned();
    Some(json!({
        "extension": field("extension")?,
        "revision": field("revision")?,
        "decision": field("decision")?,
        "decider": field("decider")?,
        "gate": field("gate")?,
        "policy_fingerprint": field("policy_fingerprint")?,
        "action_digest": field("action_digest")?,
        "inputs_hash": field("inputs_hash")?,
        "issued_at": field("issued_at")?,
        "signer": field("signer")?,
    }))
}

/// Verify a receipt against the signer's public keys. This is
/// the third-party check: it needs nothing from the session —
/// no transcript, no log, no trust in the presenter. Returns
/// `false` for a malformed receipt, a receipt naming another
/// signer, or either signature failing.
pub fn verify_receipt(receipt: &Value, keys: &ReceiptVerifyingKeys) -> bool {
    if receipt.get("signer").and_then(Value::as_str) != Some(keys.fingerprint.as_str()) {
        return false;
    }
    let Some(canonical) = canonical_of(receipt) else {
        return false;
    };
    let canonical_bytes = canonical.to_string().into_bytes();
    let Some(ed_signature_bytes) = receipt
        .get("signature_ed25519")
        .and_then(Value::as_str)
        .and_then(hex_decode)
    else {
        return false;
    };
    let Ok(ed_signature) = ed25519_dalek::Signature::try_from(ed_signature_bytes.as_slice()) else {
        return false;
    };
    let Some(ed_pk) = hex_decode(&keys.ed25519)
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .and_then(|bytes| EdVerifyingKey::from_bytes(&bytes).ok())
    else {
        return false;
    };
    if ed_pk
        .verify_strict(&canonical_bytes, &ed_signature)
        .is_err()
    {
        return false;
    }
    let Some(pq_signature_bytes) = receipt
        .get("signature_mldsa65")
        .and_then(Value::as_str)
        .and_then(hex_decode)
    else {
        return false;
    };
    let Ok(pq_signature) = MlDsaSignature::<MlDsa65>::try_from(pq_signature_bytes.as_slice())
    else {
        return false;
    };
    let Some(pq_pk_bytes) = hex_decode(&keys.mldsa65) else {
        return false;
    };
    let Ok(encoded) = ml_dsa::EncodedVerifyingKey::<MlDsa65>::try_from(pq_pk_bytes.as_slice())
    else {
        return false;
    };
    let pq_key = ml_dsa::VerifyingKey::<MlDsa65>::decode(&encoded);
    let mut pq_message = canonical_bytes;
    pq_message.extend_from_slice(&ed_signature_bytes);
    pq_key.verify(&pq_message, &pq_signature).is_ok()
}

/// Lowercase hex, the estate's spelling for digests and keys.
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Strict hex decoding: even length, hex digits only.
fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let high = char::from(bytes[i]).to_digit(16)?;
        let low = char::from(bytes[i + 1]).to_digit(16)?;
        out.push(u8::try_from(high * 16 + low).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phlow_phlowgard::gate::{AllowInfo, BlockInfo};
    use phlow_phlowgard::{Label, RemedyPlan};

    const ED_SEED: [u8; 32] = [11u8; 32];
    const PQ_SEED: [u8; 32] = [23u8; 32];

    fn issuer() -> ReceiptIssuer {
        ReceiptIssuer::from_seeds(&ED_SEED, &PQ_SEED)
    }

    fn allow() -> Decision {
        Decision::Allow(AllowInfo {
            digest: "a".repeat(64),
            send_label: Label::top(1),
            effects: Vec::new(),
            via_approval: None,
        })
    }

    fn block() -> Decision {
        Decision::Block(BlockInfo {
            digest: "b".repeat(64),
            reasons: Vec::new(),
            remedies: RemedyPlan::default(),
        })
    }

    #[test]
    fn issued_receipts_verify_for_allow_and_block() {
        let issuer = issuer();
        for decision in [allow(), block()] {
            let receipt = issuer.issue(&decision, "trajectory", "policy-fp", "inputs-hash", 42);
            assert!(verify_receipt(&receipt, issuer.verifying_keys()));
            assert_eq!(receipt["extension"], EXTENSION_ID);
            assert_eq!(receipt["revision"], EXTENSION_REVISION);
            assert_eq!(receipt["signer"], issuer.verifying_keys().fingerprint);
        }
        let allow_receipt = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        assert_eq!(allow_receipt["decision"], "allow");
        let block_receipt = issuer.issue(&block(), "hybrid", "policy-fp", "inputs-hash", 42);
        assert_eq!(block_receipt["decision"], "block");
        assert_eq!(block_receipt["gate"], "hybrid");
    }

    #[test]
    fn issuance_is_deterministic() {
        // Both signature schemes are deterministic: the same
        // decision at the same second under the same keys is the
        // identical receipt, byte for byte.
        let issuer = issuer();
        let first = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        let second = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        assert_eq!(first, second);
    }

    #[test]
    fn tampering_with_any_covered_field_fails_verification() {
        let issuer = issuer();
        let receipt = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        for field in [
            "decision",
            "inputs_hash",
            "action_digest",
            "policy_fingerprint",
            "gate",
            "decider",
        ] {
            let mut tampered = receipt.clone();
            tampered[field] = Value::String("forged".to_string());
            assert!(
                !verify_receipt(&tampered, issuer.verifying_keys()),
                "tampered {field} must not verify"
            );
        }
        let mut retimed = receipt.clone();
        retimed["issued_at"] = json!(43);
        assert!(!verify_receipt(&retimed, issuer.verifying_keys()));
        let mut resigned = receipt.clone();
        resigned["signature_ed25519"] = Value::String("00".repeat(64));
        assert!(!verify_receipt(&resigned, issuer.verifying_keys()));
    }

    #[test]
    fn a_receipt_does_not_verify_under_another_signer() {
        let issuer = issuer();
        let other = ReceiptIssuer::from_seeds(&[3u8; 32], &[5u8; 32]);
        let receipt = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        assert!(!verify_receipt(&receipt, other.verifying_keys()));
    }

    #[test]
    fn the_receipt_carries_no_inputs() {
        // The receipt binds the inputs by hash only: nothing in it
        // is the action, its arguments, or the log.
        let issuer = issuer();
        let receipt = issuer.issue(&allow(), "trajectory", "policy-fp", "inputs-hash", 42);
        let text = receipt.to_string();
        for field in receipt.as_object().expect("object").keys() {
            assert!(
                !["args", "arguments", "log", "events", "action", "tool"].contains(&field.as_str()),
                "receipt field {field} would carry inputs"
            );
        }
        assert!(!text.contains("phlow_run"));
    }

    #[test]
    fn negotiation_requires_the_extension_at_a_known_revision() {
        let meta_with = |settings: Value| {
            let mut extensions = ExtensionCapabilities::new();
            extensions.insert(
                EXTENSION_ID.to_string(),
                settings.as_object().expect("settings object").clone(),
            );
            let capabilities = rmcp::model::ClientCapabilities::builder()
                .enable_extensions_with(extensions)
                .build();
            let mut meta = RequestMetaObject::new();
            meta.set_client_capabilities(capabilities);
            meta
        };
        assert!(negotiated(&meta_with(json!({"revision": "1"}))));
        // Absent revision = the initial revision (framework rule).
        assert!(negotiated(&meta_with(json!({}))));
        // An unknown revision must not enable the extension.
        assert!(!negotiated(&meta_with(json!({"revision": "2"}))));
        // No capabilities at all: not negotiated.
        assert!(!negotiated(&RequestMetaObject::new()));
    }

    #[test]
    fn key_file_round_trip_and_refusals() {
        let dir = std::env::temp_dir().join(format!("phlow-receipt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("keys.json");
        std::fs::write(
            &path,
            json!({
                "ed25519_seed": hex_encode(&ED_SEED),
                "mldsa65_seed": hex_encode(&PQ_SEED),
            })
            .to_string(),
        )
        .expect("write key file");
        let loaded = ReceiptIssuer::from_key_file(&path).expect("key file loads");
        assert_eq!(
            loaded.verifying_keys().fingerprint,
            issuer().verifying_keys().fingerprint
        );
        std::fs::write(&path, json!({"ed25519_seed": "zz"}).to_string()).expect("rewrite");
        assert!(ReceiptIssuer::from_key_file(&path).is_err());
        assert!(ReceiptIssuer::from_key_file(&dir.join("absent.json")).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
