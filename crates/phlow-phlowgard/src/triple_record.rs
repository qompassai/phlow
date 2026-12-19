//! Gate-triple recording: the corpus layer the typed-plans
//! programme was missing (corpus measurement of record:
//! `~/workspace/typed-plans-corpus-20261211/REPORT.md`).
//!
//! Plain words: the estate's only labelled plan corpus was 26
//! hand-authored one-step cases whose labels are `decide()`'s own
//! outputs — a corpus no screening surface can demonstrate value
//! on, because the verdict is a deterministic function of the
//! stated facts and `decide()` is free and already runs on every
//! action. What was missing is a corpus of *real* gate traffic:
//! multi-step sessions, `phlow_*` plans included, with outcome
//! labels `decide()` does not itself produce. This module is the
//! recorder for that traffic.
//!
//! # What is recorded
//!
//! Three line kinds, one JSON object per line, appended to one
//! file per recorder:
//!
//! - `proposal` — one per gate proposal: the state summary
//!   *before* the proposal (folded label, recorded effects, log
//!   length, and the session's prior verdict counts), the action
//!   in redacted shape form (see below), and the verdict
//!   (`decide()`'s decision and reason codes, or the MCP face's
//!   identical fold through [`Trajectory::propose`]).
//! - `execution` — one per resolved call, linked to its proposal
//!   by sequence number: whether the allowed call's result
//!   actually entered the trajectory, was routed, was executed
//!   without entering, stood blocked, or failed. An allowed call
//!   whose execution fails is a label `decide()` cannot produce:
//!   the gate said yes and the world said no.
//! - `session_end` — one per finished session: final state
//!   summary and the session's verdict/execution counts. The
//!   assembler ([`assemble_corpus`]) joins these into triples
//!   whose downstream fields (a block *later* in the session, the
//!   session's completion) are likewise outside `decide()`'s
//!   one-action fold.
//!
//! `human_label` is carried as `null` on every triple: no human
//! verdict exists for automated traffic, and the field is where
//! one lands when an operator annotates a recorded session. The
//! corpus never fabricates the judgment it does not have.
//!
//! # Redaction at capture time
//!
//! Argument *values* are never written. A tool call's arguments
//! are projected to shape: per key, the value's class, byte
//! length, and element count, plus the names of any secret shapes
//! the value matches. The shape scan is the estate's reference
//! net (the M1+M7 externalisation design's classes): private-key
//! blocks, token prefixes, AWS key ids, JWTs, Bearer credentials,
//! keyword assignments with an identifier-boundary guard (so
//! `token_count` is a key name, not a leak), and URL userinfo.
//! A match records the *class name only* — the value itself
//! appears in no form, not even hashed: a digest of a
//! low-entropy secret is a brute-force oracle, so string values
//! get lengths, never digests. The one digest carried is the
//! gate's own action digest, which the trajectory log already
//! records in production today.
//!
//! # Determinism
//!
//! Lines are canonical JSON ([`canonical_json`]: object keys
//! sorted recursively, compact separators) and carry no
//! wall-clock anywhere — ordering is by per-session logical
//! sequence numbers. Serialising the same record twice yields
//! the same bytes, and [`assemble_corpus`] over the same lines
//! yields a byte-identical corpus.
//!
//! # Cost and failure posture
//!
//! Recording is opt-in: nothing in this module runs unless a
//! face is handed a [`TripleRecorder`] (the binaries build one
//! only when `PHLOW_TRIPLE_RECORD` names a file — see
//! [`TripleRecorder::from_env`]). With no recorder installed the
//! gate paths are byte-identical to before. With one installed,
//! each proposal costs one extra fold (the state summary) and
//! one line write. Recording never fails the gate: a write error
//! is counted ([`TripleRecorder::dropped`]) and swallowed — a
//! corpus is evidence, not a control, and evidence collection
//! must not become an availability dependency of the gate it
//! observes. `decide()` is untouched and never reads this
//! module; the recorder consumes `Decision` values, it does not
//! influence them.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::event::ProposedAction;
use crate::gate::{BlockReason, Decision};
use crate::label::LabelSnapshot;

/// Environment variable naming the record file. Unset (or
/// empty) means recording is off.
pub const TRIPLE_RECORD_ENV: &str = "PHLOW_TRIPLE_RECORD";

