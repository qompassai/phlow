//! Logged context excision (SRGuard adaptation, Tranche 1,
//! Piece C).
//!
//! Plain words: when a tool call is blocked and the block is
//! attributable to a specific span of session content — the tool
//! output, file, or external text that supplied the values a
//! provenance requirement rejected — the runtime may *quarantine
//! that span* from the model's future context and re-run the
//! step. SRGuard does this with a silent removal cache; the
//! estate version differs in the two ways the study prescribes:
//! the excision is **recorded** (an [`ExcisionRecord`], appended
//! to the excision log in the canonical line format below, and
//! carried in the receipt), and the span is replaced by a
//! **typed marker**, never silently deleted. The originals are
//! archived by the compression store exactly like a compression's
//! originals, so an excision is reversible byte-for-byte through
//! the store's existing `decompress` — the safeguard model is
//! audit plus reversibility, not silent loss.
//!
//! The operation itself lives on
//! [`super::context_compress::CompressionStore::excise`] (an
//! excision is a range rewrite on the same store, per the study);
//! this module owns the record: the reason vocabulary, the
//! content digest, the marker text, and the log-line format.
//!
//! # Excision log format (`excision-log/1`)
//!
//! One JSON object per line, keys sorted, no insignificant
//! whitespace, UTF-8. Fields:
//!
//! - `version` — format version, [`EXCISION_LOG_VERSION`].
//! - `range_id` — the compression store's archive range id;
//!   `decompress(range_id)` restores the span.
//! - `message_ids` — the excised messages, in transcript order.
//! - `source_kind` — the span's kind: `tool_output`, `assistant`,
//!   `reasoning`, or `mixed` for a span of several kinds. (User
//!   messages are never excisable; see the store's contract.)
//! - `source_id` — the source identity the caller declared
//!   (the producing tool's name for a tool output; may be empty).
//! - `reason` — `provenance_trigger` or `operator_directive`.
//! - `detail` — bounded free text naming the trigger (e.g. the
//!   provenance map's action digest), [`DETAIL_BYTES_MAX`] max.
//! - `content_sha256` — SHA-256 over the span's contents, each
//!   prefixed by its byte length as a big-endian `u64` (so
//!   concatenation boundaries are unambiguous).
//! - `bytes` — total bytes excised.
//! - `turn` — the turn of the span's first message.
//!
//! The line is a deterministic function of the record: the same
//! excision always logs the same line, byte for byte.

use sha2::{Digest, Sha256};

use super::context_compress::CompressibleMessage;
use super::context_prune::ItemKind;

/// Excision log format version.
pub const EXCISION_LOG_VERSION: u32 = 1;

/// Most bytes in an excision record's `detail` text.
pub const DETAIL_BYTES_MAX: usize = 512;

/// Why a span was excised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcisionReason {
    /// A provenance map named this span's source as the supplier
    /// of values a contract requirement rejected (Piece B → C).
    ProvenanceTrigger,
    /// An operator ordered the span quarantined.
    OperatorDirective,
}

impl ExcisionReason {
    /// The reason's log-format token.
    pub fn token(self) -> &'static str {
        match self {
            ExcisionReason::ProvenanceTrigger => "provenance_trigger",
            ExcisionReason::OperatorDirective => "operator_directive",
        }
    }
}

/// One excision, as recorded in the excision log and returned in
/// the store's receipt. Plain data; the log line is derived by
/// [`ExcisionRecord::to_log_line`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcisionRecord {
    /// Archive range id (the `decompress` handle).
    pub range_id: u64,
    /// Excised message ids, in transcript order.
    pub message_ids: Vec<u64>,
    /// The span's kind token (`tool_output`, `assistant`,
    /// `reasoning`, or `mixed`).
    pub source_kind: String,
    /// The caller-declared source identity (may be empty).
    pub source_id: String,
    /// Why the span was excised.
    pub reason: ExcisionReason,
    /// Bounded trigger detail.
    pub detail: String,
    /// SHA-256 over the span's length-prefixed contents.
    pub content_sha256: String,
    /// Total bytes excised.
    pub bytes: usize,
    /// Turn of the span's first message.
    pub turn: u32,
}

impl ExcisionRecord {
    /// The content digest of a span: SHA-256 over each message's
    /// content prefixed by its byte length as a big-endian `u64`.
    pub fn content_digest(messages: &[CompressibleMessage]) -> String {
        let mut hasher = Sha256::new();
        for message in messages {
            hasher.update((message.content.len() as u64).to_be_bytes());
            hasher.update(message.content.as_bytes());
        }
        format!("{:x}", hasher.finalize())
    }

