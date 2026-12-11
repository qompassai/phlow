//! Deterministic verification of tool *result* content.
//!
//! Plain words: the gate (`decide()`) judges a proposed call
//! before it runs. This module judges what the call *brought
//! back*. A tool contract may declare [`ResultVerifier`]s over
//! its result content; when a result is recorded through
//! [`Trajectory::record_tool_result_with_content`], the
//! verifiers run first, and only a result that passes is
//! recorded as a result — its contract delta joins the label,
//! its effects are recorded, an approval it spends is spent. A
//! result that fails is recorded as
//! [`Event::ToolResultRejected`] instead and the caller
//! withholds the content: the typed [`VerificationFailure`]
//! (which check, what it expected, what it received) is the
//! only thing that travels in the content's place.
//!
//! This is a *release gate on results*, not a second
//! authorizer: it never allows anything `decide()` refused,
//! and a contract that declares no verifiers behaves exactly
//! as it did before this module existed — except that a
//! content-seen recording now binds the content's digest in
//! the `ToolResult` event, so the trajectory attests what was
//! actually returned, not only what the contract declared.
//!
//! Every check is a pure function of the content value: no
//! clock, no ambient state, no model. The first verifier class
//! is the estate's existing deterministic check shapes —
//! content-digest pinning, declared-count reconciliation, and
//! field shape — the shapes of the census/card/count outputs
//! the estate has been burned by. There is deliberately no
//! LLM-judge verifier: a judge that can be wrong in the same
//! way as the caller is not a gate.

use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::FlowError;
use crate::policy::{FieldKind, ResultVerifier, ToolContract};

/// SHA-256 of the content's canonical JSON rendering (see
/// [`canonical_json`]). This is the digest recorded in
/// `ToolResult` events and compared by the `content-digest`
/// verifier.
pub fn content_digest(content: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json(content).as_bytes());
    format!("{:x}", hasher.finalize())
}

/// The canonical rendering a digest is taken over: object keys
/// sorted, no insignificant whitespace, scalars in
/// `serde_json`'s own rendering. Two contents digest equal
/// iff their canonical renderings are byte-equal, so key
/// insertion order never changes a digest.
pub fn canonical_json(content: &Value) -> String {
    let mut out = String::new();
    write_canonical(content, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => {
            out.push_str(&serde_json::to_string(text).expect("a string always serialises"));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("a string always serialises"));
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
    }
}

/// One failed result verifier, as typed data: the tool, the
/// check that failed (the verifier's kind token), what the
/// check expected, what it received, and the digest of the
/// withheld content. Rendered for callers by the mediation in
/// the gate's plain words; the withheld content itself is
/// never part of the failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationFailure {
    /// The tool whose result failed.
    pub tool: String,
    /// The verifier kind token: `content-digest`,
    /// `count-matches`, or `fields`.
    pub check: String,
    /// What the check expected, in plain words.
    pub expected: String,
    /// What the content actually held, in plain words.
    pub received: String,
    /// Digest of the withheld content.
    pub content_digest: String,
}

impl fmt::Display for VerificationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "result verification failed for tool {}: {} check expected {}, received {}",
            self.tool, self.check, self.expected, self.received
        )
    }
}

impl std::error::Error for VerificationFailure {}

/// How recording a verified result can fail: the recording
/// machinery (a [`FlowError`]) or the verification verdict
/// itself. The distinction is load-bearing for the caller: a
/// machinery failure leaves the execution standing (the
/// pre-verification behaviour), a verdict failure means the
/// content must be withheld.
#[derive(Debug)]
pub enum VerifiedRecordError {
    /// The recording machinery failed.
    Flow(FlowError),
    /// A declared verifier failed; withhold the content.
    Failed(VerificationFailure),
}

impl From<FlowError> for VerifiedRecordError {
    fn from(error: FlowError) -> VerifiedRecordError {
        VerifiedRecordError::Flow(error)
    }
}

impl fmt::Display for VerifiedRecordError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifiedRecordError::Flow(error) => write!(formatter, "{error}"),
            VerifiedRecordError::Failed(failure) => write!(formatter, "{failure}"),
        }
    }
}