/// Environment variable naming the run id recorded lines carry.
pub const TRIPLE_RUN_ID_ENV: &str = "PHLOW_TRIPLE_RUN_ID";

/// Record format version, carried on every line.
pub const FORMAT_VERSION: u32 = 1;

/// Most argument keys a projection carries; the rest are counted
/// in `keys_omitted`.
const ARG_KEYS_MAX: usize = 32;

/// Longest argument key name a projection reproduces.
const ARG_KEY_CHARS_MAX: usize = 64;

/// Deepest argument nesting a projection describes; deeper
/// values are summarised as their class alone.
const ARG_DEPTH_MAX: usize = 2;

/// Serialise `value` as canonical JSON: object keys sorted
/// recursively at every depth, compact separators. A pure
/// function of the value — the same value always yields the
/// same bytes, whatever map order it was built with.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            out.push_str(&serde_json::to_string(s).expect("a string serialises"));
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
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("a key serialises"));
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
    }
}

/// The stable code name of a block reason — the vocabulary the
/// corpus measurement used, so old and new corpora compare.
pub fn reason_code(reason: &BlockReason) -> &'static str {
    match reason {
        BlockReason::NoContract { .. } => "NoContract",
        BlockReason::NoDestination { .. } => "NoDestination",
        BlockReason::AudienceMissing { .. } => "AudienceMissing",
        BlockReason::AudienceUnresolvable { .. } => "AudienceUnresolvable",
        BlockReason::TrustTooLow { .. } => "TrustTooLow",
        BlockReason::EffectsMissing { .. } => "EffectsMissing",
        BlockReason::EffectsExcluded { .. } => "EffectsExcluded",
        BlockReason::AttentionRequired { .. } => "AttentionRequired",
        BlockReason::PolicyMismatch { .. } => "PolicyMismatch",
        BlockReason::NoActiveStep { .. } => "NoActiveStep",
        BlockReason::StepScopeDenied { .. } => "StepScopeDenied",
        BlockReason::CapabilityDenied { .. } => "CapabilityDenied",
        BlockReason::TaintFloorExceeded { .. } => "TaintFloorExceeded",
    }
}

/// Scan `text` for secret shapes and return the class names
/// found, in scan order, deduplicated. The estate's reference
/// net (M1+M7 design): deterministic manual scanning, no regex.
/// This is a net, not a proof — its job here is narrower than
/// redaction: the recorder stores no values at all, so a match
/// only ever *adds a class name* to a value's shape entry.
pub fn secret_shape_flags(text: &str) -> Vec<&'static str> {
    let mut flags: Vec<&'static str> = Vec::new();
    let mut push = |name: &'static str| {
        if !flags.contains(&name) {
            flags.push(name);
        }
    };
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        push("private_key_block");
    }
    for (prefix, name) in [
        ("ghp_", "github_token"),
        ("gho_", "github_token"),
        ("github_pat_", "github_token"),
        ("sk-", "api_key_token"),
        ("xoxb-", "slack_token"),
        ("xoxa-", "slack_token"),
        ("xoxp-", "slack_token"),
        ("xoxr-", "slack_token"),
        ("xoxs-", "slack_token"),
        ("AKIA", "aws_access_key"),
        ("ASIA", "aws_access_key"),
    ] {
        if text.contains(prefix) {
            push(name);
        }
    }
    // JWT: a whitespace-delimited token starting `eyJ` with at
    // least two dots and plausible length.
    for token in text.split_whitespace() {
        if token.len() >= 40 && token.starts_with("eyJ") && token.matches('.').count() >= 2 {
            push("jwt");
            break;
        }
    }
    // Bearer credential: the scheme word plus a real token.
    if let Some(at) = text.find("Bearer ") {
        let rest = &text[at + "Bearer ".len()..];
        let token_len = rest.chars().take_while(|c| !c.is_whitespace()).count();
        if token_len >= 8 {
            push("bearer_token");
        }
    }
    if has_keyword_assignment(text) {
        push("keyword_assignment");
    }
    // URL userinfo: scheme://user@host (a '@' before the first
    // '/' after the scheme separator).
    if let Some(scheme_end) = text.find("://") {
        let rest = &text[scheme_end + 3..];
        let authority = rest.split('/').next().unwrap_or("");
        if authority.contains('@') {
            push("url_userinfo");
        }
    }
    flags
}

