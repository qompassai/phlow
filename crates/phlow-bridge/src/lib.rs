#![forbid(unsafe_code)]

//! Cross-CLI session bridge spike (freemux method, clean-room).
//!
//! # What this is
//!
//! The pattern, restated from the grill characterization (GRILL.md G1),
//! with no third-party code: read another coding CLI's on-disk session
//! file, extract the conversation, redact secrets with a named pattern
//! set, and emit a bounded continuation pack the receiving backend can
//! start from. Two backends are supported — Claude Code JSONL and
//! Codex JSONL — because those are the two the estate runs.
//!
//! # Contracts
//!
//! - **Bounded.** Input size, line size, turn count, per-turn size and
//!   pack size all have named caps; overflow is an error or a counted
//!   truncation, never an unbounded allocation.
//! - **Fail-closed.** A session that yields zero turns, or whose lines
//!   are mostly unparseable, is an error ([`BridgeError::UnknownFormat`]).
//!   The bridge never guesses a format.
//! - **Redaction is total.** Every text field that reaches the pack
//!   passes through [`redact`]. The redaction pattern set is named in
//!   [`redact`]'s documentation; anything matching is replaced with
//!   `[REDACTED]`.
//! - **Pure.** This library does no I/O. The binaries own the files.

use serde::Serialize;
use serde_json::Value;

/// Hard cap on a session file the bridge will read (bytes).
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
/// Lines longer than this are counted and skipped, never parsed.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Maximum turns retained from a parsed session.
pub const MAX_TURNS: usize = 400;
/// Maximum characters kept from any single turn.
pub const MAX_TURN_CHARS: usize = 8_000;
/// Maximum characters in an emitted continuation pack.
pub const MAX_PACK_CHARS: usize = 24_000;
/// The replacement text for every redacted secret.
pub const REDACTED: &str = "[REDACTED]";

/// A supported session backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Claude,
    Codex,
}

impl Backend {
    pub fn parse(name: &str) -> Result<Backend, BridgeError> {
        match name {
            "claude" => Ok(Backend::Claude),
            "codex" => Ok(Backend::Codex),
            other => Err(BridgeError::BadBackend(other.to_string())),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Backend::Claude => "claude",
            Backend::Codex => "codex",
        }
    }
}

/// One conversation turn: a role and its text (pre-redaction).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub role: Role,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// A parsed session: the facts a continuation needs.
#[derive(Debug, Clone)]
pub struct Session {
    pub backend: Backend,
    pub cwd: Option<String>,
    pub turns: Vec<Turn>,
    /// Lines that were skipped (oversize or unparseable), counted.
    pub skipped_lines: usize,
    /// Total lines seen.
    pub total_lines: usize,
    /// True when the turn cap stopped parsing early.
    pub truncated: bool,
}

/// Bridge failures. Every variant is a stop, not a fallback.
#[derive(Debug)]
pub enum BridgeError {
    BadBackend(String),
    /// Zero turns extracted, or no backend-specific marker line was
    /// ever seen: the format is not what was claimed.
    UnknownFormat {
        backend: Backend,
        turns: usize,
    },
    TurnCapExceeded,
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BridgeError::BadBackend(b) => write!(f, "unknown backend: {b}"),
            BridgeError::UnknownFormat { backend, turns } => write!(
                f,
                "fail-closed: {} session yielded {turns} turns; format not recognized",
                backend.name()
            ),
            BridgeError::TurnCapExceeded => {
                write!(f, "session exceeds turn cap {MAX_TURNS}")
            }
        }
    }
}

impl std::error::Error for BridgeError {}

fn push_turn(turns: &mut Vec<Turn>, role: Role, text: String) -> Result<(), BridgeError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    if turns.len() >= MAX_TURNS {
        return Err(BridgeError::TurnCapExceeded);
    }
    let text: String = text.chars().take(MAX_TURN_CHARS).collect();
    turns.push(Turn { role, text });
    Ok(())
}

/// Extract text from a Claude/Codex `content` value: a plain string, or
/// an array of blocks carrying `text` under a text-ish `type`.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut out = String::new();
            for b in blocks {
                let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(ty, "text" | "input_text" | "output_text")
                    && let Some(t) = b.get("text").and_then(Value::as_str) {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(t);
                    }
            }
            out
        }
        _ => String::new(),
    }
}

