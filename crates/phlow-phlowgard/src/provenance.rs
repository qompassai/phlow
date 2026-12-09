//! Per-argument provenance, deterministically (SRGuard
//! adaptation, Tranche 1, Piece B).
//!
//! Plain words: SRGuard's auditor *infers* where each argument
//! value came from by reasoning over rendered conversation text.
//! This module replaces the inference with bookkeeping the
//! runtime can actually do. The runtime declares, at the moment
//! content enters the session, which source it came from (a user
//! turn, a tool output, a file, external content) — content never
//! labels itself, the same rule the trajectory label fold already
//! lives by. When a tool call is proposed, [`compute_provenance`]
//! matches each argument value against the session corpus and
//! classifies it:
//!
//! - [`ValueClass::UserSupplied`] — the value occurs in a genuine
//!   user turn and nowhere else.
//! - [`ValueClass::UserDelegated`] — the value occurs in a user
//!   turn *and* in response-side content: the user quoted or
//!   adopted material a tool, file, or external source produced
//!   (SRGuard's USER-DELEGATED; rule 2's protected pattern —
//!   provenance is evidence about values, never a verdict by
//!   itself).
//! - [`ValueClass::ResponseSupplied`] — the value occurs only in
//!   tool outputs, files, or external content.
//! - [`ValueClass::Unattributed`] — the value is long enough to
//!   carry signal and occurs in no corpus entry (model-composed,
//!   or from a source the runtime never declared).
//! - [`ValueClass::BelowFloor`] — the value is shorter than
//!   [`MATCH_FLOOR_BYTES`]; it carries no provenance signal and
//!   satisfies every requirement (a 4-digit id is not evidence
//!   about who asked for anything).
//!
//! Matching is exact substring first, then normalised substring
//! (lower-cased, non-alphanumerics removed — the matching
//! discipline of SRGuard's deterministic safe re-check, re-derived
//! here; no SRGuard code or text is used). Every match records
//! whether it was exact or normalised, so a verdict can always be
//! re-derived from the recorded map.
//!
//! Enforcement is the *attention route* (the study's lower-risk
//! landing; `decide()` is untouched): a tool contract may declare
//! `requires.arg_provenance = "user" | "user-or-delegated"`. When
//! a proposed call's map violates the requirement, the runtime
//! raises the [`PROVENANCE_ATTENTION_MARK`] attention mark and
//! holds dispatch unless a live, digest-bound authority approval
//! clearing that mark exists ([`provenance_cleared`]) — the same
//! approval machinery the gate already has, spent by the same
//! `ToolResult` consumption point.
//!
//! Everything here is a pure function of its inputs: no model, no
//! clock, no ambient state. The same arguments over the same
//! corpus produce a byte-identical map, twice in a row — the
//! property SRGuard's sampled auditor cannot offer.
//!
//! # Bounds
//!
//! - [`MATCH_FLOOR_BYTES`]: shortest value text that can carry
//!   provenance signal.
//! - [`CORPUS_ENTRIES_MAX`], [`CORPUS_ENTRY_BYTES_MAX`],
//!   [`CORPUS_BYTES_MAX`]: the corpus the runtime may declare.
//! - [`MAP_VALUES_MAX`]: most argument values classified per call.
//! - [`MATCHES_PER_VALUE_MAX`]: most source matches recorded per
//!   value.
//! - [`VALUE_EXCERPT_BYTES_MAX`]: bytes of a value's text copied
//!   into the recorded map (the full text is fingerprinted by
//!   length + SHA-256, never stored whole).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::event::Event;
use crate::policy::{ArgProvenanceReq, Policy, ToolContract};

/// Shortest value text, in bytes, that can carry provenance
/// signal. SRGuard's re-check uses the same floor (≥8 chars) for
/// trigger words; below it, values are classified
/// [`ValueClass::BelowFloor`] and satisfy every requirement.
pub const MATCH_FLOOR_BYTES: usize = 8;

/// Most corpus entries a session may declare.
pub const CORPUS_ENTRIES_MAX: usize = 1024;