/// Evaluate every verifier the contract declares over
/// `content`, in declaration order; the first failure wins.
/// On success, returns the content's digest.
pub fn verify_result(
    contract: &ToolContract,
    content: &Value,
) -> Result<String, VerificationFailure> {
    let digest = content_digest(content);
    for verifier in &contract.verifies {
        check_one(contract, verifier, content, &digest)?;
    }
    Ok(digest)
}

fn failure(
    contract: &ToolContract,
    check: &str,
    expected: String,
    received: String,
    digest: &str,
) -> VerificationFailure {
    VerificationFailure {
        tool: contract.name.clone(),
        check: check.to_string(),
        expected,
        received,
        content_digest: digest.to_string(),
    }
}

fn check_one(
    contract: &ToolContract,
    verifier: &ResultVerifier,
    content: &Value,
    digest: &str,
) -> Result<(), VerificationFailure> {
    match verifier {
        ResultVerifier::ContentDigest { sha256 } => {
            if digest == sha256 {
                Ok(())
            } else {
                Err(failure(
                    contract,
                    "content-digest",
                    format!("content digest {sha256}"),
                    format!("content digest {digest}"),
                    digest,
                ))
            }
        }
        ResultVerifier::CountMatches { count, items } => {
            let Some(object) = content.as_object() else {
                return Err(failure(
                    contract,
                    "count-matches",
                    format!("an object holding {count} and {items}"),
                    format!("a {}", type_name(content)),
                    digest,
                ));
            };
            let Some(declared) = object.get(count).and_then(as_count) else {
                return Err(failure(
                    contract,
                    "count-matches",
                    format!("{count} as a non-negative integer"),
                    match object.get(count) {
                        Some(value) => format!("{count} as a {}", type_name(value)),
                        None => format!("no {count} field"),
                    },
                    digest,
                ));
            };
            let Some(entries) = object.get(items).and_then(Value::as_array) else {
                return Err(failure(
                    contract,
                    "count-matches",
                    format!("{items} as an array"),
                    match object.get(items) {
                        Some(value) => format!("{items} as a {}", type_name(value)),
                        None => format!("no {items} field"),
                    },
                    digest,
                ));
            };
            if declared == entries.len() as u64 {
                Ok(())
            } else {
                Err(failure(
                    contract,
                    "count-matches",
                    format!("{count} = {} (the length of {items})", entries.len()),
                    format!("{count} = {declared}"),
                    digest,
                ))
            }
        }
        ResultVerifier::Fields { fields } => {
            let Some(object) = content.as_object() else {
                return Err(failure(
                    contract,
                    "fields",
                    "an object holding the declared fields".to_string(),
                    format!("a {}", type_name(content)),
                    digest,
                ));
            };
            for field in fields {
                match object.get(&field.name) {
                    None => {
                        return Err(failure(
                            contract,
                            "fields",
                            format!("field {} of type {}", field.name, kind_name(field.kind)),
                            format!("no field {}", field.name),
                            digest,
                        ));
                    }
                    Some(value) if !kind_matches(field.kind, value) => {
                        return Err(failure(
                            contract,
                            "fields",
                            format!("field {} of type {}", field.name, kind_name(field.kind)),
                            format!("field {} of type {}", field.name, type_name(value)),
                            digest,
                        ));
                    }
                    Some(_) => {}
                }
            }
            Ok(())
        }
    }
}

/// A JSON value read as a count: a non-negative integer.
/// Floats and negative numbers are not counts.
fn as_count(value: &Value) -> Option<u64> {
    match value.as_u64() {
        Some(count) => Some(count),
        None => value
            .as_i64()
            .filter(|count| *count >= 0)
            .map(|count| count as u64),
    }
}

fn kind_matches(kind: FieldKind, value: &Value) -> bool {
    match kind {
        FieldKind::String => value.is_string(),
        FieldKind::Bool => value.is_boolean(),
        FieldKind::Number => value.is_number(),
        FieldKind::Array => value.is_array(),
        FieldKind::Object => value.is_object(),
        FieldKind::Null => value.is_null(),
    }
}

fn kind_name(kind: FieldKind) -> &'static str {
    match kind {
        FieldKind::String => "string",
        FieldKind::Bool => "bool",
        FieldKind::Number => "number",
        FieldKind::Array => "array",
        FieldKind::Object => "object",
        FieldKind::Null => "null",
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