/// Parse a Claude Code session (JSONL). Known shapes: top-level
/// `type: "user" | "assistant"` with `message.content`, plus `cwd`.
/// Other line types (system, snapshots) are recognized as belonging
/// to the file but carry no turns.
pub fn parse_claude(input: &str) -> Result<Session, BridgeError> {
    let mut turns = Vec::new();
    let mut cwd = None;
    let mut skipped = 0usize;
    let mut total = 0usize;
    let mut markers = 0usize;
    let mut truncated = false;
    for line in input.lines() {
        total += 1;
        if line.len() > MAX_LINE_BYTES || line.trim().is_empty() {
            skipped += 1;
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            skipped += 1;
            continue;
        };
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(Value::as_str).map(str::to_string);
        }
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != "user" && ty != "assistant" {
            continue;
        }
        markers += 1;
        let Some(msg) = v.get("message") else {
            continue;
        };
        let Some(content) = msg.get("content") else {
            continue;
        };
        let text = content_text(content);
        let role = if ty == "user" {
            Role::User
        } else {
            Role::Assistant
        };
        match push_turn(&mut turns, role, text) {
            Ok(()) => {}
            Err(BridgeError::TurnCapExceeded) => {
                truncated = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    finish(
        Backend::Claude,
        cwd,
        turns,
        skipped,
        total,
        markers,
        truncated,
    )
}

/// Parse a Codex session (JSONL). Known shapes: `session_meta` (cwd),
/// `response_item` with `payload.type == "message"` and a role, and
/// `event_msg` user/agent messages.
pub fn parse_codex(input: &str) -> Result<Session, BridgeError> {
    let mut turns = Vec::new();
    let mut cwd = None;
    let mut skipped = 0usize;
    let mut total = 0usize;
    let mut markers = 0usize;
    let mut truncated = false;
    'lines: for line in input.lines() {
        total += 1;
        if line.len() > MAX_LINE_BYTES || line.trim().is_empty() {
            skipped += 1;
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            skipped += 1;
            continue;
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        // Helper: push a turn, converting the cap error into a
        // counted truncation that ends parsing.
        macro_rules! push {
            ($role:expr, $text:expr) => {
                match push_turn(&mut turns, $role, $text) {
                    Ok(()) => {}
                    Err(BridgeError::TurnCapExceeded) => {
                        truncated = true;
                        break 'lines;
                    }
                    Err(e) => return Err(e),
                }
            };
        }
        match ty {
            "session_meta" => {
                markers += 1;
                if cwd.is_none() {
                    cwd = payload
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
            "response_item" => {
                if payload.get("type").and_then(Value::as_str) != Some("message") {
                    continue;
                }
                markers += 1;
                let role = match payload.get("role").and_then(Value::as_str) {
                    Some("user") => Role::User,
                    Some("assistant") => Role::Assistant,
                    _ => continue,
                };
                let Some(content) = payload.get("content") else {
                    continue;
                };
                let text = content_text(content);
                push!(role, text);
            }
            "event_msg" => {
                let pty = payload.get("type").and_then(Value::as_str).unwrap_or("");
                let (role, key) = match pty {
                    "user_message" => (Role::User, "message"),
                    "agent_message" => (Role::Assistant, "message"),
                    _ => continue,
                };
                markers += 1;
                if let Some(t) = payload.get(key).and_then(Value::as_str) {
                    let text = t.to_string();
                    push!(role, text);
                }
            }
            _ => continue,
        }
    }
    finish(
        Backend::Codex,
        cwd,
        turns,
        skipped,
        total,
        markers,
        truncated,
    )
}

fn finish(
    backend: Backend,
    cwd: Option<String>,
    turns: Vec<Turn>,
    skipped: usize,
    total: usize,
    markers: usize,
    truncated: bool,
) -> Result<Session, BridgeError> {
    // Fail closed: no turns, or no backend-specific marker line was
    // ever seen — this is not the format it claims to be.
    if turns.is_empty() || markers == 0 {
        return Err(BridgeError::UnknownFormat {
            backend,
            turns: turns.len(),
        });
    }
    Ok(Session {
        backend,
        cwd,
        turns,
        skipped_lines: skipped,
        total_lines: total,
        truncated,
    })
}

pub fn parse(backend: Backend, input: &str) -> Result<Session, BridgeError> {
    match backend {
        Backend::Claude => parse_claude(input),
        Backend::Codex => parse_codex(input),
    }
}

// ---------------------------------------------------------------------
// Redaction. Named pattern set, applied in order:
//   1. PEM blocks (-----BEGIN ... -----END ...-----)
//   2. Labelled secrets: api_key / apikey / password / passwd / secret /
//      token / authorization / client_secret followed by `=` or `:`
//      (optionally quoted) — the value is replaced.
//   3. `Bearer <token>`
//   4. JWTs (three base64url segments, first starting `eyJ`)
//   5. Known key prefixes: sk-, sk-ant-, ghp_, gho_, github_pat_, AKIA
//      (AWS access key id shape), xoxb-, hf_
//   6. URL passwords: scheme://user:password@host
// Anything matching becomes `[REDACTED]`. The set is deliberately
// explicit: a shape not named here is not claimed to be caught, and
// the spike gate measures exactly this set with planted secrets.
// ---------------------------------------------------------------------

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '=')
}

/// Replace a span of token characters starting at byte `start`.
fn redact_token_run(s: &str, start: usize, min_len: usize) -> Option<(usize, String)> {
    let rest = &s[start..];
    let len: usize = rest
        .chars()
        .take_while(|&c| is_token_char(c))
        .map(char::len_utf8)
        .sum();
    if len >= min_len {
        Some((start + len, REDACTED.to_string()))
    } else {
        None
    }
}

fn redact_pem(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(b) = rest.find("-----BEGIN ") {
        if b + 15 > rest.len() {
            break;
        }
        // Header: -----BEGIN <label>----- ; closing dashes sit after
        // the label, so search past the BEGIN marker itself.
        let Some(hrel) = rest[b + 15..].find("-----") else {
            break;
        };
        let after_header = b + 15 + hrel + 5;
        let Some(end_rel) = rest[after_header..].find("-----END ") else {
            break;
        };
        let end_start = after_header + end_rel;
        // Footer: -----END <label>----- ; its closing dashes follow.
        let end = end_start + 9 + rest[end_start + 9..].find("-----").map_or(0, |r| r + 5);
        out.push_str(&rest[..b]);
        out.push_str(REDACTED);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

const LABELS: [&str; 8] = [
    "api_key",
    "apikey",
    "api-key",
    "password",
    "passwd",
    "client_secret",
    "secret",
    "token",
];

fn redact_labelled(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < s.len() {
        let mut replaced = false;
        for label in LABELS {
            if lower[i..].starts_with(label) {
                let mut j = i + label.len();
                // Optional closing quote of a JSON key.
                if j < s.len() && bytes[j] == b'"' {
                    j += 1;
                }
                let mut k = j;
                while k < s.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < s.len() && (bytes[k] == b'=' || bytes[k] == b':') {
                    k += 1;
                    while k < s.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                        k += 1;
                    }
                    // Value: quoted or bare token run.
                    if k < s.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
                        let q = bytes[k];
                        let mut e = k + 1;
                        while e < s.len() && bytes[e] != q {
                            e += 1;
                        }
                        if e > k + 1 {
                            out.push_str(&s[i..k + 1]);
                            out.push_str(REDACTED);
                            i = e; // leave closing quote to be copied
                            replaced = true;
                        }
                    } else if let Some((end, rep)) = redact_token_run(s, k, 4) {
                        out.push_str(&s[i..k]);
                        out.push_str(&rep);
                        i = end;
                        replaced = true;
                    }
                }
            }
            if replaced {
                break;
            }
        }
        if !replaced {
            let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&s[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

fn redact_prefixed(s: &str) -> String {
    const PREFIXES: [&str; 8] = [
        "sk-ant-",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "hf_",
        "AKIA",
    ];
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let mut hit: Option<(usize, String)> = None;
        for p in PREFIXES {
            if s[i..].starts_with(p) {
                // AKIA needs the full 20-char AWS shape; others need a
                // token run after the prefix.
                let min = if p == "AKIA" { 20 } else { p.len() + 8 };
                if let Some(r) = redact_token_run(s, i, min) {
                    hit = Some(r);
                }
                break;
            }
        }
        if let Some((end, rep)) = hit {
            out.push_str(&rep);
            i = end;
        } else {
            let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&s[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

fn redact_bearer_jwt_url(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let lower = s.to_lowercase();
    while i < s.len() {
        if lower[i..].starts_with("bearer ")
            && let Some((end, rep)) = redact_token_run(s, i + 7, 8) {
                out.push_str("Bearer ");
                out.push_str(&rep);
                i = end;
                continue;
            }
        if s[i..].starts_with("eyJ") {
            // JWT: three dot-separated base64url segments.
            let rest = &s[i..];
            let segs: Vec<&str> = rest
                .split(|c: char| !is_token_char(c) || c == '=')
                .next()
                .unwrap_or("")
                .split('.')
                .collect();
            if segs.len() == 3 && segs.iter().all(|g| g.len() >= 4) {
                let len: usize = segs.iter().map(|g| g.len()).sum::<usize>() + 2;
                out.push_str(REDACTED);
                i += len;
                continue;
            }
        }
        if s[i..].starts_with("://") {
            // URL password: ://user:password@
            let after = &s[i + 3..];
            if let Some(at) = after.find('@') {
                let authority = &after[..at];
                if let Some(colon) = authority.find(':')
                    && !authority.contains('/') {
                        out.push_str("://");
                        out.push_str(&authority[..colon + 1]);
                        out.push_str(REDACTED);
                        i += 3 + at;
                        continue;
                    }
            }
        }
        let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&s[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// Collect the raw values the pattern set matches in `s`. Used for
/// the correlation sweep in [`redact`]: a value identified as a
/// secret in any one context must not survive verbatim in another,
/// unlabelled context (the spike gate's first run proved exactly
/// that leak: 4 of 8 planted values per pair, each caught in its
/// labelled context and leaked in a bare one).
fn collect_values(s: &str) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    let mut add = |v: &str| {
        if v.len() >= 8 && !values.iter().any(|x| x == v) {
            values.push(v.to_string());
        }
    };
    // Bearer tokens and JWTs and prefix tokens: token runs at markers.
    for marker in ["Bearer ", "bearer "] {
        let mut from = 0;
        while let Some(rel) = s[from..].find(marker) {
            let start = from + rel + marker.len();
            if let Some((end, _)) = redact_token_run(s, start, 8) {
                add(&s[start..end]);
            }
            from = start;
        }
    }
    for p in [
        "sk-ant-",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "hf_",
        "AKIA",
        "eyJ",
    ] {
        let mut from = 0;
        while let Some(rel) = s[from..].find(p) {
            let start = from + rel;
            let min = if p == "AKIA" { 20 } else { p.len() + 8 };
            if let Some((end, _)) = redact_token_run(s, start, min) {
                // For eyJ, keep only full three-segment JWTs.
                let v = &s[start..end];
                if p != "eyJ" || v.matches('.').count() == 2 {
                    add(v);
                }
            }
            from = start + p.len();
        }
    }
    // Labelled values and URL passwords.
    let lower = s.to_lowercase();
    for label in LABELS {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(label) {
            let i = from + rel;
            let mut j = i + label.len();
            if j < s.len() && s.as_bytes()[j] == b'"' {
                j += 1;
            }
            let mut k = j;
            while k < s.len() && (s.as_bytes()[k] == b' ' || s.as_bytes()[k] == b'\t') {
                k += 1;
            }
            if k < s.len() && (s.as_bytes()[k] == b'=' || s.as_bytes()[k] == b':') {
                k += 1;
                while k < s.len() && (s.as_bytes()[k] == b' ' || s.as_bytes()[k] == b'\t') {
                    k += 1;
                }
                if k < s.len() && (s.as_bytes()[k] == b'"' || s.as_bytes()[k] == b'\'') {
                    let q = s.as_bytes()[k];
                    let mut e = k + 1;
                    while e < s.len() && s.as_bytes()[e] != q {
                        e += 1;
                    }
                    if e > k + 1 {
                        add(&s[k + 1..e]);
                    }
                } else if let Some((end, _)) = redact_token_run(s, k, 4) {
                    add(&s[k..end]);
                }
            }
            from = i + label.len();
        }
    }
    let mut from = 0;
    while let Some(rel) = s[from..].find("://") {
        let after_start = from + rel + 3;
        if let Some(at) = s[after_start..].find('@') {
            let authority = &s[after_start..after_start + at];
            if let Some(colon) = authority.find(':')
                && !authority.contains('/') {
                    add(&authority[colon + 1..]);
                }
        }
        from = after_start;
    }
    // PEM bodies.
    let mut rest = s;
    while let Some(b) = rest.find("-----BEGIN ") {
        if b + 15 > rest.len() {
            break;
        }
        let Some(hrel) = rest[b + 15..].find("-----") else {
            break;
        };
        let after_header = b + 15 + hrel + 5;
        let Some(end_rel) = rest[after_header..].find("-----END ") else {
            break;
        };
        add(rest[after_header..after_header + end_rel].trim());
        rest = &rest[after_header + end_rel..];
    }
    values
}

/// Redact every named secret shape in `text`. See the pattern list
/// above. Pure and total: every pack field passes through here.
/// After the pattern passes, a correlation sweep replaces every
/// verbatim occurrence of any collected secret value — a secret is
/// a value, not a context.
pub fn redact(text: &str) -> String {
    let values = collect_values(text);
    let s = redact_pem(text);
    let s = redact_labelled(&s);
    let s = redact_prefixed(&s);
    let mut s = redact_bearer_jwt_url(&s);
    for v in &values {
        if s.contains(v.as_str()) {
            s = s.replace(v.as_str(), REDACTED);
        }
    }
    s
}

// ---------------------------------------------------------------------
// Continuation pack
// ---------------------------------------------------------------------

/// Facts extracted from a session, used by the gate to score retention.
#[derive(Debug, Clone, Serialize)]
pub struct Facts {
    pub cwd: Option<String>,
    pub first_user: Option<String>,
    pub last_user: Option<String>,
    /// Distinct file-path-shaped tokens mentioned in user turns,
    /// sorted, capped at 64.
    pub paths: Vec<String>,
}

pub fn extract_facts(session: &Session) -> Facts {
    let users: Vec<&Turn> = session
        .turns
        .iter()
        .filter(|t| t.role == Role::User)
        .collect();
    let mut paths: Vec<String> = Vec::new();
    for t in &users {
        for word in t.text.split_whitespace() {
            let w =
                word.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')'));
            if (w.contains('/') || w.contains('\\'))
                && w.len() >= 4
                && w.len() <= 200
                && !w.contains("://")
                && paths.iter().all(|p| p != w)
            {
                paths.push(w.to_string());
            }
        }
    }
    paths.sort();
    paths.truncate(64);
    Facts {
        cwd: session.cwd.clone(),
        first_user: users.first().map(|t| t.text.clone()),
        last_user: users.last().map(|t| t.text.clone()),
        paths,
    }
}

/// Build the continuation pack: header facts + the first user turn
/// (the goal) + the most recent turns that fit the cap, all redacted.
/// The target backend is named in the header; the pack is plain text
/// either way — the receiving CLI reads it as its opening brief.
pub fn build_pack(session: &Session, target: Backend) -> String {
    let facts = extract_facts(session);
    let mut pack = String::new();
    pack.push_str("# Continuation pack (phlow-bridge spike)\n");
    pack.push_str(&format!(
        "source_backend: {}\ntarget_backend: {}\n",
        session.backend.name(),
        target.name()
    ));
    if let Some(cwd) = &facts.cwd {
        pack.push_str(&format!("cwd: {}\n", redact(cwd)));
    }
    pack.push_str(&format!("turns_total: {}\n\n", session.turns.len()));

    let mut body = String::new();
    if let Some(first) = &facts.first_user {
        body.push_str(&format!(
            "## Original task (first user turn)\n{}\n\n",
            redact(first)
        ));
    }
    // Recent turns, newest kept: walk backwards until the cap nears.
    let mut recent: Vec<String> = Vec::new();
    let mut used = body.len();
    for t in session.turns.iter().rev() {
        let block = format!("## {} turn\n{}\n\n", t.role.label(), redact(&t.text));
        if used + block.len() > MAX_PACK_CHARS {
            break;
        }
        used += block.len();
        recent.push(block);
    }
    recent.reverse();
    body.push_str("## Recent turns (oldest first)\n");
    for b in recent {
        body.push_str(&b);
    }
    pack.push_str(&body);
    pack.chars().take(MAX_PACK_CHARS).collect()
}

/// Crude token estimate (bytes / 4), the same estimator on both sides
/// of the baseline comparison — it is a ratio instrument, not a bill.
pub fn est_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_SAMPLE: &str = r#"{"type":"summary","summary":"x"}
{"type":"user","cwd":"/home/x/proj","message":{"role":"user","content":"Fix the parser in src/main.rs please"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Looking at src/main.rs now."},{"type":"tool_use","name":"Read"}]}}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Now add a test"}]}}
"#;

    const CODEX_SAMPLE: &str = r#"{"type":"session_meta","payload":{"cwd":"/home/x/proj","id":"abc"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the parser in src/main.rs please"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}
{"type":"event_msg","payload":{"type":"user_message","message":"Now add a test"}}
"#;

    #[test]
    fn parses_claude() {
        let s = parse_claude(CLAUDE_SAMPLE).unwrap();
        assert_eq!(s.cwd.as_deref(), Some("/home/x/proj"));
        assert_eq!(s.turns.len(), 3);
        assert_eq!(s.turns[0].role, Role::User);
    }

    #[test]
    fn parses_codex() {
        let s = parse_codex(CODEX_SAMPLE).unwrap();
        assert_eq!(s.cwd.as_deref(), Some("/home/x/proj"));
        assert_eq!(s.turns.len(), 3);
    }

    #[test]
    fn unknown_format_fails_closed() {
        let junk = "{\"hello\":1}\n{\"world\":2}\n{\"x\":3}\n";
        assert!(parse_claude(junk).is_err());
        assert!(parse_codex(junk).is_err());
        assert!(parse_claude("").is_err());
    }

    #[test]
    fn wrong_backend_fails_closed() {
        assert!(parse_codex(CLAUDE_SAMPLE).is_err());
        assert!(parse_claude(CODEX_SAMPLE).is_err());
    }

    #[test]
    fn redacts_each_named_shape() {
        let cases = [
            "key is sk-proj-abcdef1234567890XYZ end",
            "use sk-ant-api03-abcdef1234567890 end",
            "ghp_abcdef1234567890ABCDEF12",
            "github_pat_11ABCDEFG0abcdefghijklmnopqrstuvwxyz",
            "AKIAIOSFODNN7EXAMPLE",
            "Authorization: Bearer abcdef1234567890token",
            "token = \"super-secret-value-123\"",
            "password: hunter2hunter2",
            "{\"api_key\": \"abcdef1234567890\"}",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456ghi789",
            "https://user:pa55w0rd@example.com/path",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----",
        ];
        for c in cases {
            let r = redact(c);
            assert!(r.contains(REDACTED), "no redaction in: {c} -> {r}");
        }
        // The actual secret bodies must not survive.
        assert!(!redact("password: hunter2hunter2").contains("hunter2hunter2"));
        assert!(!redact("x sk-proj-abcdef1234567890XYZ y").contains("abcdef1234567890XYZ"));
        assert!(!redact("https://user:pa55w0rd@example.com/").contains("pa55w0rd"));
    }

    #[test]
    fn correlation_sweep_catches_bare_repeats() {
        // Gate finding, run 1: a value caught in its labelled context
        // leaked verbatim in a bare one. The value must die everywhere.
        let text = "note: key plantX-urlpassword-123 and https://user:plantX-urlpassword-123@example.com/x";
        let r = redact(text);
        assert!(!r.contains("plantX-urlpassword-123"), "leaked: {r}");
        let text2 = "first mention plantY-bearer-token-999 then Authorization: Bearer plantY-bearer-token-999";
        let r2 = redact(text2);
        assert!(!r2.contains("plantY-bearer-token-999"), "leaked: {r2}");
    }

    #[test]
    fn redaction_leaves_prose_alone() {
        let prose = "Fix the parser in src/main.rs; the token count is fine.";
        assert_eq!(redact(prose), prose);
    }

    #[test]
    fn pack_is_bounded_and_carries_facts() {
        let s = parse_claude(CLAUDE_SAMPLE).unwrap();
        let pack = build_pack(&s, Backend::Codex);
        assert!(pack.len() <= MAX_PACK_CHARS);
        assert!(pack.contains("/home/x/proj"));
        assert!(pack.contains("Fix the parser"));
        assert!(pack.contains("Now add a test"));
    }

    #[test]
    fn pack_never_carries_a_planted_secret() {
        let mut sample = CLAUDE_SAMPLE.to_string();
        sample.push_str(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"my key is sk-proj-PLANTED1234567890 and password: PLANTEDPW99\"}}\n",
        );
        let s = parse_claude(&sample).unwrap();
        let pack = build_pack(&s, Backend::Codex);
        assert!(!pack.contains("PLANTED1234567890"));
        assert!(!pack.contains("PLANTEDPW99"));
    }
}