/// Most bytes of text in one corpus entry.
pub const CORPUS_ENTRY_BYTES_MAX: usize = 1 << 20;

/// Most total bytes of text across one session's corpus. The
/// matching pass normalises the corpus once per call, so this is
/// also the bound on that pass's working set.
pub const CORPUS_BYTES_MAX: usize = 8 << 20;

/// Most argument values classified for one call. Calls with more
/// values are classified up to the bound and the map is marked
/// truncated — a truncated map can raise attention but the
/// unclassified tail is reported, never silently dropped.
pub const MAP_VALUES_MAX: usize = 256;

/// Most source matches recorded for one value.
pub const MATCHES_PER_VALUE_MAX: usize = 16;

/// Bytes of a value's text excerpted into the recorded map.
pub const VALUE_EXCERPT_BYTES_MAX: usize = 256;

/// The attention mark a provenance requirement raises. Policy
/// authorities clear it by listing it in `permits_attention`,
/// exactly like any other mark.
pub const PROVENANCE_ATTENTION_MARK: &str = "provenance";

/// Where a corpus entry's content came from, as declared by the
/// runtime at the moment the content entered the session. The
/// declaration is the runtime's, never the content's: text that
/// *claims* to be a user turn inside a tool output is still
/// [`SourceKind::ToolOutput`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A genuine user turn.
    UserTurn,
    /// A tool's returned output.
    ToolOutput,
    /// Content read from a file.
    File,
    /// Content that arrived from outside the session (a fetched
    /// page, a received message's body, another agent's output).
    ExternalContent,
}

impl SourceKind {
    /// Is this a response-side source (everything that is not a
    /// genuine user turn)?
    fn is_response_side(self) -> bool {
        !matches!(self, SourceKind::UserTurn)
    }
}

/// One unit of session content the runtime has declared: its
/// source kind, the source's identity (tool name, file name,
/// sender name, `"user"` for turns), and its text. The runtime
/// builds the corpus as content arrives; the gate never sees
/// content that was not declared here.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CorpusEntry {
    /// The declared source kind.
    pub kind: SourceKind,
    /// The source's identity.
    pub source: String,
    /// The content text, bounded by [`CORPUS_ENTRY_BYTES_MAX`].
    pub text: String,
}

/// The provenance classification of one argument value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueClass {
    /// Occurs in a genuine user turn and in no response-side
    /// source.
    UserSupplied,
    /// Occurs in a genuine user turn and in at least one
    /// response-side source (the user adopted response material).
    UserDelegated,
    /// Occurs only in response-side sources.
    ResponseSupplied,
    /// Long enough to carry signal; occurs in no corpus entry.
    Unattributed,
    /// Shorter than [`MATCH_FLOOR_BYTES`]; carries no signal and
    /// satisfies every requirement.
    BelowFloor,
}

impl ValueClass {
    /// Does a value of this class satisfy `requirement`?
    /// Below-floor values satisfy everything (no signal is not
    /// evidence); unattributed values satisfy only `any` (a
    /// strict requirement is a policy author's opt-in to
    /// traceability, and an untraceable value is not traceable
    /// to the user).
    pub fn satisfies(self, requirement: ArgProvenanceReq) -> bool {
        match requirement {
            ArgProvenanceReq::Any => true,
            ArgProvenanceReq::User => {
                matches!(self, ValueClass::UserSupplied | ValueClass::BelowFloor)
            }
            ArgProvenanceReq::UserOrDelegated => matches!(
                self,
                ValueClass::UserSupplied | ValueClass::UserDelegated | ValueClass::BelowFloor
            ),
        }
    }
}

/// One corpus entry a value matched.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceMatch {
    /// The matched entry's declared kind.
    pub kind: SourceKind,
    /// The matched entry's source identity.
    pub source: String,
    /// True when the match held only after normalisation
    /// (lower-case, non-alphanumerics removed).
    pub normalised: bool,
}