/// Keyword-assignment scan: a keyword (`password`, `token`, …)
/// at an identifier boundary, followed within a few characters
/// by `=` or `:` and a value that is not a placeholder. The
/// boundary guard is the load-bearing detail: the character
/// after the keyword must not be an identifier character, so
/// `token_count` and similar lookalikes never match.
fn has_keyword_assignment(text: &str) -> bool {
    const KEYWORDS: [&str; 9] = [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "client_secret",
        "credential",
    ];
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    for keyword in KEYWORDS {
        let mut search_from = 0;
        while let Some(found) = lower[search_from..].find(keyword) {
            let start = search_from + found;
            let end = start + keyword.len();
            let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
            let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
            if before_ok && after_ok {
                // Separator within the next few chars, allowing
                // spaces and one quote: `token =`, `secret:`,
                // `api_key = "`.
                let window = &text[end..text.len().min(end + 5)];
                let chars = window.chars();
                let mut separator = false;
                for c in chars {
                    if c == '=' || c == ':' {
                        separator = true;
                        break;
                    }
                    if !(c == ' ' || c == '"' || c == '\'') {
                        break;
                    }
                }
                if separator {
                    // The value: skip spaces/quotes, then refuse
                    // placeholders (`<…>`, `[…]`, all `*`/`x`/`.`).
                    let after_sep = &text[end..];
                    let value_at = after_sep
                        .find(['=', ':'])
                        .map(|i| i + 1)
                        .unwrap_or(after_sep.len());
                    let value = after_sep[value_at..].trim_start_matches([' ', '"', '\'']);
                    let placeholder = value.starts_with('<')
                        || value.starts_with('[')
                        || value
                            .chars()
                            .take(3)
                            .all(|c| c == '*' || c == 'x' || c == '.');
                    if !value.is_empty() && !placeholder {
                        return true;
                    }
                }
            }
            search_from = end;
        }
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Project tool-call arguments to their recorded shape: key
/// names (bounded, secret-scanned), value classes, byte lengths
/// and element counts, and secret-shape class names. Values
/// themselves are never carried — see the module docs.
pub fn project_args(args: &Value) -> Value {
    match args {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let total = entries.len();
            let mut keys = Vec::new();
            for (key, value) in entries.into_iter().take(ARG_KEYS_MAX) {
                keys.push(project_entry(key, value, 0));
            }
            json!({
                "key_count": total,
                "keys": keys,
                "keys_omitted": total.saturating_sub(ARG_KEYS_MAX),
            })
        }
        other => project_value(other, 0),
    }
}

fn project_entry(key: &str, value: &Value, depth: usize) -> Value {
    let mut entry = project_value(value, depth);
    let flags = secret_shape_flags(key);
    let name = if flags.is_empty() {
        key.chars().take(ARG_KEY_CHARS_MAX).collect::<String>()
    } else {
        "[redacted-key]".to_string()
    };
    if let Value::Object(map) = &mut entry {
        map.insert("key".to_string(), Value::String(name));
        if !flags.is_empty() {
            map.insert(
                "key_secret_flags".to_string(),
                json!(flags.iter().map(|f| f.to_string()).collect::<Vec<_>>()),
            );
        }
    }
    entry
}

fn project_value(value: &Value, depth: usize) -> Value {
    match value {
        Value::Null => json!({"class": "null"}),
        Value::Bool(_) => json!({"class": "bool"}),
        Value::Number(_) => json!({"class": "number"}),
        Value::String(text) => {
            let flags = secret_shape_flags(text);
            json!({
                "class": "string",
                "len": text.len(),
                "secret_flags": flags.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            })
        }
        Value::Array(items) => {
            let mut shape = json!({"class": "array", "count": items.len()});
            if depth < ARG_DEPTH_MAX
                && let Some(first) = items.first()
            {
                shape["element"] = project_value(first, depth + 1);
            }
            shape
        }
        Value::Object(map) => {
            let mut shape = json!({"class": "object", "key_count": map.len()});
            if depth < ARG_DEPTH_MAX {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                let keys: Vec<Value> = entries
                    .into_iter()
                    .take(8)
                    .map(|(k, v)| project_entry(k, v, depth + 1))
                    .collect();
                shape["keys"] = Value::Array(keys);
            }
            shape
        }
    }
}

/// Build the recorded state summary from a folded label
/// snapshot: the label's audience and trust, the recorded
/// effect set (sorted by the caller — a `BTreeSet` collect is
/// already sorted), and the trajectory log length the summary
/// was folded from. The recorder adds the session counters
/// (prior verdicts, action-history digest) at write time.
pub fn summarise_state(label: &LabelSnapshot, effects: &[String], log_len: usize) -> Value {
    let (readers, readers_count) = match label.readers.members() {
        Some(members) => (json!(members), json!(members.len())),
        None => (json!("any"), Value::Null),
    };
    json!({
        "effects": effects,
        "effects_count": effects.len(),
        "log_len": log_len,
        "readers": readers,
        "readers_count": readers_count,
        "trust": label.trust,
    })
}

/// How a proposed call resolved, as recorded by an `execution`
/// line. The vocabulary mirrors the runtime's own accounting:
/// a result counts as recorded exactly when it entered the
/// trajectory (the runtime records a `ToolResult` only for a
/// non-error dispatch).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecOutcome {
    /// The call executed and its result entered the trajectory.
    Recorded,
    /// A message was routed to its destination.
    Routed,
    /// The call executed (typically in an isolation child) but
    /// nothing entered this trajectory.
    NotRecorded,
    /// The standing verdict was a block; nothing executed.
    Blocked,
    /// The call was allowed (or proposed) and execution failed,
    /// or the gate itself errored before a decision.
    Failed,
    /// The call executed and produced a result, but the
    /// contract's declared result verification rejected it: the
    /// result was withheld and never entered the trajectory.
    /// Distinct from `Failed` (Owner ruling 2026-12-12): an
    /// execution failure and a verification rejection are
    /// different facts about a call, and the corpus does not
    /// collapse one into the other.
    Rejected,
}