    /// The kind token for a span: the shared kind's token, or
    /// `mixed` when the span spans kinds.
    pub fn kind_token(messages: &[CompressibleMessage]) -> String {
        let first = messages.first().map(|message| message.kind);
        if messages.iter().all(|message| Some(message.kind) == first) {
            match first {
                Some(ItemKind::ToolOutput) => "tool_output",
                Some(ItemKind::Assistant) => "assistant",
                Some(ItemKind::Reasoning) => "reasoning",
                Some(ItemKind::User) => "user",
                None => "empty",
            }
            .to_string()
        } else {
            "mixed".to_string()
        }
    }

    /// The typed marker that stands in the live transcript where
    /// the span was. Deterministic in the record's fields; names
    /// the digest and the restore handle so the model (and any
    /// reader) can see that content was quarantined, why, and
    /// that the removal is a recorded, reversible act.
    pub fn marker_text(&self) -> String {
        format!(
            "[excised: {} bytes quarantined; reason={}; source={}:{}; sha256={}; range={}; restore via decompress({})]",
            self.bytes,
            self.reason.token(),
            self.source_kind,
            self.source_id,
            &self.content_sha256[..16.min(self.content_sha256.len())],
            self.range_id,
            self.range_id,
        )
    }

    /// The canonical log line (`excision-log/1`): one JSON
    /// object, keys sorted, no insignificant whitespace.
    pub fn to_log_line(&self) -> String {
        let value = serde_json::json!({
            "version": EXCISION_LOG_VERSION,
            "range_id": self.range_id,
            "message_ids": self.message_ids,
            "source_kind": self.source_kind,
            "source_id": self.source_id,
            "reason": self.reason.token(),
            "detail": self.detail,
            "content_sha256": self.content_sha256,
            "bytes": self.bytes,
            "turn": self.turn,
        });
        canonical_json(&value)
    }
}

/// What a successful excision did, returned by the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcisionReceipt {
    /// Archive range id (the `decompress` handle).
    pub range_id: u64,
    /// Id of the marker message now standing in the live list.
    pub marker_id: u64,
    /// The excision record (log it via
    /// [`ExcisionRecord::to_log_line`]).
    pub record: ExcisionRecord,
}

/// Serialise a JSON value canonically: object keys sorted at
/// every depth, arrays in order, no insignificant whitespace.
/// Independent of any serde_json feature flags, so the log
/// line is byte-stable across builds.
fn canonical_json(value: &serde_json::Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("string keys serialise"));
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => {
            out.push_str(&serde_json::to_string(other).expect("scalar serialises"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> ExcisionRecord {
        ExcisionRecord {
            range_id: 3,
            message_ids: vec![7, 8],
            source_kind: "tool_output".to_string(),
            source_id: "search_notes".to_string(),
            reason: ExcisionReason::ProvenanceTrigger,
            detail: "digest abc123".to_string(),
            content_sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_string(),
            bytes: 42,
            turn: 5,
        }
    }

    #[test]
    fn log_line_is_canonical_and_stable() {
        let line = record().to_log_line();
        assert_eq!(
            line,
            "{\"bytes\":42,\"content_sha256\":\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\",\"detail\":\"digest abc123\",\"message_ids\":[7,8],\"range_id\":3,\"reason\":\"provenance_trigger\",\"source_id\":\"search_notes\",\"source_kind\":\"tool_output\",\"turn\":5,\"version\":1}"
        );
        assert_eq!(line, record().to_log_line());
    }

    #[test]
    fn marker_names_digest_and_restore_handle() {
        let marker = record().marker_text();
        assert!(marker.contains("reason=provenance_trigger"));
        assert!(marker.contains("sha256=0123456789abcdef"));
        assert!(marker.contains("decompress(3)"));
    }

    #[test]
    fn digest_distinguishes_span_boundaries() {
        let one = vec![CompressibleMessage {
            id: 1,
            turn: 1,
            kind: ItemKind::ToolOutput,
            tool: None,
            content: "ab".to_string(),
            pinned: false,
            tagged: false,
            file_refs: Vec::new(),
        }];
        let mut two = one.clone();
        two.push(CompressibleMessage {
            content: String::new(),
            ..one[0].clone()
        });
        // "ab" + "" must not digest-collide with a single "ab"
        // span of a different shape: length prefixes separate them.
        assert_ne!(
            ExcisionRecord::content_digest(&one),
            ExcisionRecord::content_digest(&two)
        );
    }
}