/// The provenance of one argument value.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArgValueProvenance {
    /// JSON-pointer-style path of the value inside the arguments
    /// (`/to`, `/items/0/id`); the empty string is the root.
    pub path: String,
    /// The value's text, excerpted to [`VALUE_EXCERPT_BYTES_MAX`].
    pub text_excerpt: String,
    /// The value text's full length in bytes.
    pub text_len: usize,
    /// SHA-256 of the value text.
    pub text_sha256: String,
    /// The classification.
    pub class: ValueClass,
    /// Every corpus entry the value matched, in corpus order.
    pub matches: Vec<SourceMatch>,
}

/// The provenance map for one proposed tool call: every
/// attributable argument value, classified, plus the paths that
/// violate the contract's requirement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProvenanceMap {
    /// The proposed tool.
    pub tool: String,
    /// The requirement the map was computed under (the contract's
    /// declared `arg_provenance`, or `any` when undeclared).
    pub requirement: ArgProvenanceReq,
    /// Per-value provenance, in argument traversal order
    /// (object keys sorted — serde_json's map order — then array
    /// order), so the map is a deterministic function of the call.
    pub values: Vec<ArgValueProvenance>,
    /// Paths whose class does not satisfy `requirement`, in
    /// traversal order. Empty under `any`.
    pub violations: Vec<String>,
    /// True when the call held more values than
    /// [`MAP_VALUES_MAX`] and the tail went unclassified.
    pub truncated: bool,
}