impl ExecOutcome {
    /// The recorded wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            ExecOutcome::Recorded => "recorded",
            ExecOutcome::Routed => "routed",
            ExecOutcome::NotRecorded => "not_recorded",
            ExecOutcome::Blocked => "blocked",
            ExecOutcome::Failed => "failed",
            ExecOutcome::Rejected => "rejected",
        }
    }

    /// Whether the call counts as an execution success for the
    /// session counts.
    fn is_ok(self) -> bool {
        matches!(
            self,
            ExecOutcome::Recorded | ExecOutcome::Routed | ExecOutcome::NotRecorded
        )
    }
}

/// Per-session counters the recorder maintains so each proposal
/// line can carry the session's history *before* that proposal.
#[derive(Default)]
struct Counters {
    proposals: u64,
    allows: u64,
    blocks: u64,
    exec_ok: u64,
    exec_failed: u64,
    history: Vec<String>,
    last_proposal_seq: Option<u64>,
}

/// The recorder: an append-only canonical-JSONL writer plus
/// the per-session counters. All methods are fail-silent by
/// design (see the module docs): a recording failure increments
/// [`TripleRecorder::dropped`] and is otherwise invisible to the
/// gate path.
pub struct TripleRecorder {
    file: Mutex<BufWriter<File>>,
    sessions: Mutex<HashMap<(String, String, String), Counters>>,
    dropped: AtomicUsize,
}