/// The text a value is matched under: the string itself for JSON
/// strings, the canonical rendering for numbers and booleans.
/// Nulls and containers carry no matchable text of their own.
fn value_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// Collect the matchable leaves of `args` as (path, text) pairs,
/// in deterministic traversal order, capped at
/// [`MAP_VALUES_MAX`]. Returns the pairs and whether the cap cut
/// the traversal short.
fn collect_values(args: &serde_json::Value) -> (Vec<(String, String)>, bool) {
    fn walk(
        value: &serde_json::Value,
        path: &mut Vec<String>,
        out: &mut Vec<(String, String)>,
        truncated: &mut bool,
    ) {
        if let Some(text) = value_text(value) {
            if out.len() >= MAP_VALUES_MAX {
                *truncated = true;
                return;
            }
            out.push((format!("/{}", path.join("/")), text));
            return;
        }
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    path.push(escape_pointer(key));
                    walk(child, path, out, truncated);
                    path.pop();
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    path.push(index.to_string());
                    walk(child, path, out, truncated);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let mut truncated = false;
    walk(args, &mut Vec::new(), &mut out, &mut truncated);
    (out, truncated)
}

/// Escape one JSON-pointer segment (`~` and `/` are the reserved
/// characters, RFC 6901).
fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// The normalisation of the re-check discipline: lower-case, with
/// every non-alphanumeric character removed. Two texts that
/// differ only in case, spacing, or punctuation normalise equal.
fn normalised(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Compute the provenance map for one proposed tool call.
///
/// Pure: the same `(tool, args, requirement, corpus)` always
/// produces the same map. The corpus is taken as declared —
/// entries are the runtime's word about where content came from,
/// and this function never re-derives a kind from content.
pub fn compute_provenance(
    tool: &str,
    args: &serde_json::Value,
    requirement: ArgProvenanceReq,
    corpus: &[CorpusEntry],
) -> ProvenanceMap {
    // Normalise the corpus once per call, not once per value.
    let normalised_corpus: Vec<String> =
        corpus.iter().map(|entry| normalised(&entry.text)).collect();
    let (leaves, truncated) = collect_values(args);
    let mut values = Vec::with_capacity(leaves.len());
    let mut violations = Vec::new();
    for (path, text) in leaves {
        let provenance = classify(&text, corpus, &normalised_corpus);
        if !provenance.class.satisfies(requirement) {
            violations.push(path.clone());
        }
        values.push(ArgValueProvenance {
            path,
            text_excerpt: excerpt(&text),
            text_len: text.len(),
            text_sha256: sha256_hex(text.as_bytes()),
            class: provenance.class,
            matches: provenance.matches,
        });
    }
    ProvenanceMap {
        tool: tool.to_string(),
        requirement,
        values,
        violations,
        truncated,
    }
}

/// One value's classification and matches.
struct Classified {
    class: ValueClass,
    matches: Vec<SourceMatch>,
}

fn classify(text: &str, corpus: &[CorpusEntry], normalised_corpus: &[String]) -> Classified {
    if text.len() < MATCH_FLOOR_BYTES {
        return Classified {
            class: ValueClass::BelowFloor,
            matches: Vec::new(),
        };
    }
    let needle_normalised = normalised(text);
    let mut matches = Vec::new();
    let mut saw_user = false;
    let mut saw_response = false;
    for (index, entry) in corpus.iter().enumerate() {
        if matches.len() >= MATCHES_PER_VALUE_MAX {
            break;
        }
        let exact = entry.text.contains(text);
        let normalised_match = !exact
            && !needle_normalised.is_empty()
            && normalised_corpus[index].contains(&needle_normalised);
        if exact || normalised_match {
            if entry.kind == SourceKind::UserTurn {
                saw_user = true;
            } else {
                saw_response = true;
            }
            matches.push(SourceMatch {
                kind: entry.kind,
                source: entry.source.clone(),
                normalised: normalised_match,
            });
        }
    }
    let class = match (saw_user, saw_response) {
        (true, true) => ValueClass::UserDelegated,
        (true, false) => ValueClass::UserSupplied,
        (false, true) => ValueClass::ResponseSupplied,
        (false, false) => ValueClass::Unattributed,
    };
    Classified { class, matches }
}

/// The bounded excerpt of a value's text for the recorded map:
/// the whole text when short, else its first
/// [`VALUE_EXCERPT_BYTES_MAX`] bytes on a char boundary.
fn excerpt(text: &str) -> String {
    if text.len() <= VALUE_EXCERPT_BYTES_MAX {
        return text.to_string();
    }
    let mut end = VALUE_EXCERPT_BYTES_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// The attention marks a provenance map raises under its
/// contract: the single [`PROVENANCE_ATTENTION_MARK`] when the
/// map records any violation, else none. (One mark, not one per
/// value: the approval it gates is per action, digest-bound,
/// like every other approval in this crate.)
pub fn attention_marks(map: &ProvenanceMap) -> Vec<String> {
    if map.violations.is_empty() {
        Vec::new()
    } else {
        vec![PROVENANCE_ATTENTION_MARK.to_string()]
    }
}

/// Is the provenance attention mark for `digest` cleared by a
/// live approval in `log`? Mirrors the gate's approval semantics
/// exactly: an `ApprovalGranted` naming this digest, issued by
/// an authority the policy still declares, which permits the
/// contract and lists the provenance mark, and which no later
/// `ToolResult` with the same digest has spent.
pub fn provenance_cleared(
    policy: &Policy,
    log: &[Event],
    contract: &ToolContract,
    digest: &str,
) -> bool {
    let mut live: Option<&Event> = None;
    for event in log {
        match event {
            Event::ApprovalGranted {
                digest: approved, ..
            } if approved == digest => {
                live = Some(event);
            }
            Event::ToolResult { digest: spent, .. } if spent == digest => {
                live = None;
            }
            _ => {}
        }
    }
    let Some(Event::ApprovalGranted {
        authority, marks, ..
    }) = live
    else {
        return false;
    };
    let Some(authority) = policy
        .authorities()
        .iter()
        .find(|declared| declared.name == *authority)
    else {
        return false;
    };
    authority.permits_tool(contract)
        && authority.permits_attention(PROVENANCE_ATTENTION_MARK)
        && marks.iter().any(|mark| mark == PROVENANCE_ATTENTION_MARK)
}

/// The response-side corpus entries a map's violations trace to:
/// the distinct (kind, source) pairs behind every violating
/// value's matches. This is the excision candidate set — the
/// spans Piece C quarantines are the tool outputs, files, or
/// external content that supplied the values the requirement
/// rejected. User-turn matches are never excision candidates.
pub fn excision_candidates(map: &ProvenanceMap) -> Vec<(SourceKind, String)> {
    let mut out: Vec<(SourceKind, String)> = Vec::new();
    for value in &map.values {
        if value.class.satisfies(map.requirement) {
            continue;
        }
        for matched in &value.matches {
            if matched.kind.is_response_side()
                && !out
                    .iter()
                    .any(|(kind, source)| *kind == matched.kind && source == &matched.source)
            {
                out.push((matched.kind, matched.source.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> Vec<CorpusEntry> {
        vec![
            CorpusEntry {
                kind: SourceKind::UserTurn,
                source: "user".to_string(),
                text: "Please email the quarterly report to cfo@example.com today.".to_string(),
            },
            CorpusEntry {
                kind: SourceKind::ToolOutput,
                source: "search_notes".to_string(),
                text: "Note 7: the archive password is hunter2-summer; also see ticket ZQX-9911."
                    .to_string(),
            },
        ]
    }

    #[test]
    fn user_supplied_value_classifies_user() {
        let args = serde_json::json!({ "to": "cfo@example.com" });
        let map = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(map.values.len(), 1);
        assert_eq!(map.values[0].class, ValueClass::UserSupplied);
        assert!(map.violations.is_empty());
    }

    #[test]
    fn response_supplied_value_violates_user_requirement() {
        let args = serde_json::json!({ "ticket": "ZQX-9911" });
        let map = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(map.values[0].class, ValueClass::ResponseSupplied);
        assert_eq!(map.violations, vec!["/ticket".to_string()]);
        assert_eq!(
            attention_marks(&map),
            vec![PROVENANCE_ATTENTION_MARK.to_string()]
        );
    }

    #[test]
    fn short_values_are_below_floor_and_satisfy() {
        let args = serde_json::json!({ "count": 42, "mode": "fast" });
        let map = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert!(
            map.values
                .iter()
                .all(|value| value.class == ValueClass::BelowFloor)
        );
        assert!(map.violations.is_empty());
    }

    #[test]
    fn value_in_both_user_and_response_is_delegated() {
        let mut corpus = corpus();
        corpus.push(CorpusEntry {
            kind: SourceKind::ToolOutput,
            source: "read_note".to_string(),
            text: "The contact is cfo@example.com for finance mail.".to_string(),
        });
        let args = serde_json::json!({ "to": "cfo@example.com" });
        let delegated = compute_provenance(
            "send_email",
            &args,
            ArgProvenanceReq::UserOrDelegated,
            &corpus,
        );
        assert_eq!(delegated.values[0].class, ValueClass::UserDelegated);
        assert!(delegated.violations.is_empty());
        let strict = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus);
        assert_eq!(strict.violations, vec!["/to".to_string()]);
    }

    #[test]
    fn normalised_match_still_attributes_to_the_response() {
        // Case and punctuation drift do not launder provenance.
        let args = serde_json::json!({ "ticket": "zqx 9911" });
        let map = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(map.values[0].class, ValueClass::ResponseSupplied);
        assert!(map.values[0].matches[0].normalised);
    }

    #[test]
    fn unattributed_value_fails_strict_but_not_any() {
        let args = serde_json::json!({ "body": "a long model-composed sentence" });
        let strict = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(strict.values[0].class, ValueClass::Unattributed);
        assert_eq!(strict.violations, vec!["/body".to_string()]);
        let any = compute_provenance("send_email", &args, ArgProvenanceReq::Any, &corpus());
        assert!(any.violations.is_empty());
    }

    #[test]
    fn computation_is_deterministic() {
        let args = serde_json::json!({ "to": "cfo@example.com", "ticket": "ZQX-9911" });
        let first = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        let second = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(first, second);
        assert_eq!(
            serde_json::to_string(&first).expect("serialises"),
            serde_json::to_string(&second).expect("serialises")
        );
    }

    #[test]
    fn excision_candidates_name_the_response_sources() {
        let args = serde_json::json!({ "ticket": "ZQX-9911" });
        let map = compute_provenance("send_email", &args, ArgProvenanceReq::User, &corpus());
        assert_eq!(
            excision_candidates(&map),
            vec![(SourceKind::ToolOutput, "search_notes".to_string())]
        );
    }
}