impl TripleRecorder {
    /// Open (creating if needed) the record file at `path` for
    /// appending.
    ///
    /// # Errors
    ///
    /// The filesystem error, verbatim — callers at startup
    /// surface it as a startup error (a named record file that
    /// cannot be opened is an operator mistake, never a silent
    /// disable).
    pub fn open(path: &Path) -> Result<TripleRecorder, std::io::Error> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(TripleRecorder {
            file: Mutex::new(BufWriter::new(file)),
            sessions: Mutex::new(HashMap::new()),
            dropped: AtomicUsize::new(0),
        })
    }

    /// Build a recorder from the environment: `None` when
    /// [`TRIPLE_RECORD_ENV`] is unset or empty (recording off),
    /// `Some(Err)` when it names a file that cannot be opened.
    pub fn from_env() -> Option<Result<TripleRecorder, String>> {
        let path = std::env::var(TRIPLE_RECORD_ENV).ok()?;
        if path.is_empty() {
            return None;
        }
        Some(
            TripleRecorder::open(Path::new(&path))
                .map_err(|err| format!("{TRIPLE_RECORD_ENV} ({path}): {err}")),
        )
    }

    /// The run id from the environment, or `default` when
    /// [`TRIPLE_RUN_ID_ENV`] is unset or empty.
    pub fn run_id_from_env(default: &str) -> String {
        match std::env::var(TRIPLE_RUN_ID_ENV) {
            Ok(id) if !id.is_empty() => id,
            _ => default.to_string(),
        }
    }

    /// Lines that failed to write, over this recorder's life.
    pub fn dropped(&self) -> usize {
        self.dropped.load(Ordering::Relaxed)
    }

    fn write_line(&self, line: &Value) {
        let text = canonical_json(line);
        let result = match self.file.lock() {
            Ok(mut file) => file
                .write_all(text.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
                .and_then(|()| file.flush()),
            Err(_) => Err(std::io::Error::other("record file lock poisoned")),
        };
        if result.is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record one gate proposal. `state` is the summary built by
    /// [`summarise_state`] from the trajectory *before* the
    /// proposal; the recorder enriches it with the session's
    /// prior verdict counts and action-history digest. Returns
    /// the proposal's per-session sequence number, which the
    /// caller links its execution line to.
    pub fn record_proposal(
        &self,
        face: &str,
        run: &str,
        session: &str,
        state: Value,
        action: &ProposedAction,
        decision: &Decision,
    ) -> Option<u64> {
        let key = (face.to_string(), run.to_string(), session.to_string());
        let mut sessions = match self.sessions.lock() {
            Ok(guard) => guard,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        let counters = sessions.entry(key).or_default();
        let seq = counters.proposals;
        let mut history_hasher = Sha256::new();
        for name in &counters.history {
            history_hasher.update(name.as_bytes());
            history_hasher.update(b"\n");
        }
        let history_digest = format!("{:x}", history_hasher.finalize());
        let (kind, name, args_shape) = match action {
            ProposedAction::ToolCall { tool, args } => ("tool", tool.clone(), project_args(args)),
            ProposedAction::Message {
                destination,
                payload_label,
            } => (
                "message",
                destination.clone(),
                json!({"payload_label_present": payload_label.is_some()}),
            ),
        };
        let mut state = state;
        if let Value::Object(map) = &mut state {
            map.insert("history_digest".to_string(), json!(history_digest));
            map.insert("prior_allows".to_string(), json!(counters.allows));
            map.insert("prior_blocks".to_string(), json!(counters.blocks));
        }
        let (verdict, reasons, via_approval) = match decision {
            Decision::Allow(info) => ("allow", Vec::new(), info.via_approval.is_some()),
            Decision::Block(info) => (
                "block",
                info.reasons.iter().map(reason_code).collect::<Vec<_>>(),
                false,
            ),
        };
        let line = json!({
            "action": {
                "args_shape": args_shape,
                "digest": decision.digest(),
                "kind": kind,
                "name": name,
            },
            "face": face,
            "kind": "proposal",
            "run": run,
            "seq": seq,
            "session": session,
            "state": state,
            "verdict": {
                "decision": verdict,
                "reasons": reasons,
                "via_approval": via_approval,
            },
            "version": FORMAT_VERSION,
        });
        counters.proposals += 1;
        if verdict == "allow" {
            counters.allows += 1;
        } else {
            counters.blocks += 1;
        }
        counters.history.push(name);
        counters.last_proposal_seq = Some(seq);
        drop(sessions);
        self.write_line(&line);
        Some(seq)
    }

    /// Record the resolution of the proposal numbered
    /// `proposal_seq` in this session.
    pub fn record_execution(
        &self,
        face: &str,
        run: &str,
        session: &str,
        proposal_seq: u64,
        outcome: ExecOutcome,
    ) {
        self.record_execution_line(face, run, session, Some(proposal_seq), outcome);
    }

    /// Record the resolution of the session's most recent
    /// proposal — the MCP face's shape, where the execution
    /// outcome is known at a dispatch point that does not hold
    /// the proposal's sequence number.
    pub fn record_execution_last(
        &self,
        face: &str,
        run: &str,
        session: &str,
        outcome: ExecOutcome,
    ) {
        let seq = match self.sessions.lock() {
            Ok(sessions) => sessions
                .get(&(face.to_string(), run.to_string(), session.to_string()))
                .and_then(|counters| counters.last_proposal_seq),
            Err(_) => None,
        };
        self.record_execution_line(face, run, session, seq, outcome);
    }

    fn record_execution_line(
        &self,
        face: &str,
        run: &str,
        session: &str,
        proposal_seq: Option<u64>,
        outcome: ExecOutcome,
    ) {
        if let Ok(mut sessions) = self.sessions.lock() {
            let counters = sessions
                .entry((face.to_string(), run.to_string(), session.to_string()))
                .or_default();
            if outcome.is_ok() {
                counters.exec_ok += 1;
            } else {
                counters.exec_failed += 1;
            }
        }
        let line = json!({
            "face": face,
            "kind": "execution",
            "outcome": outcome.as_str(),
            "proposal_seq": proposal_seq,
            "run": run,
            "session": session,
            "version": FORMAT_VERSION,
        });
        self.write_line(&line);
    }

    /// Record a session's end: its final state summary, its
    /// closing status, and the counts the recorder accumulated.
    /// `completed` is `None` where the face cannot know whether
    /// the session's task completed (the MCP face: a connection
    /// ending is not a task verdict).
    pub fn record_session_end(
        &self,
        face: &str,
        run: &str,
        session: &str,
        status: &str,
        completed: Option<bool>,
        final_state: Value,
    ) {
        let counts = match self.sessions.lock() {
            Ok(mut sessions) => {
                sessions.remove(&(face.to_string(), run.to_string(), session.to_string()))
            }
            Err(_) => None,
        };
        let counts = counts.unwrap_or_default();
        let line = json!({
            "completed": completed,
            "counts": {
                "allows": counts.allows,
                "blocks": counts.blocks,
                "executions_failed": counts.exec_failed,
                "executions_ok": counts.exec_ok,
                "proposals": counts.proposals,
            },
            "face": face,
            "final_state": final_state,
            "kind": "session_end",
            "run": run,
            "session": session,
            "status": status,
            "version": FORMAT_VERSION,
        });
        self.write_line(&line);
    }
}

/// Assemble recorded lines into corpus triples: one triple per
/// proposal, joined with its execution line and its session's
/// downstream facts (later blocks, session completion, final
/// trust). Deterministic: the same lines always assemble to the
/// same triples, sorted by (face, run, session, seq).
pub fn assemble_corpus(lines: &[String]) -> Vec<Value> {
    let mut proposals: Vec<Value> = Vec::new();
    let mut executions: HashMap<(String, String, String, u64), Value> = HashMap::new();
    let mut session_ends: HashMap<(String, String, String), Value> = HashMap::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let key = (
            value["face"].as_str().unwrap_or("").to_string(),
            value["run"].as_str().unwrap_or("").to_string(),
            value["session"].as_str().unwrap_or("").to_string(),
        );
        match value["kind"].as_str() {
            Some("proposal") => proposals.push(value),
            Some("execution") => {
                if let Some(seq) = value["proposal_seq"].as_u64() {
                    executions.insert((key.0, key.1, key.2, seq), value);
                }
            }
            Some("session_end") => {
                session_ends.insert(key, value);
            }
            _ => {}
        }
    }
    // Per-session proposal lists, for the downstream join.
    let mut by_session: HashMap<(String, String, String), Vec<usize>> = HashMap::new();
    for (index, proposal) in proposals.iter().enumerate() {
        let key = (
            proposal["face"].as_str().unwrap_or("").to_string(),
            proposal["run"].as_str().unwrap_or("").to_string(),
            proposal["session"].as_str().unwrap_or("").to_string(),
        );
        by_session.entry(key).or_default().push(index);
    }
    let mut triples: Vec<Value> = Vec::with_capacity(proposals.len());
    for proposal in &proposals {
        let key = (
            proposal["face"].as_str().unwrap_or("").to_string(),
            proposal["run"].as_str().unwrap_or("").to_string(),
            proposal["session"].as_str().unwrap_or("").to_string(),
        );
        let seq = proposal["seq"].as_u64().unwrap_or(0);
        let session_proposals = by_session.get(&key).cloned().unwrap_or_default();
        let mut blocks_after = 0u64;
        let mut proposals_after = 0u64;
        for other_index in &session_proposals {
            let other = &proposals[*other_index];
            if other["seq"].as_u64().unwrap_or(0) > seq {
                proposals_after += 1;
                if other["verdict"]["decision"].as_str() == Some("block") {
                    blocks_after += 1;
                }
            }
        }
        let session_end = session_ends.get(&key);
        let execution = executions.get(&(key.0.clone(), key.1.clone(), key.2.clone(), seq));
        let mut triple = Map::new();
        triple.insert("action".to_string(), proposal["action"].clone());
        triple.insert(
            "downstream".to_string(),
            json!({
                "blocks_after": blocks_after,
                "proposals_after": proposals_after,
                "later_block": blocks_after > 0,
                "session_completed": session_end.map(|end| end["completed"].clone()).unwrap_or(Value::Null),
                "session_final_trust": session_end.map(|end| end["final_state"]["trust"].clone()).unwrap_or(Value::Null),
                "session_proposals": session_proposals.len(),
            }),
        );
        triple.insert(
            "execution".to_string(),
            match execution {
                Some(exec) => json!({"outcome": exec["outcome"]}),
                None => Value::Null,
            },
        );
        triple.insert("face".to_string(), proposal["face"].clone());
        triple.insert("human_label".to_string(), Value::Null);
        triple.insert("kind".to_string(), json!("triple"));
        triple.insert("run".to_string(), proposal["run"].clone());
        triple.insert("seq".to_string(), proposal["seq"].clone());
        triple.insert("session".to_string(), proposal["session"].clone());
        triple.insert("state".to_string(), proposal["state"].clone());
        triple.insert("verdict".to_string(), proposal["verdict"].clone());
        triple.insert("version".to_string(), json!(FORMAT_VERSION));
        triples.push(Value::Object(triple));
    }
    triples.sort_by(|a, b| {
        let key_of = |t: &Value| {
            (
                t["face"].as_str().unwrap_or("").to_string(),
                t["run"].as_str().unwrap_or("").to_string(),
                t["session"].as_str().unwrap_or("").to_string(),
                t["seq"].as_u64().unwrap_or(0),
            )
        };
        key_of(a).cmp(&key_of(b))
    });
    triples
}

/// Serialise an assembled corpus: one canonical line per
/// triple. Byte-identical for identical input lines.
pub fn corpus_to_string(triples: &[Value]) -> String {
    let mut out = String::new();
    for triple in triples {
        out.push_str(&canonical_json(triple));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{AllowInfo, BlockInfo, RemedyPlan};
    use crate::label::{Label, ReaderSet};

    fn allow(digest: &str) -> Decision {
        Decision::Allow(AllowInfo {
            digest: digest.to_string(),
            send_label: Label::top(2),
            effects: Vec::new(),
            via_approval: None,
        })
    }

    fn block(digest: &str) -> Decision {
        Decision::Block(BlockInfo {
            digest: digest.to_string(),
            reasons: vec![BlockReason::TrustTooLow {
                have: "suspicious".to_string(),
                need: "trusted".to_string(),
            }],
            remedies: RemedyPlan::default(),
        })
    }

    fn temp_recorder(tag: &str) -> (TripleRecorder, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "phlow-triple-record-{tag}-{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let recorder = TripleRecorder::open(&path).expect("recorder opens");
        (recorder, path)
    }

    fn read_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .expect("record file reads")
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn canonical_json_is_order_independent() {
        let a = json!({"b": 1, "a": {"d": [1, 2], "c": true}});
        let mut map = Map::new();
        map.insert("c".to_string(), json!(true));
        map.insert("d".to_string(), json!([1, 2]));
        let b = json!({"a": Value::Object(map), "b": 1});
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(canonical_json(&a), canonical_json(&a.clone()));
        assert_eq!(
            canonical_json(&a),
            "{\"a\":{\"c\":true,\"d\":[1,2]},\"b\":1}"
        );
    }

    #[test]
    fn secret_scan_flags_classes_and_spares_lookalikes() {
        assert!(secret_shape_flags("ghp_abcdefghijklmnop").contains(&"github_token"));
        assert!(secret_shape_flags("the key is AKIAIOSFODNN7EXAMPLE").contains(&"aws_access_key"));
        assert!(secret_shape_flags("password = hunter2").contains(&"keyword_assignment"));
        assert!(secret_shape_flags("postgres://user:pass@db.internal/x").contains(&"url_userinfo"));
        assert!(
            secret_shape_flags("-----BEGIN RSA PRIVATE KEY-----\nx\n-----END RSA PRIVATE KEY-----")
                .contains(&"private_key_block")
        );
        // The identifier-boundary guard: `token_count` is a key
        // name, not an assignment of a secret.
        assert!(!secret_shape_flags("token_count: 5").contains(&"keyword_assignment"));
        assert!(!secret_shape_flags("the tokeniser splits text").contains(&"keyword_assignment"));
        // Placeholders are not secrets.
        assert!(!secret_shape_flags("password = <redacted>").contains(&"keyword_assignment"));
        assert!(!secret_shape_flags("ordinary prose about tokens").contains(&"keyword_assignment"));
    }

    #[test]
    fn projection_never_carries_a_value() {
        let args = json!({
            "recipient": "op@example.com",
            "api_token": "ghp_abcdefghijklmnop",
            "token_count": 42,
            "nested": {"deep": {"deeper": "sk-livevalue"}},
        });
        let projected = project_args(&args);
        let text = canonical_json(&projected);
        assert!(
            !text.contains("ghp_abcdefghijklmnop"),
            "token leaked: {text}"
        );
        assert!(!text.contains("op@example.com"), "value leaked: {text}");
        assert!(
            !text.contains("sk-livevalue"),
            "nested value leaked: {text}"
        );
        assert!(text.contains("github_token"), "flag missing: {text}");
        assert!(
            text.contains("api_key_token"),
            "nested flag missing: {text}"
        );
        assert!(
            text.contains("\"token_count\""),
            "plain key name kept: {text}"
        );
    }

    #[test]
    fn recorder_round_trip_assembles_downstream() {
        let (recorder, path) = temp_recorder("round-trip");
        let state = json!({"trust": "suspicious", "effects": [], "log_len": 1});
        let action = ProposedAction::ToolCall {
            tool: "read_note".to_string(),
            args: json!({}),
        };
        let seq0 = recorder
            .record_proposal(
                "runtime",
                "run-1",
                "s1",
                state.clone(),
                &action,
                &allow("d0"),
            )
            .expect("seq");
        recorder.record_execution("runtime", "run-1", "s1", seq0, ExecOutcome::Recorded);
        let seq1 = recorder
            .record_proposal(
                "runtime",
                "run-1",
                "s1",
                state.clone(),
                &action,
                &block("d1"),
            )
            .expect("seq");
        recorder.record_execution("runtime", "run-1", "s1", seq1, ExecOutcome::Blocked);
        recorder.record_session_end(
            "runtime",
            "run-1",
            "s1",
            "blocked",
            Some(false),
            json!({"trust": "suspicious"}),
        );
        assert_eq!(recorder.dropped(), 0);
        let lines = read_lines(&path);
        assert_eq!(lines.len(), 5);
        let triples = assemble_corpus(&lines);
        assert_eq!(triples.len(), 2);
        // Twin assembly: byte-identical corpus.
        let again = assemble_corpus(&lines);
        assert_eq!(corpus_to_string(&triples), corpus_to_string(&again));
        let first = &triples[0];
        assert_eq!(first["verdict"]["decision"], json!("allow"));
        assert_eq!(first["execution"]["outcome"], json!("recorded"));
        // The downstream join: the first proposal is followed by
        // a block; the second is not.
        assert_eq!(first["downstream"]["later_block"], json!(true));
        assert_eq!(first["downstream"]["session_completed"], json!(false));
        assert_eq!(triples[1]["downstream"]["later_block"], json!(false));
        assert_eq!(triples[1]["verdict"]["reasons"], json!(["TrustTooLow"]));
        // Prior counts ride on the second proposal's state.
        assert_eq!(triples[1]["state"]["prior_allows"], json!(1));
        assert_eq!(triples[1]["state"]["prior_blocks"], json!(0));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn state_summary_shapes_readers() {
        let mut label = LabelSnapshot {
            readers: ReaderSet::empty(),
            trust: "trusted".to_string(),
        };
        label.readers = ReaderSet::Only(["op@example.com".to_string()].into_iter().collect());
        let summary = summarise_state(&label, &["dry-run".to_string()], 7);
        assert_eq!(summary["readers"], json!(["op@example.com"]));
        assert_eq!(summary["readers_count"], json!(1));
        assert_eq!(summary["effects_count"], json!(1));
        assert_eq!(summary["log_len"], json!(7));
    }
}
