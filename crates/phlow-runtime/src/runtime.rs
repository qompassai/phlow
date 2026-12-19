//! The safe agent runtime. Mirrors `flow/runtime.py`.
//!
//! [`Runtime`] is generic over the model transport (`L`) and the editor
//! transport (`E`) so tests can script both without a network or Neovim.
//! Production wiring (Phase 6) uses [`ReqwestTransport`] and
//! [`MsgpackTransport`].
//!
//! Change-ledger note: Python's `Workspace` exposes `changed_files` as a
//! mutable attribute that `run()` clears per run. The Rust [`Workspace`]
//! owns its ledger behind a lock with no external mutation API, so the
//! runtime keeps its own per-run ledger (`run_changed`), cleared at the
//! start of every `run`, and records every write made through the run's
//! tools. Reports, fingerprints, and coverage read only this ledger, so a
//! second run never sees the first run's files — exactly like Python.
//!
//! [`ReqwestTransport`]: crate::transport::ReqwestTransport
//! [`MsgpackTransport`]: crate::transport::MsgpackTransport
//! [`Workspace`]: phlow_workspace::Workspace

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use phlow_checks::{CheckPins, CheckReport, CheckRunner, RunAllReport, pin_checks};
use phlow_config::{FlowConfig, ModelRole};
use phlow_editor::{EditorBridge, EditorTransport, TIMEOUT_DEFAULT};
use phlow_llm::LlmTransport;
use phlow_llm::transport::OllamaBackend;
use phlow_workspace::Workspace;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::RuntimeError;
use crate::prompt::{
    ContractVariant, ROLES, closing_instruction_for_role_variant, normalize_tool_calls,
    reviewer_verdict_normalized, system_prompt_for_role_variant, verdict_retry_instruction,
};
use crate::report::{new_report, run_all_report_to_value};
use crate::tools::{schemas_for_role, tool_function};

/// Model summary cap, in characters.
pub const SUMMARY_CHARS_MAX: usize = 16_000;
/// Maximum candidates in best-of-k mode, including the first sample.
pub const BEST_OF_K_MAX: u32 = 8;
/// Watchdog threshold in tool calls (D-1062): the number of tool calls a
/// planner or reviewer may make within one role run without returning its
/// artifact (plan / verdict) before the runtime fires the watchdog: it
/// injects the closing instruction and closes tool access for the rest of
/// the run, so the role can only answer in text. Liveness only; the
/// phlowgard `decide()` gate is untouched.
///
/// The default is evidence-set, not round: in the rung-1 live S2 run
/// (max_iterations = 6) spontaneous artifacts arrived after at most five
/// tool-only turns, while every never-speaking role spent all six. A
/// threshold of five therefore fires after the fifth tool call and leaves
/// the sixth, still in-budget turn as the forced text turn (turns stay
/// below max_iterations + 1) instead of needing the rung-1 closing turn
/// one turn past the budget. A run whose turns batch several calls fires
/// earlier in turns; either way the threshold is reachable before
/// iteration-budget exhaustion in the S2 posture, never dead code there.
pub const WATCHDOG_TOOL_CALLS: u64 = 5;
/// Best-of-k workspace snapshot cap: files per snapshot.
const SNAPSHOT_FILES_MAX: usize = 4_096;
/// Best-of-k workspace snapshot cap: bytes per file.
const SNAPSHOT_FILE_BYTES_MAX: u64 = 16 * 1024 * 1024;
/// Best-of-k workspace snapshot cap: total bytes per snapshot.
const SNAPSHOT_TOTAL_BYTES_MAX: u64 = 64 * 1024 * 1024;
/// Cap on the per-check (name, status) pairs recorded on one
/// `phlow_check` event (D-1075 rung 2 instrumentation). Configured check
/// counts are operator-bounded, but an event is a report artifact and
/// stays bounded regardless of configuration size.
const CHECK_EVENT_RESULTS_MAX: usize = 64;
/// Tool result cap, in characters of Python-compatible JSON.
pub const TOOL_RESULT_CHARS_MAX: usize = 40_000;
/// Preview cap inside a truncated tool result, in characters.
pub const TOOL_RESULT_PREVIEW_CHARS: usize = 38_000;
/// Statuses that count as verification failures.
const FAILURE_STATUSES: [&str; 4] = ["failed", "stale", "error", "timeout"];
/// Check kinds that count as static-analysis evidence.
const STATIC_CHECK_KINDS: [&str; 3] = ["lint", "typecheck", "diagnostics"];
/// File extensions that never need static-analysis coverage.
const NON_CODE_EXTENSIONS: [&str; 9] = [
    ".md", ".txt", ".rst", ".json", ".toml", ".yaml", ".yml", ".lock", ".csv",
];
/// `editor_debug` actions the runtime lets the model invoke. Debug
/// launch/run is manual, never a model tool: any other action is rejected
/// here, before it reaches the bridge (mirroring `runtime.py`).
const DEBUG_TOOL_ACTIONS: [&str; 4] = ["status", "list", "config", "discover"];

const _: () = assert!(
    TOOL_RESULT_PREVIEW_CHARS < TOOL_RESULT_CHARS_MAX,
    "preview must fit inside the tool result cap"
);
const _: () = assert!(SUMMARY_CHARS_MAX > 0, "summary cap must be positive");
const _: () = assert!(
    WATCHDOG_TOOL_CALLS > 0,
    "watchdog threshold must be positive"
);

/// Language name for a lowercase dotted extension, mirroring `FILETYPES`.
fn language_for_extension(extension: &str) -> &'static str {
    match extension {
        ".py" => "python",
        ".rs" => "rust",
        ".go" => "go",
        ".ts" | ".tsx" => "typescript",
        ".js" | ".jsx" => "javascript",
        ".lua" => "lua",
        ".sh" | ".bash" => "bash",
        ".c" | ".h" => "c",
        ".cc" | ".cpp" | ".hpp" => "cpp",
        ".nix" => "nix",
        ".java" => "java",
        ".kt" => "kotlin",
        ".rb" => "ruby",
        ".hs" => "haskell",
        ".ex" | ".exs" => "elixir",
        ".zig" => "zig",
        ".swift" => "swift",
        _ => "unknown",
    }
}

/// Lowercase dotted suffix of `path` (`""` when there is none), mirroring
/// `Path(path).suffix.lower()`.
fn path_extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{}", extension.to_lowercase()))
        .unwrap_or_default()
}

/// Python truthiness for JSON values (`modified`/`dirty_buffers` flags).
fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None => false,
        Some(value) => is_truthy_value(value),
    }
}

/// Python truthiness for a JSON value: null, false, zero (int or float),
/// empty string/array/object are falsy; everything else is truthy.
fn is_truthy_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            number.as_i64().is_some_and(|int| int != 0)
                || number.as_u64().is_some_and(|uint| uint != 0)
                || number.as_f64().is_some_and(|float| float != 0.0)
        }
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// `{"status": "error", "verified": false, "error": message}`.
fn error_report(message: impl Into<String>) -> Value {
    let mut report = Map::new();
    report.insert("status".to_owned(), Value::String("error".to_owned()));
    report.insert("verified".to_owned(), Value::Bool(false));
    report.insert("error".to_owned(), Value::String(message.into()));
    Value::Object(report)
}

/// `{"status": "error", "error": message}`: the `call_tool` failure shape.
/// Unlike [`error_report`], this carries no `"verified"` key, mirroring
/// Python's `call_tool` (`{"status": "error", "error": str(exc)}`).
fn tool_error(message: impl Into<String>) -> Value {
    let mut result = Map::new();
    result.insert("status".to_owned(), Value::String("error".to_owned()));
    result.insert("error".to_owned(), Value::String(message.into()));
    Value::Object(result)
}

/// `{"status", "verified", "checks": [], "reason", "source"}` gate report.
fn gate_report(status: &str, verified: bool, reason: String, source: &str) -> Value {
    let mut report = Map::new();
    report.insert("status".to_owned(), Value::String(status.to_owned()));
    report.insert("verified".to_owned(), Value::Bool(verified));
    report.insert("checks".to_owned(), Value::Array(Vec::new()));
    report.insert("reason".to_owned(), Value::String(reason));
    report.insert("source".to_owned(), Value::String(source.to_owned()));
    Value::Object(report)
}

/// The runtime capability advertisement: single writer, no arbitrary
/// commands, no plugins, POSIX no-follow file I/O on Unix.
fn capabilities_status() -> Map<String, Value> {
    let mut capabilities = Map::new();
    capabilities.insert("single_writer".to_owned(), Value::Bool(true));
    capabilities.insert("read_only_concurrency".to_owned(), Value::Number(1.into()));
    capabilities.insert("arbitrary_commands".to_owned(), Value::Bool(false));
    capabilities.insert("plugins".to_owned(), Value::Bool(false));
    capabilities.insert(
        "file_io".to_owned(),
        Value::String(
            if cfg!(unix) {
                "posix-no-follow"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
    );
    capabilities
}

/// Attach the coverage list and revision to a verification report,
/// downgrading it when static analysis is missing or failing.
fn apply_coverage_gate(verification: &mut Value, coverage: &[Value], revision: u64) {
    let all_ok = coverage
        .iter()
        .all(|item| item.get("status") == Some(&Value::String("ok".to_owned())));
    let object = verification
        .as_object_mut()
        .expect("check report is an object");
    object.insert("coverage".to_owned(), Value::Array(coverage.to_vec()));
    object.insert("revision".to_owned(), Value::Number(revision.into()));
    if !all_ok {
        let status = object
            .get("status")
            .and_then(|status| status.as_str())
            .unwrap_or("");
        let status = if FAILURE_STATUSES.contains(&status) {
            status.to_owned()
        } else {
            "unverified".to_owned()
        };
        object.insert("status".to_owned(), Value::String(status));
        object.insert("verified".to_owned(), Value::Bool(false));
        object.insert(
            "reason".to_owned(),
            Value::String("Missing or failing static analysis for changed source".to_owned()),
        );
    }
}

/// Names of required, passing static checks covering a path's language.
///
/// A configured filetype covers the path when it names the language
/// (`"rust"`), the extension with or without its dot (`".rs"` or
/// `"rs"`), or the wildcard `"*"`. All three spellings appear in real
/// operator configs — the rung-3 corpus seat declared `["rs", "toml"]`
/// and silently matched nothing, so every run on that seat failed the
/// coverage gate despite green checks (rung 4, investigation 1). The
/// matcher accepts every natural spelling rather than leaving one
/// spelling as a silent no-evidence trap.
fn check_evidence(checks: &[Value], language: &str, extension: &str) -> Vec<String> {
    let undotted = extension.strip_prefix('.').unwrap_or(extension);
    checks
        .iter()
        .filter(|check| {
            check.get("required") == Some(&Value::Bool(true))
                && check.get("status") == Some(&Value::String("ok".to_owned()))
                && check
                    .get("kind")
                    .and_then(|kind| kind.as_str())
                    .is_some_and(|kind| STATIC_CHECK_KINDS.contains(&kind))
                && check
                    .get("filetypes")
                    .and_then(|filetypes| filetypes.as_array())
                    .is_some_and(|filetypes| {
                        filetypes.iter().any(|filetype| {
                            filetype.as_str().is_some_and(|filetype| {
                                filetype == language
                                    || filetype == extension
                                    || filetype == undotted
                                    || filetype == "*"
                            })
                        })
                    })
        })
        .filter_map(|check| {
            check
                .get("name")
                .and_then(|name| name.as_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Mark a verification object `"stale"`: drift was observed after the
/// reviewer ran, so the evidence no longer describes the workspace.
/// One best-of-k candidate: its cycle triple, the exact bytes it left
/// in each changed file (`None` = absent after the candidate ran), and
/// the fingerprint its verification evidence was computed against.
struct CandidateOutcome {
    /// Generation order, `0..k`.
    index: u32,
    /// The candidate's coder role result.
    coder: Value,
    /// The candidate's reviewer role result.
    reviewer: Value,
    /// The candidate's host verification evidence.
    verification: Value,
    /// Changed file contents, by relative path.
    changed: std::collections::BTreeMap<String, Option<Vec<u8>>>,
    /// `Runtime::fingerprint` of the candidate's changed files.
    fingerprint: Map<String, Value>,
}

/// A bounded capture of the workspace tree for best-of-k restores.
struct WorkspaceSnapshot {
    /// File bytes by `/`-joined relative path.
    files: std::collections::BTreeMap<String, Vec<u8>>,
}

/// The score of one coder workspace state, derived from the
/// `phlow_check` result the model actually received (D-1075 rung 2).
///
/// The tuple is `(aggregate_rank, ok_checks)`, compared
/// lexicographically — verification-first, in the `candidate_rank`
/// spirit: the result's aggregate status ranks `ok` (2) above
/// `unverified` (1) above anything else (0: `failed`, `stale`,
/// `error`, `timeout`, `unavailable`); ties on the aggregate break on
/// the count of checks in the result detail whose status is `ok`.
/// A state with no check evidence at all (writes after the last
/// `phlow_check`, or no `phlow_check` yet) scores `(0, 0)`, so an
/// unverified trailing state never displaces a scored snapshot, and
/// snapshot ties keep the earliest snapshot (displacement requires a
/// strictly greater score).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct AnytimeScore {
    aggregate_rank: u64,
    ok_checks: u64,
}

/// Score a `phlow_check` result value; total over every result shape
/// the checks runner can return, including the compact unknown-name
/// report (no `checks` array → zero ok checks, aggregate as reported).
fn anytime_score(result: &Value) -> AnytimeScore {
    let aggregate_rank = match result.get("status").and_then(|status| status.as_str()) {
        Some("ok") => 2,
        Some("unverified") => 1,
        _ => 0,
    };
    let ok_checks = result
        .get("checks")
        .and_then(|checks| checks.as_array())
        .map(|checks| {
            checks
                .iter()
                .filter(|check| check.get("status") == Some(&Value::String("ok".to_owned())))
                .count() as u64
        })
        .unwrap_or(0);
    AnytimeScore {
        aggregate_rank,
        ok_checks,
    }
}

/// The coder's retained anytime candidate (D-1075 rung 2): the best
/// scored workspace state seen at a `phlow_check` in the current coder
/// stage, held so budget exhaustion can restore it over a worse final
/// state. The tree capture reuses the best-of-k snapshot/restore
/// primitives; `changed` mirrors [`CandidateOutcome`] `changed`
/// (path → bytes, `None` = absent) for the run-ledger repair on
/// restore.
struct AnytimeSnapshot {
    /// The role turn whose `phlow_check` produced this score.
    turn: u64,
    /// The score that retained this snapshot.
    score: AnytimeScore,
    /// The aggregate status string of the scoring result.
    aggregate: String,
    /// Full-tree capture for restore.
    tree: WorkspaceSnapshot,
    /// Changed-file bytes at capture time, by relative path.
    changed: std::collections::BTreeMap<String, Option<Vec<u8>>>,
}

/// The provenance record published in the coder's role state when an
/// anytime snapshot is retained: the turn and score that retained it,
/// and whether exhaustion later restored it. The record appears only
/// when the mechanism engaged (a snapshot was taken).
fn anytime_snapshot_record(
    turn: u64,
    aggregate: &str,
    score: AnytimeScore,
    restored: bool,
) -> Value {
    serde_json::json!({
        "turn": turn,
        "aggregate": aggregate,
        "aggregate_rank": score.aggregate_rank,
        "ok_checks": score.ok_checks,
        "restored": restored,
    })
}

/// Per-coder-stage tracking for the anytime contract (D-1075 rung 2):
/// the score of the most recent `phlow_check` result and whether any
/// successful write landed after it. Reset at every coder stage start.
#[derive(Default)]
struct CoderStage {
    /// Score of the latest `phlow_check` result this stage, if any.
    last_check_score: Option<AnytimeScore>,
    /// A `file_write` succeeded after that result was received.
    wrote_after_check: bool,
}

/// The ordinary cycle-approval rule, shared by `run_inner` and the
/// best-of-k early exit: coder ok, reviewer approves, host verified.
fn cycle_approved(coder: &Value, reviewer: &Value, verification: &Value) -> bool {
    coder.get("status") == Some(&Value::String("ok".to_owned()))
        && reviewer.get("approved") == Some(&Value::Bool(true))
        && reviewer.get("status") == Some(&Value::String("ok".to_owned()))
        && verification.get("verified") == Some(&Value::Bool(true))
}

/// Selection rank for one best-of-k candidate. Verification evidence
/// outranks the reviewer, which outranks coder self-report; this is
/// selection by verification, never consensus among candidates.
fn candidate_rank(candidate: &CandidateOutcome) -> (bool, bool, bool, bool) {
    (
        candidate.verification.get("verified") == Some(&Value::Bool(true)),
        candidate.verification.get("status") == Some(&Value::String("ok".to_owned())),
        candidate.reviewer.get("approved") == Some(&Value::Bool(true))
            && candidate.reviewer.get("status") == Some(&Value::String("ok".to_owned())),
        candidate.coder.get("status") == Some(&Value::String("ok".to_owned())),
    )
}

/// The per-candidate record published in the report's `best_of_k` block.
fn candidate_summary(candidate: &CandidateOutcome) -> Value {
    serde_json::json!({
        "index": candidate.index,
        "coder_status": candidate.coder.get("status").cloned().unwrap_or(Value::Null),
        "reviewer_approved": candidate.reviewer.get("approved").cloned().unwrap_or(Value::Null),
        "verification_status": candidate.verification.get("status").cloned().unwrap_or(Value::Null),
        "verified": candidate.verification.get("verified").cloned().unwrap_or(Value::Null),
        "changed_files": candidate.changed.keys().cloned().collect::<Vec<_>>(),
    })
}

fn mark_stale(verification: &mut Value, reason: &str) {
    let object = verification
        .as_object_mut()
        .expect("verification is an object");
    object.insert("status".to_owned(), Value::String("stale".to_owned()));
    object.insert("verified".to_owned(), Value::Bool(false));
    object.insert("reason".to_owned(), Value::String(reason.to_owned()));
}

/// Lowercase hex of bytes (SHA-256 digests for fingerprints).
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Append spawn-audit keys to each rendered check, after its Python-parity
/// keys. They appear only when a spawn was decided (as `returncode` appears
/// only when a process ran): who asked, when, and the pinned executable
/// identity. A pre-spawn refusal also carries the pinned and observed
/// identities side by side (`null` when the executable no longer resolves).
fn insert_check_audit(result: &mut Value, run_all: &RunAllReport) {
    let rendered = result
        .get_mut("checks")
        .and_then(Value::as_array_mut)
        .expect("check report has a checks array");
    assert_eq!(
        rendered.len(),
        run_all.checks.len(),
        "one rendered entry per check report"
    );
    for (entry, report) in rendered.iter_mut().zip(&run_all.checks) {
        let out = entry.as_object_mut().expect("rendered check is an object");
        insert_audit_fields(out, report);
    }
}

fn insert_audit_fields(out: &mut Map<String, Value>, report: &CheckReport) {
    let path_value = |path: &Path| Value::String(path.to_string_lossy().into_owned());
    let Some(started_at) = &report.started_at else {
        return;
    };
    out.insert("actor".to_owned(), Value::String(report.actor.to_owned()));
    out.insert("started_at".to_owned(), Value::String(started_at.clone()));
    let Some(pin) = &report.pin else {
        return;
    };
    out.insert("canonical_path".to_owned(), path_value(&pin.canonical_path));
    out.insert("sha256".to_owned(), Value::String(pin.sha256.clone()));
    let Some(refusal) = &report.pin_refusal else {
        return;
    };
    let observed = refusal.observed.as_ref();
    out.insert(
        "pinned_canonical_path".to_owned(),
        path_value(&pin.canonical_path),
    );
    out.insert(
        "pinned_sha256".to_owned(),
        Value::String(pin.sha256.clone()),
    );
    out.insert(
        "observed_canonical_path".to_owned(),
        observed.map_or(Value::Null, |seen| path_value(&seen.canonical_path)),
    );
    out.insert(
        "observed_sha256".to_owned(),
        observed.map_or(Value::Null, |seen| Value::String(seen.sha256.clone())),
    );
}

/// Whether `configured` names a model in the backend's served list.
/// Ollama reports bare names with their tag attached (`name:latest`)
/// while configs habitually omit the default tag, so a tagless
/// configured name also matches its `:latest` entry. A configured name
/// carrying an explicit tag matches only exactly.
fn served_contains(served: &[String], configured: &str) -> bool {
    served.iter().any(|name| {
        name == configured
            || (!configured.contains(':') && name.strip_suffix(":latest") == Some(configured))
    })
}

/// Cache for the backend's served-model list, probed lazily by the first
/// role that declares a specialist. The probe runs at most once per
/// runtime; a failed probe is remembered so a down backend is not
/// re-queried on every role call.
enum ServedModels {
    /// No specialist-bearing role has run yet.
    Unprobed,
    /// The probe failed; availability is unknown, so no role falls back.
    Unavailable,
    /// Model names the backend reported serving at probe time.
    Known(Vec<String>),
}

/// The safe agent runtime. See the module docs for the safety contract.
/// The caller identity of this runtime's provenance-gate
/// session. One runtime is one session: the gate keys it by this
/// caller with no task, so every `run` of the instance continues
/// the same trajectory and corpus.
const PROVENANCE_GATE_CALLER: &str = "phlow-runtime";

pub struct Runtime<L: LlmTransport, E: EditorTransport> {
    config: FlowConfig,
    workspace: Workspace,
    backend: Option<OllamaBackend<L>>,
    editor: EditorBridge<E>,
    editor_configured: bool,
    /// Single-writer lock. Shared ownership (not a plain field) so the
    /// guard never borrows `self`: `run`/`check` hold it across `&mut self`
    /// calls, which a field borrow would forbid.
    writer: Arc<Mutex<()>>,
    last_report: Option<Value>,
    closed: bool,
    checked_editor_snapshot: Option<Value>,
    run_changed: BTreeSet<String>,
    /// Check executables pinned at construction, the operator-config
    /// admission point; every later check run verifies against these.
    check_pins: CheckPins,
    /// Lazily probed served-model list for specialist fallback decisions.
    served_models: ServedModels,
    /// The joint-attention dispatch gate, when the embedding (CLI/MCP
    /// server) installed one. Consulted only when the operator config
    /// enables `[attention]`; see [`crate::attention`].
    attention_gate: Option<crate::attention::AttentionGate>,
    /// The SRGuard provenance gate, when the embedding installed
    /// one via [`Runtime::set_provenance_gate`]. Consulted at
    /// every tool dispatch; see that setter.
    provenance_gate: Option<phlow_mcp::TrajectoryGate>,
    /// The external MCP tool host, when the embedding installed
    /// one via [`Runtime::set_mcp_tool_host`]. Its admitted tools
    /// join [`Runtime::schemas`] for their configured roles and
    /// dispatch through policy; see [`phlow_mcp::McpToolHost`].
    mcp_host: Option<phlow_mcp::McpToolHost>,
    /// The most recent intake approval and admission, held for resume
    /// revalidation. Set by `intake_task`; see [`crate::intake`].
    intake_approval: Option<crate::intake::Approval>,
    intake_admission: Option<crate::intake::Admission>,
    /// Run-scoped model override from the utility pre-gate (mid route
    /// with a cheap model configured): every role uses this model for
    /// the current run. Set and cleared inside `run_inner`; it never
    /// persists across runs and never mutates the operator config.
    run_model_override: Option<String>,
    /// Run-scoped cycle cap from the utility pre-gate (mid route
    /// without a cheap model). Same lifetime as `run_model_override`.
    run_max_cycles: Option<u32>,
    /// Feedback-store path for the per-run outcome record (PH-1), set
    /// by the embedder via [`Runtime::set_outcome_db`]. `None` (the
    /// default) records nothing: library embedders choose their store,
    /// while the CLI/MCP wiring always sets it, so every production
    /// run leaves exactly one append-only outcome row.
    outcome_db: Option<PathBuf>,
    /// Cue directory for the PH-K2 live drain (INDEX §2.2), set by
    /// the embedder via [`Runtime::set_cue_dir`]. `None` (the
    /// default) resolves to phlow's own default cue home at drain
    /// time; when neither resolves, runs behave exactly as before
    /// PH-K2 — no cue keys on the report.
    cue_dir: Option<PathBuf>,
    /// Lane scope the cue drain enforces (PH-K2): which labelled
    /// cues this runtime will consume. The default,
    /// [`phlow_checks::cue::LaneScope::Unrestricted`], fits phlow's
    /// own posture — its records fail closed to the restricted lane
    /// (PH-7) — and every `run-done` answer carries the original
    /// cue's labels, so a general-scope reader never sees a
    /// restricted answer. An embedder serving a general-only seat
    /// narrows it via [`Runtime::set_cue_scope`].
    cue_scope: phlow_checks::cue::LaneScope,
    /// Best-of-k candidate count for the first coder cycle, set by the
    /// embedder via [`Runtime::set_best_of_k`]. `1` (the default) is the
    /// current single-sample behaviour, byte-for-byte.
    best_of_k: u32,
    /// Contract variants for the planner and reviewer (D-1063), set by
    /// the embedder via the `set_*_contract_variant` methods.
    /// `Canonical` (the default) is the hand-written contract as
    /// amended by the rung-3 adoption, byte-for-byte.
    planner_contract_variant: ContractVariant,
    reviewer_contract_variant: ContractVariant,
    /// The coder's contract variant slot (D-1075 rung 2): same plumbing
    /// as the planner/reviewer slots, so rung 3 can define and probe
    /// coder variants without further plumbing changes. Canonical is
    /// the only shipped variant in this rung.
    coder_contract_variant: ContractVariant,
    /// The retained anytime snapshot for the coder stage currently in
    /// `role` (D-1075 rung 2); `None` outside a coder stage and until
    /// the stage's first scored `phlow_check`. Single-role-at-a-time
    /// execution (the writer lock) means one slot suffices.
    anytime_snapshot: Option<AnytimeSnapshot>,
    /// Score/write tracking for the current coder stage; see
    /// [`CoderStage`].
    coder_stage: CoderStage,
    /// The active role run's tool-catalog pruner (Tool-Prune
    /// tranche 2); `None` outside a role run. Set by `role` for
    /// exactly the run's duration; consulted by the turn loop (the
    /// active slice offered to the model) and by `call_tool`
    /// (wrong-prune accounting and escalation).
    tool_pruning: Option<crate::pruning::ToolPruning>,
    /// Monotonic counter naming pruning sessions within this
    /// runtime (`role-<n>-<role>`); never reset, so event streams
    /// from successive runs cannot be conflated.
    prune_seq: u64,
    /// Embedder-supplied criteria hints for the session pruner,
    /// appended after the role's standing hint; empty by default.
    /// Set via [`Runtime::set_tool_prune_hints`].
    prune_session_hints: Vec<String>,
    /// Embedder-supplied per-tool criteria hints for the session
    /// pruner, applied at catalog index time; empty by default.
    /// Set via [`Runtime::set_tool_prune_catalog_hints`].
    prune_catalog_hints: Vec<(String, String)>,
}

impl<L: LlmTransport, E: EditorTransport> Runtime<L, E> {
    /// Build the runtime from a validated config and the two transports.
    ///
    /// `nvim_socket` is the Neovim private-socket path (or `None`); the
    /// editor transport is built separately (it owns its own copy for the
    /// lazy connection). `FlowConfig` can only exist validated, so there is
    /// no separate validation step.
    pub fn new(
        config: FlowConfig,
        llm_transport: L,
        editor_transport: E,
        nvim_socket: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let protected: Vec<PathBuf> = config
            .config_path()
            .map(|path| vec![path.clone()])
            .unwrap_or_default();
        let workspace = Workspace::open(config.workspace_dir(), config.trusted(), &protected)?;
        let check_pins = pin_checks(workspace.root(), config.checks());
        let backend = OllamaBackend::new(config.ollama().clone(), llm_transport);
        let editor = EditorBridge::new(nvim_socket.clone(), TIMEOUT_DEFAULT, editor_transport)?;
        Ok(Runtime {
            config,
            workspace,
            backend: Some(backend),
            editor,
            editor_configured: nvim_socket.is_some(),
            writer: Arc::new(Mutex::new(())),
            last_report: None,
            closed: false,
            checked_editor_snapshot: None,
            run_changed: BTreeSet::new(),
            check_pins,
            served_models: ServedModels::Unprobed,
            attention_gate: None,
            provenance_gate: None,
            mcp_host: None,
            intake_approval: None,
            intake_admission: None,
            run_model_override: None,
            run_max_cycles: None,
            outcome_db: None,
            cue_dir: None,
            cue_scope: phlow_checks::cue::LaneScope::Unrestricted,
            best_of_k: 1,
            planner_contract_variant: ContractVariant::Canonical,
            reviewer_contract_variant: ContractVariant::Canonical,
            coder_contract_variant: ContractVariant::Canonical,
            anytime_snapshot: None,
            coder_stage: CoderStage::default(),
            tool_pruning: None,
            prune_seq: 0,
            prune_session_hints: Vec::new(),
            prune_catalog_hints: Vec::new(),
        })
    }

    /// Set the best-of-k candidate count for the first coder cycle of
    /// each run. `k = 1` (the default) is the single-sample behaviour.
    ///
    /// With `k > 1` the first cycle is generated up to `k` times from the
    /// same context, each candidate in the workspace restored to its
    /// pre-cycle state first. The winner is selected by verification
    /// (host checks first, reviewer second — never by consensus among
    /// candidates), its changes are re-applied, and the run continues
    /// from it as the first cycle's result. Generation stops early at
    /// the first fully approved candidate. The mode requires a headless
    /// workspace: a run with an editor bridge configured fails with a
    /// typed error rather than desynchronising the editor.
    ///
    /// # Panics
    /// Panics when `k` is outside `1..=BEST_OF_K_MAX`; the count is an
    /// embedder contract, not external input.
    pub fn set_best_of_k(&mut self, k: u32) {
        assert!(
            (1..=BEST_OF_K_MAX).contains(&k),
            "best-of-k count must be in 1..=BEST_OF_K_MAX, got {k}"
        );
        self.best_of_k = k;
    }

    /// The configured best-of-k candidate count (`1` = single-sample).
    pub fn best_of_k(&self) -> u32 {
        self.best_of_k
    }

    /// Set the criteria hints the session tool pruner rides
    /// alongside each role run's brief (Tool-Prune tranche 2): the
    /// session's task criteria, in the host's words. The role's
    /// standing hint (see `crate::pruning::role_criteria_hint`)
    /// always precedes these. Every hinted prune records the hints
    /// and the exact set difference they caused in the run report's
    /// `tool_prune_events`, so a hint's effect stays inspectable
    /// after the fact.
    pub fn set_tool_prune_hints(&mut self, hints: Vec<String>) {
        self.prune_session_hints = hints;
    }

    /// Set per-tool criteria hints for the session tool pruner
    /// (Tool-Prune tranche 2): `(tool_name, hint_text)` pairs merged
    /// into that tool's retrieval criteria at index time — the
    /// paper's synonym-hint mitigation for paraphrase misses. A hint
    /// naming a tool outside a session's catalog is dropped at index
    /// time; the index records which hints actually applied.
    pub fn set_tool_prune_catalog_hints(&mut self, hints: Vec<(String, String)>) {
        self.prune_catalog_hints = hints;
    }

    /// Set the planner's contract variant (D-1063). The default,
    /// [`ContractVariant::Canonical`], is the rung-1 hand-written
    /// contract, byte-for-byte.
    ///
    /// # Panics
    /// Panics when `variant` does not apply to the planner; variant
    /// selection is an embedder contract, not external input.
    pub fn set_planner_contract_variant(&mut self, variant: ContractVariant) {
        assert!(
            variant.applies_to("planner"),
            "contract variant {} does not apply to role: planner",
            variant.id()
        );
        self.planner_contract_variant = variant;
    }

    /// The planner's configured contract variant.
    pub fn planner_contract_variant(&self) -> ContractVariant {
        self.planner_contract_variant
    }

    /// Set the reviewer's contract variant (D-1063). The default,
    /// [`ContractVariant::Canonical`], is the rung-1 hand-written
    /// contract, byte-for-byte.
    ///
    /// # Panics
    /// Panics when `variant` does not apply to the reviewer; variant
    /// selection is an embedder contract, not external input.
    pub fn set_reviewer_contract_variant(&mut self, variant: ContractVariant) {
        assert!(
            variant.applies_to("reviewer"),
            "contract variant {} does not apply to role: reviewer",
            variant.id()
        );
        self.reviewer_contract_variant = variant;
    }

    /// The reviewer's configured contract variant.
    pub fn reviewer_contract_variant(&self) -> ContractVariant {
        self.reviewer_contract_variant
    }

    /// Set the coder's contract variant (D-1075 rung 2). The default,
    /// [`ContractVariant::Canonical`], is the anytime contract,
    /// byte-for-byte. No non-canonical coder variant is defined in
    /// this rung; the slot exists so rung 3 can add one by extending
    /// [`ContractVariant`] and its `applies_to` rows only.
    ///
    /// # Panics
    /// Panics when `variant` does not apply to the coder; variant
    /// selection is an embedder contract, not external input.
    pub fn set_coder_contract_variant(&mut self, variant: ContractVariant) {
        assert!(
            variant.applies_to("coder"),
            "contract variant {} does not apply to role: coder",
            variant.id()
        );
        self.coder_contract_variant = variant;
    }

    /// The coder's configured contract variant.
    pub fn coder_contract_variant(&self) -> ContractVariant {
        self.coder_contract_variant
    }

    /// The contract variant in force for `role` in this runtime.
    fn contract_variant_for(&self, role: &str) -> ContractVariant {
        match role {
            "planner" => self.planner_contract_variant,
            "reviewer" => self.reviewer_contract_variant,
            _ => self.coder_contract_variant,
        }
    }

    /// Install the joint-attention dispatch gate. The gate is consulted
    /// only when the operator config enables `[attention]`; installing
    /// one without enabling it (or the reverse) leaves runs ungated but
    /// never changes any other behaviour.
    pub fn set_attention_gate(&mut self, gate: crate::attention::AttentionGate) {
        self.attention_gate = Some(gate);
    }

    /// Install the SRGuard provenance gate (Tranche 1's
    /// composition — `decide()` + the per-argument provenance
    /// step — wired into this loop by the forward programme).
    /// Every tool call the runtime dispatches is proposed to the
    /// gate's session trajectory before dispatch, and a
    /// successful dispatch is recorded with its output declared
    /// in the session corpus; each [`Runtime::run`] notes its
    /// task as the session's user turn first, so values the user
    /// actually supplied classify as user-supplied.
    ///
    /// The gate's policy must declare a contract for every tool
    /// the runtime can call: `decide()` refuses undeclared tools
    /// (fail closed), so an incomplete policy blocks the
    /// undeclared remainder of the runtime's toolset. No gate is
    /// installed by default, and a runtime without one behaves
    /// exactly as it did before this wiring.
    pub fn set_provenance_gate(&mut self, gate: phlow_mcp::TrajectoryGate) {
        self.provenance_gate = Some(gate);
    }

    /// Install the external MCP tool host (P1b). The host owns
    /// the operator-registered external servers; their admitted
    /// tools join [`Runtime::schemas`] for the roles each
    /// registration names, and calls dispatch through the host's
    /// admission, wiring, and projection policy. No host is
    /// installed by default, and a runtime without one behaves
    /// exactly as it did before this wiring.
    pub fn set_mcp_tool_host(&mut self, host: phlow_mcp::McpToolHost) {
        self.mcp_host = Some(host);
    }

    /// The provenance gate's session events for this runtime (the
    /// audit surface, provenance records included), when a gate
    /// is installed and its session exists.
    pub fn provenance_session_events(&self) -> Option<&[phlow_phlowgard::Event]> {
        self.provenance_gate
            .as_ref()
            .and_then(|gate| gate.session_events(PROVENANCE_GATE_CALLER, None))
    }

    /// The installed gate's shared board, if any. The MCP server adopts
    /// it (`McpServer::set_attention_board`) so the `phlow_attention_*`
    /// tools and the dispatch gate coordinate over one board.
    pub fn attention_board(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<phlow_attention::FocusBoard>>> {
        self.attention_gate.as_ref().map(|gate| gate.board())
    }

    /// Consult the utility pre-gate for `task` (called only when
    /// `[pregate]` is enabled). Borrows the backend for one bounded
    /// scorer call; a missing backend fails open like any other scorer
    /// failure. The verdict only routes dispatch — see
    /// [`crate::pregate`] for the boundary contract.
    fn consult_pregate(&mut self, task: &str) -> crate::pregate::PreGateVerdict {
        let config = self.config.pregate().clone();
        let signals = crate::pregate::TaskSignals::gather(task, &self.workspace);
        let Some(backend) = self.backend.as_mut() else {
            let mut unavailable =
                crate::pregate::UnavailableScorer::new("model backend unavailable");
            return crate::pregate::consult(&mut unavailable, &config, task, &signals);
        };
        let mut scorer = crate::pregate::ModelScorer::new(
            backend,
            config.scorer_model(),
            Duration::from_millis(config.timeout_ms()),
        );
        crate::pregate::consult(&mut scorer, &config, task, &signals)
    }

    /// True while a `run`/`check` holds the single-writer lock.
    pub fn is_busy(&self) -> bool {
        self.writer.try_lock().is_err()
    }

    /// True after [`Runtime::close`].
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The tool schemas visible to `role`, mirroring `Runtime.schemas`.
    pub fn schemas(&mut self, role: &str) -> Vec<Value> {
        let mut schemas = schemas_for_role(role, self.config.trusted(), &self.editor.schemas());
        if let Some(host) = &mut self.mcp_host {
            let model_role = match role {
                "planner" => ModelRole::Planner,
                "reviewer" => ModelRole::Reviewer,
                _ => ModelRole::Coder,
            };
            let builtin: std::collections::BTreeSet<String> = schemas
                .iter()
                .filter_map(|schema| schema["function"]["name"].as_str().map(str::to_owned))
                .collect();
            for schema in host.schemas_for_role(model_role) {
                let name = schema["function"]["name"].as_str().unwrap_or("");
                if !builtin.contains(name) {
                    schemas.push(schema);
                }
            }
        }
        schemas
    }

    /// This run's changed files, sorted. Mirrors Python's
    /// `workspace.changed_files`, which `run()` clears at the start: only
    /// writes made through this run's tools are listed, never files from
    /// earlier runs lingering in the workspace ledger.
    fn changed_files_sorted(&self) -> Vec<String> {
        self.run_changed.iter().cloned().collect()
    }

    /// Note a write in the run ledger, normalizing like Python's
    /// `str(Path(path))`.
    fn note_write(&mut self, path: &str) {
        let normalized: String = Path::new(path)
            .components()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned();
        self.run_changed.insert(normalized);
    }
}

/// Report-mutation helpers. The report is a plain JSON object (Python dict);
/// these keep key access total so model-shaped data cannot panic the loop.
mod report_mut {
    use serde_json::{Map, Value};

    pub fn object_mut(report: &mut Value) -> &mut Map<String, Value> {
        report.as_object_mut().expect("report is an object")
    }

    pub fn set(report: &mut Value, key: &str, value: Value) {
        object_mut(report).insert(key.to_owned(), value);
    }

    pub fn counter(report: &mut Value, key: &str) -> u64 {
        object_mut(report)
            .get(key)
            .and_then(|value| value.as_u64())
            .unwrap_or(0)
    }

    pub fn add(report: &mut Value, key: &str, delta: u64) {
        let next = counter(report, key).saturating_add(delta);
        set(report, key, Value::Number(next.into()));
    }

    pub fn push(report: &mut Value, key: &str, value: Value) {
        let array = object_mut(report)
            .entry(key.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        array
            .as_array_mut()
            .expect("report list field is an array")
            .push(value);
    }
}

impl<L: LlmTransport, E: EditorTransport> Runtime<L, E> {
    /// Execute one tool call for `role`. Never fails: every failure becomes
    /// `{"status": "error", "error": ...}`, mirroring `call_tool`.
    pub fn call_tool(&mut self, name: &str, args: &Value, role: &str) -> Value {
        assert!(ROLES.contains(&role), "unknown role: {role}");
        if self.closed {
            return tool_error("Runtime closed");
        }
        // Tool-Prune tranche 2: a dispatch against a tool the prune
        // excluded is a wrong-prune incident — the pruner records it
        // and escalates (the tool joins the active set) before this
        // returns, so a granted-after-escalation dispatch proceeds
        // below against the full schema list as usual. Only a pruner
        // configured without escalation could deny here, and the
        // runtime never configures one (the fail-open contract in
        // [`crate::pruning`]). Outside a role run there is no pruner
        // and this is skipped entirely.
        if let Some(pruning) = self.tool_pruning.as_mut()
            && pruning.request_tool(name) == crate::pruning::PruneAccess::DeniedPruned
        {
            return tool_error(format!("Tool '{name}' is unavailable for role {role}"));
        }
        let schemas = self.schemas(role);
        let parameters = match tool_function(&schemas, name) {
            Some(function) => function.get("parameters").cloned().unwrap_or(Value::Null),
            None => {
                return tool_error(format!("Tool '{name}' is unavailable for role {role}"));
            }
        };
        if !args.is_object() {
            return tool_error("Tool arguments must be an object");
        }
        if let Err(error) = phlow_mcp::validate_arguments(args, &parameters) {
            return tool_error(error.to_string());
        }
        // The step seam: note the dispatching role as the gate
        // session's current step before proposing, so a policy
        // with a step table bounds this call to the role's
        // scope. The role is the runtime's own stage —
        // host-asserted, never model-chosen — and a note failure
        // fails closed like any other gate failure.
        if let Err(error) = self.gate_note_step(role) {
            return tool_error(error);
        }
        // The provenance gate, when the embedding installed one:
        // the call is proposed to the session trajectory before
        // dispatch, and a successful dispatch is recorded with
        // its output. A refusal surfaces exactly like any other
        // tool error, and the call does not execute.
        let gate_digest = match self.gate_propose(name, args) {
            Ok(digest) => digest,
            Err(error) => return tool_error(error),
        };
        match self.dispatch_tool(name, args) {
            Ok(value) => {
                if let Some(digest) = gate_digest {
                    self.gate_record(name, &digest, &value);
                }
                value
            }
            Err(error) => tool_error(error.to_string()),
        }
    }

    /// Note the current workflow step (the dispatching role)
    /// in the installed gate, if any. With no gate installed
    /// this is a no-op and the call is exactly as gated as it
    /// was before this wiring existed.
    fn gate_note_step(&mut self, role: &str) -> Result<(), String> {
        let Some(gate) = &mut self.provenance_gate else {
            return Ok(());
        };
        gate.note_step(PROVENANCE_GATE_CALLER, None, role)
    }

    /// Propose one call to the installed provenance gate, if any.
    /// Returns the allowed decision's digest (for the
    /// post-dispatch record), or the refusal the caller surfaces:
    /// a `decide()` block rendered in plain words, a provenance
    /// hold, or a gate recording failure — the gate layer fails
    /// closed. With no gate installed this is `Ok(None)` and the
    /// call is exactly as gated as it was before this wiring
    /// existed.
    fn gate_propose(&mut self, name: &str, args: &Value) -> Result<Option<String>, String> {
        let Some(gate) = &mut self.provenance_gate else {
            return Ok(None);
        };
        match gate.propose(PROVENANCE_GATE_CALLER, None, name, args)? {
            decision if decision.is_allow() => Ok(Some(decision.digest().to_string())),
            phlow_phlowgard::Decision::Block(info) => {
                Err(phlow_mcp::trajectory::block_message(&info))
            }
            _ => Err("phlowgard: gate returned a non-allow, non-block decision".to_owned()),
        }
    }

    /// Record a successful dispatch in the gate session, with
    /// its output declared in the session corpus as this tool's
    /// output — the declaration later calls' provenance maps are
    /// computed against. A recording failure cannot un-execute
    /// the call, and the gate's own contract for oversized
    /// results already treats the note as best-effort bookkeeping
    /// (values sourced from an unrecorded result classify
    /// unattributed — the conservative direction), so a failure
    /// here is not surfaced as a tool error.
    fn gate_record(&mut self, name: &str, digest: &str, output: &Value) {
        if let Some(gate) = &mut self.provenance_gate {
            let _ =
                gate.record_result_with_output(PROVENANCE_GATE_CALLER, None, name, digest, output);
        }
    }

    /// The tool dispatch behind [`Runtime::call_tool`]; fallible so the
    /// caller can render one error shape.
    fn dispatch_tool(&mut self, name: &str, args: &Value) -> Result<Value, RuntimeError> {
        if self.editor_configured && (name == "file_read" || name == "file_write") {
            return self.editor_file_tool(name, args);
        }
        match name {
            "file_read" => {
                let path = tool_path(args)?;
                Ok(crate::report::read_result_to_value(
                    &self.workspace.read(&path)?,
                ))
            }
            "file_list" => {
                let path = args
                    .get("path")
                    .and_then(|path| path.as_str())
                    .unwrap_or(".");
                Ok(crate::report::list_result_to_value(
                    path,
                    &self.workspace.list(path)?,
                ))
            }
            "file_write" => {
                let path = tool_path(args)?;
                let content = args
                    .get("content")
                    .and_then(|content| content.as_str())
                    .ok_or_else(|| {
                        RuntimeError::Invalid("Tool arguments must be an object".to_owned())
                    })?;
                let result = self.workspace.write(&path, content)?;
                self.note_write(&path);
                Ok(crate::report::write_result_to_value(&result))
            }
            "phlow_check" => Ok(self.run_checks(
                args.get("name").and_then(|name| name.as_str()),
                "model.phlow_check",
            )),
            _ if phlow_editor::contract::EDITOR_TOOLS.contains(&name) => {
                self.editor_tool(name, args)
            }
            _ if self
                .mcp_host
                .as_ref()
                .is_some_and(|host| host.has_tool(name)) =>
            {
                self.mcp_tool(name, args)
            }
            _ => Err(RuntimeError::Invalid("Unknown tool".to_owned())),
        }
    }

    /// One external MCP tool call through the installed host:
    /// argument wiring, the wire call, and result projection all
    /// happen inside the host's policy boundary; the runtime
    /// hands the model the projected model view only.
    fn mcp_tool(&mut self, name: &str, args: &Value) -> Result<Value, RuntimeError> {
        let Value::Object(map) = args.clone() else {
            return Err(RuntimeError::Invalid(
                "Tool arguments must be an object".to_owned(),
            ));
        };
        let host = self
            .mcp_host
            .as_mut()
            .ok_or_else(|| RuntimeError::Invalid("Unknown tool".to_owned()))?;
        let projected = host
            .call(name, map, &self.workspace)
            .map_err(|error| RuntimeError::Invalid(error.to_string()))?;
        Ok(projected.model().clone())
    }

    /// `file_read`/`file_write` when the editor bridge is configured: the
    /// editor performs the I/O so open buffers stay synchronized.
    fn editor_file_tool(&mut self, name: &str, args: &Value) -> Result<Value, RuntimeError> {
        self.editor_context()?;
        let path = tool_path(args)?;
        self.workspace.path(&path, name == "file_write")?;
        if name == "file_write" {
            let content = args
                .get("content")
                .and_then(|content| content.as_str())
                .ok_or_else(|| {
                    RuntimeError::Invalid("Tool arguments must be an object".to_owned())
                })?;
            if content.len() > phlow_workspace::FILE_BYTES_MAX as usize {
                return Err(RuntimeError::Invalid(
                    "File content exceeds limit".to_owned(),
                ));
            }
            let result = self.editor.call(name, args);
            if result.get("status") == Some(&Value::String("ok".to_owned())) {
                self.note_write(&path);
            }
            return Ok(result);
        }
        let result = self.editor.call(name, args);
        let content_len = result
            .get("content")
            .and_then(|content| content.as_str())
            .unwrap_or("")
            .len();
        if content_len > phlow_workspace::FILE_BYTES_MAX as usize {
            return Err(RuntimeError::Invalid(
                "Editor file content exceeds limit".to_owned(),
            ));
        }
        Ok(result)
    }

    /// A rose.nvim editor tool: freshness gate, containment check for `path`
    /// args, the `editor_debug` action gate, then the bridge call.
    fn editor_tool(&mut self, name: &str, args: &Value) -> Result<Value, RuntimeError> {
        if self.editor_configured {
            self.editor_context()?;
        }
        if let Some(path) = args.get("path").and_then(|path| path.as_str()) {
            self.workspace.path(path, false)?;
        }
        if name == "editor_debug" {
            let action = args
                .get("action")
                .and_then(|action| action.as_str())
                .unwrap_or("status");
            if !DEBUG_TOOL_ACTIONS.contains(&action) {
                return Err(RuntimeError::Invalid(
                    "editor_debug launch/run is manual, not an agent tool".to_owned(),
                ));
            }
        }
        Ok(self.editor.call(name, args))
    }

    /// Execute one normalized tool call and build its tool message.
    ///
    /// Mirrors `_tool_turn`: the global budget is incremented and asserted,
    /// failures increment the role state's `tool_errors`, every call appends
    /// one event, and the result is JSON-encoded with the 40k truncation cap.
    fn tool_turn(
        &mut self,
        role: &str,
        call: &Value,
        report: &mut Value,
        state: &mut Map<String, Value>,
    ) -> Value {
        assert_eq!(
            call.get("type"),
            Some(&Value::String("function".to_owned()))
        );
        let id = call
            .get("id")
            .and_then(|id| id.as_str())
            .expect("normalized calls carry string ids")
            .to_owned();
        report_mut::add(report, "tool_calls", 1);
        assert!(
            report_mut::counter(report, "tool_calls")
                <= self.config.agent().max_tool_calls() as u64,
            "tool call budget exceeded"
        );
        let function = call
            .get("function")
            .and_then(|function| function.as_object())
            .expect("normalized calls carry function objects");
        let name = function.get("name").cloned().unwrap_or(Value::Null);
        let result = self.run_tool_call(role, &name, function);
        let check_call = phlow_check_call(&name, function);
        if role == "coder" {
            // Anytime tracking (D-1075 rung 2) happens per call, in
            // dispatch order, so a write batched after a check in the
            // same turn is correctly seen as unscored trailing work.
            match name.as_str() {
                Some("phlow_check") => self.note_coder_check(state, &result),
                Some("file_write")
                    if result.get("status") == Some(&Value::String("ok".to_owned())) =>
                {
                    self.coder_stage.wrote_after_check = true;
                }
                _ => {}
            }
        }
        record_tool_event(report, state, role, &name, &id, &result, check_call);
        let encoded = truncate_tool_result(&result);
        let mut message = Map::new();
        message.insert("role".to_owned(), Value::String("tool".to_owned()));
        message.insert("tool_call_id".to_owned(), Value::String(id));
        message.insert("name".to_owned(), name);
        message.insert("content".to_owned(), Value::String(encoded));
        Value::Object(message)
    }

    /// Parse a normalized call's arguments and dispatch through
    /// [`Runtime::call_tool`], which enforces role authorization and schema
    /// validation. Any failure renders as a tool error object.
    fn run_tool_call(&mut self, role: &str, name: &Value, function: &Map<String, Value>) -> Value {
        let parsed = match parse_tool_arguments(function.get("arguments")) {
            Ok(parsed) => parsed,
            Err(message) => return tool_error(message),
        };
        let Some(tool) = name.as_str() else {
            // Unreachable: normalization rejects non-string names. Kept
            // total so a malformed call cannot panic the loop.
            return tool_error(format!("Tool {name} is unavailable for role {role}"));
        };
        self.call_tool(tool, &parsed, role)
    }

    /// One model turn; returns the validated `(content, tool_calls)` shape.
    ///
    /// Mirrors `_chat`: the response's `choices[0].message` must be an object
    /// with a string `content` and a list `tool_calls`.
    fn chat(
        &mut self,
        messages: &[Value],
        tools: &[Value],
        model: &str,
    ) -> Result<(String, Vec<Value>), RuntimeError> {
        let backend = self.backend.as_mut().ok_or(RuntimeError::Closed)?;
        let response = backend.chat(messages, tools, Some(model))?;
        let message = response
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("message"))
            .filter(|message| message.is_object())
            .ok_or_else(|| RuntimeError::Invalid("Model message must be an object".to_owned()))?;
        let content = match message.get("content") {
            // Python: `message.get("content") or ""` — missing, null, and
            // falsy values become `""`; only a truthy non-string is an error.
            None => String::new(),
            Some(value) if !is_truthy_value(value) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => {
                return Err(RuntimeError::Invalid(
                    "Invalid model content/tool_calls shape".to_owned(),
                ));
            }
        };
        let calls = match message.get("tool_calls") {
            // Python: `message.get("tool_calls") or []` — same falsy rule.
            None => Vec::new(),
            Some(value) if !is_truthy_value(value) => Vec::new(),
            Some(Value::Array(calls)) => calls.clone(),
            Some(_) => {
                return Err(RuntimeError::Invalid(
                    "Invalid model content/tool_calls shape".to_owned(),
                ));
            }
        };
        Ok((content, calls))
    }

    /// Resolve the model a role actually calls: the configured name, or
    /// the default model when the role declares a specialist the backend
    /// is not serving. Returns the effective name and whether a fallback
    /// happened.
    ///
    /// Fallback is deliberately narrow. Roles without a specialist
    /// declaration, roles already naming the default model, and probe
    /// failures (availability unknown) keep the configured name, so
    /// behavior without `[specialists]` is unchanged. The served list is
    /// probed at most once per runtime and then cached.
    fn effective_model(&mut self, role: ModelRole, configured: &str) -> (String, bool) {
        let default = self.config.ollama().model().to_owned();
        let declared = self.config.specialist_for(role).is_some();
        if !declared || configured == default {
            return (configured.to_owned(), false);
        }
        if matches!(self.served_models, ServedModels::Unprobed) {
            self.served_models = match self.list_models() {
                Ok(models) => ServedModels::Known(models),
                Err(_) => ServedModels::Unavailable,
            };
        }
        match &self.served_models {
            ServedModels::Known(models) if !served_contains(models, configured) => (default, true),
            _ => (configured.to_owned(), false),
        }
    }

    /// Run one role's model loop, mirroring `_role`.
    ///
    /// Deviation from the Python reference, by Owner ruling: when the
    /// planner or reviewer exhausts its iteration budget on tool calls
    /// without a text turn, exactly one forced closing turn runs before
    /// the budget-exhausted state is declared (D-1060/D-1061; see
    /// [`Runtime::closing_turn`]). Python has no closing turn.
    ///
    /// Second deviation, D-1062: a watchdog generalises the closing turn
    /// inside the loop. Once a planner or reviewer has made
    /// [`RoleBudgets::watchdog_tool_calls`] tool calls in this run with
    /// no text turn yet, the closing instruction is appended as a user
    /// message and tool access closes for the remainder of the run:
    /// later turns are called with an empty tool list and any tool calls
    /// they still attempt are ignored, never dispatched. The firing is
    /// recorded in the role state (`watchdog_fired`,
    /// `watchdog_at_tool_calls`) from the moment it happens. The
    /// watchdog stays planner/reviewer-scoped: the coder's rung-1
    /// failure mode was not artifact-lessness mid-inspection but a
    /// write→check loop with no positive signal, so D-1075 rung 2
    /// fixes the coder with the anytime contract instead (below) and
    /// leaves the watchdog gate untouched. If a watchdog-fired role
    /// still never speaks, the loop exhausts and the rung-1 closing
    /// turn stacks on top; a role that answers after the watchdog
    /// needs no closing turn.
    ///
    /// Third deviation, D-1075 rung 2 (coder only): the anytime
    /// contract. Each coder `phlow_check` result scores the workspace
    /// state it describes ([`anytime_score`]); a strictly better score
    /// retains a full-tree snapshot ([`Runtime::note_coder_check`]).
    /// On budget exhaustion the retained snapshot is restored when it
    /// strictly outranks the final state, and only then does the
    /// coder's closing turn run, so its summary describes the patch as
    /// it stands post-restore. A coder that finishes spontaneously is
    /// untouched by all of this beyond the `anytime_snapshot`
    /// provenance record, which appears only when a snapshot was
    /// actually retained.
    fn role(
        &mut self,
        role: &str,
        task: &str,
        context: &Value,
        report: &mut Value,
    ) -> Result<Value, RuntimeError> {
        // Tool-Prune tranche 2: the catalog is assembled once, here
        // at the seam — the pruner starts over it before the first
        // turn and is closed out after the last, whatever path the
        // run took inside. The turn loop offers the pruner's active
        // slice; `call_tool` consults it for wrong-prune accounting.
        let tools = self.schemas(role);
        self.begin_tool_pruning(role, task, &tools);
        let result = self.role_inner(role, task, context, report, tools);
        self.finish_tool_pruning(report);
        result
    }

    /// Start the session pruner for one role run over its assembled
    /// catalog. Never fails: an unindexable catalog yields the
    /// pruner's full-catalog mode (see [`crate::pruning`]).
    fn begin_tool_pruning(&mut self, role: &str, task: &str, tools: &[Value]) {
        self.prune_seq += 1;
        let mut hints = vec![crate::pruning::role_criteria_hint(role).to_owned()];
        hints.extend(self.prune_session_hints.iter().cloned());
        let catalog_hints = self.prune_catalog_hints.clone();
        let config = tool_prune::session::SessionConfig {
            always_on: crate::pruning::ALWAYS_ON_TOOLS
                .iter()
                .map(|name| name.to_string())
                .collect(),
            ..Default::default()
        };
        let session_id = format!("role-{}-{}", self.prune_seq, role);
        self.tool_pruning = Some(crate::pruning::ToolPruning::start(
            tools,
            task,
            &hints,
            &catalog_hints,
            config,
            session_id,
        ));
    }

    /// Close out the role run's pruner. Its metrics stream joins the
    /// run report under `tool_prune_events` only when pruning
    /// engaged (see [`crate::pruning::ToolPruning::engaged`]); a
    /// pass-through session leaves the report exactly as it was.
    fn finish_tool_pruning(&mut self, report: &mut Value) {
        let Some(mut pruning) = self.tool_pruning.take() else {
            return;
        };
        if pruning.engaged() {
            for event in pruning.finish_events() {
                report_mut::push(report, "tool_prune_events", event);
            }
        }
    }

    fn role_inner(
        &mut self,
        role: &str,
        task: &str,
        context: &Value,
        report: &mut Value,
        tools: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        assert!(ROLES.contains(&role), "unknown role: {role}");
        let model_role = match role {
            "planner" => ModelRole::Planner,
            "reviewer" => ModelRole::Reviewer,
            _ => ModelRole::Coder,
        };
        let configured = match &self.run_model_override {
            Some(model) => model.clone(),
            None => self.config.model_for(model_role).to_owned(),
        };
        let (model, fell_back) = self.effective_model(model_role, &configured);
        let user_content = must_dumps(&serde_json::json!({"task": task, "context": context}));
        let variant = self.contract_variant_for(role);
        let mut messages = vec![
            serde_json::json!({"role": "system", "content": system_prompt_for_role_variant(role, variant)}),
            serde_json::json!({"role": "user", "content": user_content}),
        ];
        let mut state = Self::role_state(role, &model);
        if variant != ContractVariant::Canonical {
            // Provenance for probe measurement: a non-canonical role
            // run records the variant that produced its artifact. The
            // canonical default adds no field, so default reports are
            // unchanged byte-for-byte.
            state.insert(
                "contract_variant".to_owned(),
                Value::String(variant.id().to_owned()),
            );
        }
        if fell_back {
            state.insert("model_configured".to_owned(), Value::String(configured));
            state.insert(
                "model_fallback".to_owned(),
                Value::String("specialist_unavailable".to_owned()),
            );
        }
        let roles_len = roles_len(report);
        if role == "coder" {
            // Each coder stage starts with no retained candidate and
            // no check evidence (D-1075 rung 2).
            self.anytime_snapshot = None;
            self.coder_stage = CoderStage::default();
        }
        let budgets = RoleBudgets::from_config(self.config.agent());
        // Per-role-run tool-call count for the watchdog: the report
        // counter is global across roles and cycles, so this run's count
        // is the delta from the snapshot taken here.
        let tool_calls_at_start = report_mut::counter(report, "tool_calls");
        let mut watchdog_fired = false;
        for turn in 0..budgets.max_iterations {
            // The pruner's active slice for this turn — the full
            // catalog when the prune passed through or fell back —
            // charged as one step against the pruner's accounting.
            // The watchdog's tools-closed turn is unchanged.
            let turn_tools: Vec<Value> = if watchdog_fired {
                Vec::new()
            } else if let Some(pruning) = self.tool_pruning.as_mut() {
                pruning.note_step();
                pruning.active_tools()
            } else {
                tools.clone()
            };
            let active_tools: &[Value] = &turn_tools;
            if let Some(result) = self.role_turn(
                role,
                turn,
                roles_len,
                &mut messages,
                &mut state,
                active_tools,
                &model,
                report,
                &budgets,
                watchdog_fired,
            ) {
                return Ok(result);
            }
            // D-1062 watchdog: reaching this point means the turn ended
            // on tool calls, so no text artifact exists yet this run.
            if !watchdog_fired && matches!(role, "planner" | "reviewer") {
                let run_tool_calls =
                    report_mut::counter(report, "tool_calls").saturating_sub(tool_calls_at_start);
                if run_tool_calls >= budgets.watchdog_tool_calls {
                    watchdog_fired = true;
                    state.insert("watchdog_fired".to_owned(), Value::Bool(true));
                    state.insert(
                        "watchdog_at_tool_calls".to_owned(),
                        Value::Number(run_tool_calls.into()),
                    );
                    messages.push(serde_json::json!({
                        "role": "user",
                        "content": closing_instruction_for_role_variant(role, variant),
                    }));
                }
            }
        }
        let turns = state
            .get("turns")
            .and_then(|turns| turns.as_u64())
            .unwrap_or(0);
        assert_eq!(
            turns, budgets.max_iterations as u64,
            "role loop must run to budget"
        );
        // D-1060/D-1061: a planner or reviewer that spent every turn on
        // tool calls has not failed to think, it has failed to speak.
        // Give it exactly one forced closing turn (tools disabled) to emit
        // its artifact before the budget-exhausted state is declared.
        if matches!(role, "planner" | "reviewer") {
            let closing =
                self.closing_turn(role, roles_len, &mut messages, &mut state, &model, report);
            if let Some(result) = closing {
                return Ok(result);
            }
        }
        // D-1075 rung 2: the coder joins the closing-turn mechanism —
        // the rung-1 anatomy showed its missing artifact was likewise
        // one text turn (the summary). Order matters: first restore
        // the retained anytime snapshot when it strictly outranks the
        // final state, then run the closing turn, so the summary
        // describes the patch as it stands after any restore, and the
        // cycle's host verification runs against the restored state.
        if role == "coder" {
            self.restore_anytime_snapshot(&mut state);
            let closing =
                self.closing_turn(role, roles_len, &mut messages, &mut state, &model, report);
            if let Some(result) = closing {
                return Ok(result);
            }
        }
        state.insert("status".to_owned(), Value::String("unverified".to_owned()));
        state.insert(
            "error".to_owned(),
            Value::String("Role iteration budget exhausted".to_owned()),
        );
        Ok(finish_role(report, state, roles_len))
    }

    /// The initial per-role state object.
    fn role_state(role: &str, model: &str) -> Map<String, Value> {
        let mut state = Map::new();
        state.insert("role".to_owned(), Value::String(role.to_owned()));
        state.insert("model".to_owned(), Value::String(model.to_owned()));
        state.insert("status".to_owned(), Value::String("unverified".to_owned()));
        state.insert("turns".to_owned(), Value::Number(0.into()));
        state.insert("summary".to_owned(), Value::String(String::new()));
        state.insert("tool_errors".to_owned(), Value::Number(0.into()));
        state
    }

    /// One model turn. Returns `Some(result)` when the role finishes this
    /// turn (context/tool budget hit, protocol failure, or a text-only
    /// reply); `None` means the loop continues with tool results appended.
    ///
    /// `tools_closed` is the D-1062 watchdog state: this turn was called
    /// with an empty tool list, so tool calls in the reply are ignored and
    /// never dispatched (there is nothing to honour them with, and they
    /// do not spend the tool-call budget). A reply carrying text finishes
    /// through the normal text path; a reply with calls and no text means
    /// the role still has not spoken, so the loop continues tools-closed
    /// until the budget ends and the closing turn can stack.
    #[allow(clippy::too_many_arguments)]
    fn role_turn(
        &mut self,
        role: &str,
        turn: usize,
        roles_len: usize,
        messages: &mut Vec<Value>,
        state: &mut Map<String, Value>,
        tools: &[Value],
        model: &str,
        report: &mut Value,
        budgets: &RoleBudgets,
        tools_closed: bool,
    ) -> Option<Value> {
        if must_dumps(&Value::Array(messages.clone())).chars().count() > budgets.max_context_chars {
            role_terminal(state, "Context budget exhausted");
            return Some(finish_role(report, state.clone(), roles_len));
        }
        let turns = state
            .get("turns")
            .and_then(|turns| turns.as_u64())
            .unwrap_or(0);
        state.insert("turns".to_owned(), Value::Number((turns + 1).into()));
        report_mut::add(report, "model_calls", 1);
        let (content, calls) = match self.chat(messages, tools, model) {
            Ok(outcome) => outcome,
            Err(error) => {
                return Some(role_error(
                    report,
                    state.clone(),
                    roles_len,
                    format!("Backend/protocol failure: {error}"),
                ));
            }
        };
        if !tools_closed
            && calls.len() as u64
                > budgets
                    .max_tool_calls
                    .saturating_sub(report_mut::counter(report, "tool_calls"))
        {
            role_terminal(state, "Tool call budget exhausted");
            return Some(finish_role(report, state.clone(), roles_len));
        }
        let id_prefix = format!("{role}-{}-{turn}", roles_len + 1);
        let normalized = match normalize_tool_calls(&calls, &id_prefix) {
            Ok(normalized) => normalized,
            Err(error) => {
                return Some(role_error(
                    report,
                    state.clone(),
                    roles_len,
                    format!("Backend/protocol failure: {error}"),
                ));
            }
        };
        if tools_closed {
            // The calls are stripped from the recorded message, exactly
            // as in the closing turn: offered no tools, the role gets no
            // tool results back, and nothing is dispatched.
            messages.push(assistant_message(&content, &[]));
            if normalized.is_empty() || !content.is_empty() {
                finish_text_turn(role, &content, state);
                self.maybe_retry_reviewer_verdict(role, &content, messages, state, model, report);
                return Some(finish_role(report, state.clone(), roles_len));
            }
            return None;
        }
        messages.push(assistant_message(&content, &normalized));
        if normalized.is_empty() {
            finish_text_turn(role, &content, state);
            self.maybe_retry_reviewer_verdict(role, &content, messages, state, model, report);
            return Some(finish_role(report, state.clone(), roles_len));
        }
        for call in &normalized {
            let tool_message = self.tool_turn(role, call, report, state);
            messages.push(tool_message);
        }
        None
    }

    /// Score one coder `phlow_check` result and retain a snapshot of
    /// the workspace state it describes when it strictly outranks the
    /// retained snapshot (D-1075 rung 2). Ties keep the earliest
    /// snapshot. A state whose full-tree capture fails a snapshot cap
    /// is not retained (the score is still tracked as the stage's last
    /// check evidence); snapshotting never fails the stage.
    ///
    /// The provenance record (`anytime_snapshot` in the role state)
    /// appears only when a snapshot is actually retained, and is
    /// replaced when a better snapshot displaces it.
    fn note_coder_check(&mut self, state: &mut Map<String, Value>, result: &Value) {
        let score = anytime_score(result);
        self.coder_stage.last_check_score = Some(score);
        self.coder_stage.wrote_after_check = false;
        if self
            .anytime_snapshot
            .as_ref()
            .is_some_and(|snapshot| score <= snapshot.score)
        {
            return;
        }
        let Ok(tree) = self.snapshot_workspace() else {
            return;
        };
        let changed = self.capture_changed_files();
        let turn = state
            .get("turns")
            .and_then(|turns| turns.as_u64())
            .unwrap_or(0);
        let aggregate = result
            .get("status")
            .and_then(|status| status.as_str())
            .unwrap_or("unverified")
            .to_owned();
        let snapshot = AnytimeSnapshot {
            turn,
            score,
            aggregate,
            tree,
            changed,
        };
        state.insert(
            "anytime_snapshot".to_owned(),
            anytime_snapshot_record(snapshot.turn, &snapshot.aggregate, snapshot.score, false),
        );
        self.anytime_snapshot = Some(snapshot);
    }

    /// On coder budget exhaustion: restore the retained anytime
    /// snapshot when it strictly outranks the final state (D-1075
    /// rung 2). The final state's score is the stage's last
    /// `phlow_check` score, or `(0, 0)` when writes landed after that
    /// check (an unscored trailing state) or no check ever ran. A
    /// restore rewinds the workspace via the best-of-k restore
    /// primitive and repairs the run ledger to the snapshot's changed
    /// set; the provenance record's `restored` flag flips only when
    /// the restore actually happened.
    fn restore_anytime_snapshot(&mut self, state: &mut Map<String, Value>) {
        let Some(snapshot) = self.anytime_snapshot.take() else {
            return;
        };
        let final_score = if self.coder_stage.wrote_after_check {
            AnytimeScore::default()
        } else {
            self.coder_stage.last_check_score.unwrap_or_default()
        };
        if snapshot.score <= final_score {
            return;
        }
        if self.restore_workspace(&snapshot.tree).is_err() {
            return;
        }
        self.run_changed = snapshot.changed.keys().cloned().collect();
        if let Some(record) = state
            .get_mut("anytime_snapshot")
            .and_then(|record| record.as_object_mut())
        {
            record.insert("restored".to_owned(), Value::Bool(true));
        }
    }

    /// The current bytes of every file in the run ledger
    /// (path → bytes, `None` = absent), mirroring the
    /// [`CandidateOutcome`] `changed` capture in best-of-k.
    fn capture_changed_files(&self) -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
        let mut changed = std::collections::BTreeMap::new();
        for path in self.changed_files_sorted() {
            let bytes = std::fs::read(self.workspace.root().join(&path)).ok();
            changed.insert(path, bytes);
        }
        changed
    }

    /// The forced closing turn (D-1060/D-1061; coder added by D-1075
    /// rung 2): exactly one extra model turn, run only when the role
    /// exhausted its iteration budget on tool calls without ever
    /// emitting its artifact as text.
    ///
    /// The turn is called with an empty tool list — the payload builder
    /// omits `tools` entirely for an empty list, so tool use is off at the
    /// wire — and with [`closing_instruction_for_role`] appended as a user
    /// message demanding the artifact now. The reply is routed through
    /// [`finish_text_turn`], the same finish path as a spontaneous text
    /// turn, so a reviewer verdict parses via
    /// `reviewer_verdict_normalized` and a plan records identically.
    ///
    /// Contract:
    /// - fires at most once per role run: this is the only call site, it
    ///   runs after the bounded loop (never inside it), and `role` returns
    ///   its result immediately;
    /// - tool calls in the reply are ignored, never dispatched: no tools
    ///   were offered, so there is nothing to honour them with. The
    ///   reply's text goes through the text finish path exactly like a
    ///   garbage text turn would, so a garbage reviewer reply stays
    ///   `unverified` with `approved == false` — never a false approval;
    /// - a backend failure returns `None`, degrading to the caller's
    ///   budget-exhausted `unverified` state, never to a fabricated
    ///   artifact.
    ///
    /// The state carries `"closing_turn": true` from the moment the turn
    /// is attempted, and `turns`/`model_calls` count it like any other
    /// turn, so re-measurement can distinguish a spontaneous artifact
    /// from a forced one and audit the one extra call.
    fn closing_turn(
        &mut self,
        role: &str,
        roles_len: usize,
        messages: &mut Vec<Value>,
        state: &mut Map<String, Value>,
        model: &str,
        report: &mut Value,
    ) -> Option<Value> {
        assert!(
            matches!(role, "planner" | "reviewer" | "coder"),
            "closing turn is planner/reviewer/coder only: {role}"
        );
        state.insert("closing_turn".to_owned(), Value::Bool(true));
        messages.push(serde_json::json!({
            "role": "user",
            "content": closing_instruction_for_role_variant(
                role,
                self.contract_variant_for(role)
            ),
        }));
        let turns = state
            .get("turns")
            .and_then(|turns| turns.as_u64())
            .unwrap_or(0);
        state.insert("turns".to_owned(), Value::Number((turns + 1).into()));
        report_mut::add(report, "model_calls", 1);
        let (content, _calls) = match self.chat(messages, &[], model) {
            Ok(outcome) => outcome,
            Err(_) => return None,
        };
        messages.push(assistant_message(&content, &[]));
        finish_text_turn(role, &content, state);
        self.maybe_retry_reviewer_verdict(role, &content, messages, state, model, report);
        Some(finish_role(report, state.clone(), roles_len))
    }

    /// The D-1076 verdict-retry hook, called immediately after every
    /// `finish_text_turn` that ends a role run and before the role
    /// result is recorded. It is a no-op unless the reviewer just
    /// finished with a verdict that failed the strict parse, and it
    /// fires at most once per role run.
    ///
    /// Parse failure is recomputed exactly, never inferred from state
    /// strings: [`reviewer_verdict_normalized`] returns a map carrying
    /// an `"error"` key if and only if the strict parser rejected the
    /// content (a parsed verdict map is exactly
    /// `{approved, issues, summary}`). The failed reply must also be a
    /// verdict attempt — non-empty text: an empty or tool-call-only
    /// reply hands the retry nothing to re-form and stays the closing
    /// turn's domain. The `"verdict_retry"` state
    /// marker is the second gate: [`Runtime::verdict_retry`] sets it
    /// before the retry turn runs, so no finish path can retry twice.
    fn maybe_retry_reviewer_verdict(
        &mut self,
        role: &str,
        content: &str,
        messages: &mut Vec<Value>,
        state: &mut Map<String, Value>,
        model: &str,
        report: &mut Value,
    ) {
        if role != "reviewer" || state.contains_key("verdict_retry") {
            return;
        }
        if content.trim().is_empty() {
            // No verdict was attempted: there is no raw text to hand
            // back, so there is nothing for the retry to re-form. An
            // empty (or tool-call-only) reply stays the closing turn's
            // domain — a failure to speak, not a failure of form.
            return;
        }
        if !reviewer_verdict_normalized(content).contains_key("error") {
            return;
        }
        self.verdict_retry(content, messages, state, model, report);
    }

    /// The reviewer's verdict retry (D-1076): exactly one extra model
    /// turn, run only when the reviewer's reply just failed the strict
    /// verdict parse (see [`Runtime::maybe_retry_reviewer_verdict`]).
    ///
    /// The ruling this implements: the D-1075 S1 re-measure's remaining
    /// arm-A losses included reviewer approvals written as prose with
    /// an embedded JSON verdict, which the byte-strict parser rejected
    /// while the coder's patch stood host-verified. The fix is
    /// contract-side, not parser-side: the retry instruction hands the
    /// reviewer its own raw text back with the required verdict format
    /// restated and demands the verdict re-emitted in that format only.
    /// The parser is NOT loosened — the retry's reply is routed through
    /// [`finish_text_turn`] and the same strict parse, and its verdict
    /// is the one that counts.
    ///
    /// Contract:
    /// - fires at most once per role run: the only call site is the
    ///   hook above, the `"verdict_retry"` state marker is set before
    ///   the turn runs, and the retry's own finish never re-enters the
    ///   hook;
    /// - the turn is called with an empty tool list — tools are off at
    ///   the wire, exactly as in the closing turn — and tool calls in
    ///   the reply are ignored, never dispatched;
    /// - if the retry reply also fails the parse, the state keeps the
    ///   parse-failure outcome (`unverified`, `approved == false`, the
    ///   parse error): the parse failure is the recorded outcome,
    ///   never a silent pass and never an invented verdict;
    /// - a backend failure leaves the recorded parse failure untouched:
    ///   the stage degrades to the pre-D-1076 outcome plus the attempt
    ///   marker.
    ///
    /// Precedence with the closing turn and the watchdog: the retry is
    /// downstream of whichever turn produced the unparseable verdict.
    /// A spontaneous or watchdog-forced text finish leaves no closing
    /// turn pending (the closing turn exists only for runs that exhaust
    /// the loop without ever speaking), so the retry replaces nothing;
    /// a closing-turn reply that fails the parse gets the retry on top.
    /// A reviewer run therefore gains at most one closing turn and at
    /// most one verdict retry, never two of either. The retry is a
    /// contract mechanism, not a budget change: no `RoleBudgets` value
    /// is altered, and `turns`/`model_calls` count the retry turn like
    /// any other turn so re-measurement can audit the extra call.
    fn verdict_retry(
        &mut self,
        raw_content: &str,
        messages: &mut Vec<Value>,
        state: &mut Map<String, Value>,
        model: &str,
        report: &mut Value,
    ) {
        state.insert("verdict_retry".to_owned(), Value::Bool(true));
        messages.push(serde_json::json!({
            "role": "user",
            "content": verdict_retry_instruction(raw_content),
        }));
        let turns = state
            .get("turns")
            .and_then(|turns| turns.as_u64())
            .unwrap_or(0);
        state.insert("turns".to_owned(), Value::Number((turns + 1).into()));
        report_mut::add(report, "model_calls", 1);
        let (content, _calls) = match self.chat(messages, &[], model) {
            Ok(outcome) => outcome,
            Err(_) => return,
        };
        messages.push(assistant_message(&content, &[]));
        // The retry's verdict replaces the failed one wholesale: drop
        // the stale parse error so a parsed retry does not report one.
        state.remove("error");
        finish_text_turn("reviewer", &content, state);
    }
}

/// The `phlow_check` call shape for event instrumentation (D-1075
/// rung 2): `Some(Some(name))` for a named call, `Some(None)` for an
/// unnamed (all-checks) call, `None` when the tool is not
/// `phlow_check`. Arguments that fail to parse record as unnamed —
/// the dispatch itself will surface the parse error as the result.
fn phlow_check_call(name: &Value, function: &Map<String, Value>) -> Option<Option<String>> {
    if name.as_str() != Some("phlow_check") {
        return None;
    }
    let parsed = parse_tool_arguments(function.get("arguments")).unwrap_or(Value::Null);
    Some(
        parsed
            .get("name")
            .and_then(|called| called.as_str())
            .map(str::to_owned),
    )
}

/// Count a failed tool call and record its event in the report.
///
/// `phlow_check` events additionally carry the called check name
/// (`"check_name"`, `null` for an unnamed call) and the per-check
/// `(name, status)` pairs from the result (`"check_results"`, capped
/// at [`CHECK_EVENT_RESULTS_MAX`], no result bodies) — the rung-1
/// measurement could not reconstruct either from the sidecars
/// (D-1075 rung 2 closes cannot-establish #1/#4). Additive fields:
/// existing event consumers read only the keys they know.
fn record_tool_event(
    report: &mut Value,
    state: &mut Map<String, Value>,
    role: &str,
    name: &Value,
    id: &str,
    result: &Value,
    check_call: Option<Option<String>>,
) {
    if result.get("status") != Some(&Value::String("ok".to_owned())) {
        let errors = state
            .get("tool_errors")
            .and_then(|count| count.as_u64())
            .unwrap_or(0);
        state.insert("tool_errors".to_owned(), Value::Number((errors + 1).into()));
    }
    let mut event = Map::new();
    event.insert("role".to_owned(), Value::String(role.to_owned()));
    event.insert("tool".to_owned(), name.clone());
    event.insert("tool_call_id".to_owned(), Value::String(id.to_owned()));
    event.insert(
        "status".to_owned(),
        result
            .get("status")
            .cloned()
            .unwrap_or(Value::String("unverified".to_owned())),
    );
    if let Some(error) = result.get("error") {
        event.insert("error".to_owned(), error.clone());
    }
    if let Some(called) = check_call {
        event.insert(
            "check_name".to_owned(),
            called.map_or(Value::Null, Value::String),
        );
        let pairs = result
            .get("checks")
            .and_then(|checks| checks.as_array())
            .map(|checks| {
                checks
                    .iter()
                    .take(CHECK_EVENT_RESULTS_MAX)
                    .map(|check| {
                        serde_json::json!({
                            "name": check.get("name").cloned().unwrap_or(Value::Null),
                            "status": check.get("status").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        event.insert("check_results".to_owned(), Value::Array(pairs));
    }
    report_mut::push(report, "events", Value::Object(event));
}

/// Encode a tool result, replacing oversized payloads with a bounded
/// preview so one tool cannot blow the model's context budget.
///
/// The preview is a prefix of the encoding, and re-encoding it escapes
/// again (`\` and `"` double), so a raw-char preview budget can overshoot
/// the cap. Sizing is therefore done on the re-encoded length in at most
/// two encodes: string escaping is per char and every char encodes to at
/// least one char, so dropping the first attempt's `excess` trailing
/// preview chars removes at least `excess` encoded chars and the second
/// attempt fits by construction.
fn truncate_tool_result(result: &Value) -> String {
    let encoded = must_dumps(result);
    if encoded.chars().count() <= TOOL_RESULT_CHARS_MAX {
        return encoded;
    }
    let first = encode_truncated(&encoded, TOOL_RESULT_PREVIEW_CHARS);
    let excess = first.chars().count().saturating_sub(TOOL_RESULT_CHARS_MAX);
    if excess == 0 {
        return first;
    }
    // Saturating: an empty preview leaves only the fixed ~55-char wrapper.
    let second = encode_truncated(&encoded, TOOL_RESULT_PREVIEW_CHARS.saturating_sub(excess));
    assert!(
        second.chars().count() <= TOOL_RESULT_CHARS_MAX,
        "truncated tool result still exceeds the cap"
    );
    second
}

/// Encode the `{status, truncated, preview}` replacement whose preview is
/// the first `preview_chars` chars of `encoded`.
fn encode_truncated(encoded: &str, preview_chars: usize) -> String {
    let preview: String = encoded.chars().take(preview_chars).collect();
    let mut truncated = Map::new();
    truncated.insert("status".to_owned(), Value::String("unverified".to_owned()));
    truncated.insert("truncated".to_owned(), Value::Bool(true));
    truncated.insert("preview".to_owned(), Value::String(preview));
    must_dumps(&Value::Object(truncated))
}

/// Extract the validated `path` argument (schemas guarantee a string).
fn tool_path(args: &Value) -> Result<String, RuntimeError> {
    args.get("path")
        .and_then(|path| path.as_str())
        .map(str::to_owned)
        .ok_or_else(|| RuntimeError::Invalid("Tool arguments must be an object".to_owned()))
}

/// Parse the `arguments` field of a normalized tool call.
///
/// A string is decoded as JSON (mirroring `json.loads`); anything else must
/// already be a JSON value. Failures carry the exact Python message.
fn parse_tool_arguments(arguments: Option<&Value>) -> Result<Value, String> {
    match arguments {
        None => Ok(Value::Object(Map::new())),
        Some(Value::String(text)) => {
            serde_json::from_str(text).map_err(|error| format!("Invalid tool arguments: {error}"))
        }
        Some(other) => Ok(other.clone()),
    }
}

/// Python-compatible `json.dumps(ensure_ascii=True)`; infallible for the
/// finite values the runtime handles.
fn must_dumps(value: &Value) -> String {
    phlow_mcp::dumps(value).expect("runtime values are finite JSON")
}

/// Number of role states already recorded in the report.
fn roles_len(report: &Value) -> usize {
    report
        .get("roles")
        .and_then(|roles| roles.as_array())
        .map(Vec::len)
        .unwrap_or(0)
}

/// Record a `"error"` role state and return it from the report.
fn role_error(
    report: &mut Value,
    mut state: Map<String, Value>,
    roles_len: usize,
    error: String,
) -> Value {
    state.insert("status".to_owned(), Value::String("error".to_owned()));
    state.insert("error".to_owned(), Value::String(error));
    report_mut::push(report, "roles", Value::Object(state));
    report["roles"][roles_len].clone()
}

/// Push a finished role state and return the recorded entry.
fn finish_role(report: &mut Value, state: Map<String, Value>, roles_len: usize) -> Value {
    report_mut::push(report, "roles", Value::Object(state));
    report["roles"][roles_len].clone()
}

/// Mark a role state `"unverified"` with the terminal reason.
fn role_terminal(state: &mut Map<String, Value>, error: &str) {
    state.insert("status".to_owned(), Value::String("unverified".to_owned()));
    state.insert("error".to_owned(), Value::String(error.to_owned()));
}

/// The assistant message for one turn, carrying normalized tool calls when
/// the model requested any.
fn assistant_message(content: &str, normalized: &[Value]) -> Value {
    let mut assistant = Map::new();
    assistant.insert("role".to_owned(), Value::String("assistant".to_owned()));
    assistant.insert("content".to_owned(), Value::String(content.to_owned()));
    if !normalized.is_empty() {
        assistant.insert("tool_calls".to_owned(), Value::Array(normalized.to_vec()));
    }
    Value::Object(assistant)
}

/// Finish a text-only turn: truncated summary, plus the reviewer verdict
/// when the reviewer speaks.
fn finish_text_turn(role: &str, content: &str, state: &mut Map<String, Value>) {
    let summary: String = content.chars().take(SUMMARY_CHARS_MAX).collect();
    state.insert("status".to_owned(), Value::String("ok".to_owned()));
    state.insert("summary".to_owned(), Value::String(summary));
    if role == "reviewer" {
        state.extend(reviewer_verdict_normalized(content));
    }
}

/// The per-role loop budgets, read once from the agent config.
struct RoleBudgets {
    max_iterations: usize,
    max_context_chars: usize,
    max_tool_calls: u64,
    /// D-1062 watchdog threshold in tool calls per role run; see
    /// [`WATCHDOG_TOOL_CALLS`] for the evidence behind the default. Kept
    /// in this family so a future agent-config schema for it lands here,
    /// beside the budgets it interacts with, not in a parallel store.
    watchdog_tool_calls: u64,
}

impl RoleBudgets {
    fn from_config(agent: &phlow_config::AgentConfig) -> Self {
        Self {
            max_iterations: agent.max_iterations() as usize,
            max_context_chars: agent.max_context_chars() as usize,
            max_tool_calls: u64::from(agent.max_tool_calls()),
            watchdog_tool_calls: WATCHDOG_TOOL_CALLS,
        }
    }
}

impl<L: LlmTransport, E: EditorTransport> Runtime<L, E> {
    /// The validated editor context, mirroring `_editor_context`.
    ///
    /// Fails closed: the workspace must be fresh, the bridge must report
    /// `"ok"` with a string workspace that resolves to the workspace root,
    /// and the freshness API must be v1.
    fn editor_context(&mut self) -> Result<Value, RuntimeError> {
        assert!(self.editor_configured, "editor context requires a socket");
        self.workspace
            .assert_current()
            .map_err(|error| RuntimeError::EditorContext(error.to_string()))?;
        let context = self
            .editor
            .call("editor_context", &Value::Object(Map::new()));
        let workspace = context
            .get("workspace")
            .and_then(|workspace| workspace.as_str());
        let ok =
            context.get("status") == Some(&Value::String("ok".to_owned())) && workspace.is_some();
        if !ok {
            let detail = context
                .get("error")
                .and_then(|error| error.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| phlow_mcp::dumps(&context).unwrap_or_else(|_| "{}".to_owned()));
            return Err(RuntimeError::EditorContext(format!(
                "Editor context unavailable: {detail}"
            )));
        }
        let resolved =
            std::fs::canonicalize(workspace.expect("workspace is a string")).map_err(|_| {
                RuntimeError::EditorContext(
                    "Rose/Phlow workspace mismatch; refusing reverse tools and edits".to_owned(),
                )
            })?;
        if resolved != self.workspace.root() {
            return Err(RuntimeError::EditorContext(
                "Rose/Phlow workspace mismatch; refusing reverse tools and edits".to_owned(),
            ));
        }
        let snapshot_v1 = context.get("workspace_snapshot_version")
            == Some(&Value::Number(1.into()))
            && matches!(
                context.get("workspace_snapshot"),
                Some(Value::Object(_)) | Some(Value::Array(_))
            )
            && matches!(
                context.get("dirty_buffers"),
                Some(Value::Object(_)) | Some(Value::Array(_))
            );
        if !snapshot_v1 {
            return Err(RuntimeError::EditorContext(
                "Editor workspace freshness API v1 is unavailable; update Rose".to_owned(),
            ));
        }
        Ok(context)
    }

    /// SHA-256 fingerprint of every changed file, mirroring `_fingerprint`.
    /// Unreadable files fingerprint as `null`.
    fn fingerprint(&self) -> Map<String, Value> {
        let mut result = Map::new();
        for path in self.changed_files_sorted() {
            let digest = match self.workspace.read(&path) {
                Ok(read) => {
                    let mut hasher = Sha256::new();
                    hasher.update(read.content.as_bytes());
                    Value::String(hex_encode(&hasher.finalize()))
                }
                Err(_) => Value::Null,
            };
            result.insert(path, digest);
        }
        result
    }

    /// Run the named checks (or all) with the editor freshness gates,
    /// mirroring `_run_checks`. `actor` names the entry point that asked,
    /// recorded on every check report for spawn audit.
    fn run_checks(&mut self, name: Option<&str>, actor: &'static str) -> Value {
        self.checked_editor_snapshot = None;
        let mut before: Option<Value> = None;
        if self.editor_configured {
            match self.editor_context() {
                Ok(context) => {
                    if is_truthy(context.get("modified")) || is_truthy(context.get("dirty_buffers"))
                    {
                        return gate_report(
                            "stale",
                            false,
                            "Unsaved editor buffers would not be checked; save manually".to_owned(),
                            "rose.editor_context",
                        );
                    }
                    before = Some(context);
                }
                Err(error) => {
                    return gate_report(
                        "unverified",
                        false,
                        error.to_string(),
                        "rose.editor_context",
                    );
                }
            }
        }
        let runner = CheckRunner::with_pins(
            &self.workspace,
            self.config.checks().clone(),
            self.check_pins.clone(),
        );
        let mut run_all = runner.run_all(name);
        for check in &mut run_all.checks {
            check.actor = actor;
        }
        let mut result = run_all_report_to_value(&run_all);
        insert_check_audit(&mut result, &run_all);
        if self.editor_configured {
            let before = before.expect("editor context was fetched above");
            match self.editor_context() {
                Ok(after) => {
                    if is_truthy(after.get("modified"))
                        || is_truthy(after.get("dirty_buffers"))
                        || after.get("workspace_snapshot") != before.get("workspace_snapshot")
                    {
                        let object = result.as_object_mut().expect("check report is an object");
                        object.insert("status".to_owned(), Value::String("stale".to_owned()));
                        object.insert("verified".to_owned(), Value::Bool(false));
                        object.insert(
                            "reason".to_owned(),
                            Value::String("Editor changed while running checks".to_owned()),
                        );
                    }
                    self.checked_editor_snapshot = after.get("workspace_snapshot").cloned();
                }
                Err(error) => {
                    let object = result.as_object_mut().expect("check report is an object");
                    object.insert("status".to_owned(), Value::String("stale".to_owned()));
                    object.insert("verified".to_owned(), Value::Bool(false));
                    object.insert("reason".to_owned(), Value::String(error.to_string()));
                }
            }
        }
        result
    }

    /// Host verification: checks plus static-analysis coverage, mirroring
    /// `_verification`. Evidence is host-computed; reviewer approval never
    /// substitutes for it.
    fn verification(&mut self) -> Result<Value, RuntimeError> {
        let mut verification = self.run_checks(None, "runtime.verification");
        let checked_editor = self.checked_editor_snapshot.clone();
        let available: Vec<String> = self
            .editor
            .schemas()
            .iter()
            .filter_map(|schema| schema["function"]["name"].as_str().map(str::to_owned))
            .collect();
        let checks = verification
            .get("checks")
            .and_then(|checks| checks.as_array())
            .cloned()
            .unwrap_or_default();
        let mut coverage = Vec::new();
        for path in self.changed_files_sorted() {
            let extension = path_extension(&path);
            if NON_CODE_EXTENSIONS.contains(&extension.as_str()) {
                continue;
            }
            coverage.push(self.coverage(&path, &extension, &checks, &available));
        }
        apply_coverage_gate(&mut verification, &coverage, self.workspace.revision());
        if self.editor_configured
            && let Some(checked) = checked_editor
        {
            let current = self.editor_context()?;
            if is_truthy(current.get("dirty_buffers"))
                || !same_observed_snapshot(Some(&checked), current.get("workspace_snapshot"))
            {
                mark_stale(
                    &mut verification,
                    "Editor inputs changed during static verification",
                );
            }
        }
        Ok(verification)
    }

    /// Static-analysis evidence for one changed source file, mirroring
    /// `_coverage`.
    fn coverage(
        &mut self,
        path: &str,
        extension: &str,
        checks: &[Value],
        available: &[String],
    ) -> Value {
        assert!(
            !NON_CODE_EXTENSIONS.contains(&extension),
            "coverage is only computed for code"
        );
        let language = language_for_extension(extension);
        let evidence = check_evidence(checks, language, extension);
        let editor_evidence = self.editor_evidence(path, available);
        let lint_result = &editor_evidence[0];
        let diagnostic_result = &editor_evidence[1];
        let mut ok = !evidence.is_empty()
            || (lint_result.get("status") == Some(&Value::String("ok".to_owned()))
                && lint_result.get("verified") == Some(&Value::Bool(true)));
        if diagnostic_result
            .get("status")
            .and_then(|status| status.as_str())
            .is_some_and(|status| FAILURE_STATUSES.contains(&status))
        {
            ok = false;
        }
        if crate::prompt::has_error_diagnostics(&editor_evidence) {
            ok = false;
        }
        let mut out = Map::new();
        out.insert("path".to_owned(), Value::String(path.to_owned()));
        out.insert("language".to_owned(), Value::String(language.to_owned()));
        out.insert(
            "status".to_owned(),
            Value::String(if ok { "ok" } else { "unverified" }.to_owned()),
        );
        out.insert(
            "source".to_owned(),
            Value::String(
                if evidence.is_empty() {
                    "rose.editor"
                } else {
                    "flow.check"
                }
                .to_owned(),
            ),
        );
        out.insert(
            "checks".to_owned(),
            Value::Array(evidence.into_iter().map(Value::String).collect()),
        );
        out.insert("evidence".to_owned(), Value::Array(editor_evidence));
        out.insert(
            "scope".to_owned(),
            Value::String(
                "Configured static checks/native linters only; cached diagnostics and missing LSP are not proof"
                    .to_owned(),
            ),
        );
        Value::Object(out)
    }

    /// Gather `editor_lint`/`editor_diagnostics` evidence for one path,
    /// marking unavailable tools explicitly.
    fn editor_evidence(&mut self, path: &str, available: &[String]) -> Vec<Value> {
        let mut editor_evidence = Vec::new();
        for tool in ["editor_lint", "editor_diagnostics"] {
            let mut item = Map::new();
            item.insert("tool".to_owned(), Value::String(tool.to_owned()));
            if available.iter().any(|name| name == tool) {
                let result = self.call_tool(tool, &serde_json::json!({"path": path}), "coder");
                if let Some(fields) = result.as_object() {
                    for (key, value) in fields {
                        item.insert(key.clone(), value.clone());
                    }
                }
            } else {
                item.insert("status".to_owned(), Value::String("unavailable".to_owned()));
            }
            editor_evidence.push(Value::Object(item));
        }
        editor_evidence
    }

    /// One coder → host verification → reviewer pass, mirroring `_cycle`.
    ///
    /// Verification evidence is only valid if nothing changed while the
    /// reviewer ran: the fingerprint and the editor snapshot are rechecked
    /// after review, and any drift marks verification `"stale"` — in the
    /// returned value and in every report copy (Python mutates one dict;
    /// Rust clones, so all copies are synced).
    fn cycle(
        &mut self,
        task: &str,
        context: &Value,
        report: &mut Value,
    ) -> Result<(Value, Value, Value), RuntimeError> {
        assert!(context.get("plan").is_some(), "cycle context needs a plan");
        let coder = self.role("coder", task, context, report)?;
        let fingerprint = self.fingerprint();
        let verification = self.verification()?;
        let editor_baseline: Option<Value> = if self.editor_configured {
            Some(
                self.editor_context()?
                    .get("workspace_snapshot")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
        } else {
            None
        };
        self.publish_cycle_report(report, &coder, &verification);
        let reviewer_context = Self::reviewer_context(context, &coder, report, &verification);
        let reviewer = self.role("reviewer", task, &reviewer_context, report)?;
        let verification =
            self.invalidate_after_review(verification, &fingerprint, editor_baseline.as_ref());
        Self::sync_verification(report, &verification);
        Ok((coder, reviewer, verification))
    }

    /// Publish the coder/verification state to the report before the reviewer
    /// runs, mirroring Python's `report.update(...)` in `_cycle`.
    fn publish_cycle_report(&self, report: &mut Value, coder: &Value, verification: &Value) {
        report_mut::push(report, "verification_history", verification.clone());
        report_mut::set(report, "verification", verification.clone());
        report_mut::set(
            report,
            "checks",
            verification
                .get("checks")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        );
        report_mut::set(
            report,
            "changed_files",
            Value::Array(
                self.changed_files_sorted()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        report_mut::set(
            report,
            "summary",
            coder
                .get("summary")
                .cloned()
                .unwrap_or(Value::String(String::new())),
        );
    }

    /// The reviewer's context: plan, implementation, changed files, and the
    /// pre-review verification evidence.
    fn reviewer_context(
        context: &Value,
        coder: &Value,
        report: &Value,
        verification: &Value,
    ) -> Value {
        serde_json::json!({
            "plan": context.get("plan").cloned().unwrap_or(Value::Null),
            "implementation": coder,
            "changed_files": report.get("changed_files").cloned().unwrap_or(Value::Array(Vec::new())),
            "verification": verification,
        })
    }

    /// Re-run the staleness gates after the reviewer: any drift in the
    /// changed-file fingerprint or the editor snapshot marks the
    /// verification `"stale"`.
    fn invalidate_after_review(
        &mut self,
        mut verification: Value,
        fingerprint: &Map<String, Value>,
        editor_baseline: Option<&Value>,
    ) -> Value {
        if self.fingerprint() != *fingerprint {
            mark_stale(
                &mut verification,
                "Changed files were modified during verification/review",
            );
        }
        if self.editor_configured {
            match self.editor_context() {
                Ok(editor_context) => {
                    if is_truthy(editor_context.get("modified"))
                        || is_truthy(editor_context.get("dirty_buffers"))
                        || !same_observed_snapshot(
                            editor_baseline,
                            editor_context.get("workspace_snapshot"),
                        )
                    {
                        mark_stale(
                            &mut verification,
                            "Workspace editor snapshot changed during review",
                        );
                    }
                }
                Err(error) => mark_stale(&mut verification, &error.to_string()),
            }
        }
        verification
    }

    /// Sync the post-review verification into every report copy.
    fn sync_verification(report: &mut Value, verification: &Value) {
        report_mut::set(report, "verification", verification.clone());
        if let Some(history) = report
            .get_mut("verification_history")
            .and_then(|h| h.as_array_mut())
            && let Some(last) = history.last_mut()
        {
            *last = verification.clone();
        }
    }
}

/// Compare an observed editor snapshot pair, mirroring
/// `_same_observed_snapshot`.
///
/// Reads may add observed paths/buffers, but cannot change already-checked
/// inputs. Non-object snapshots are treated as empty (defensive: the
/// validated editor context always carries objects).
fn same_observed_snapshot(before: Option<&Value>, after: Option<&Value>) -> bool {
    let empty = Map::new();
    let before = before.and_then(|value| value.as_object()).unwrap_or(&empty);
    let after = after.and_then(|value| value.as_object()).unwrap_or(&empty);
    for (path, item) in before {
        let current = match after.get(path).and_then(|value| value.as_object()) {
            Some(current) => current,
            None => return false,
        };
        if current.get("disk") != item.get("disk") {
            return false;
        }
        let current_buffers: Vec<&Map<String, Value>> = current
            .get("buffers")
            .and_then(|buffers| buffers.as_array())
            .map(|buffers| {
                buffers
                    .iter()
                    .filter_map(|buffer| buffer.as_object())
                    .collect()
            })
            .unwrap_or_default();
        let before_buffers: Vec<&Map<String, Value>> = item
            .get("buffers")
            .and_then(|buffers| buffers.as_array())
            .map(|buffers| {
                buffers
                    .iter()
                    .filter_map(|buffer| buffer.as_object())
                    .collect()
            })
            .unwrap_or_default();
        for buffer in before_buffers {
            let bufnr = buffer.get("bufnr");
            let unchanged = current_buffers
                .iter()
                .any(|current| current.get("bufnr") == bufnr && *current == buffer);
            if !unchanged {
                return false;
            }
        }
    }
    true
}

impl<L: LlmTransport, E: EditorTransport> Runtime<L, E> {
    /// Run the bounded planner → coder → verification → reviewer loop.
    ///
    /// Mirrors `Runtime.run`: invalid tasks and a busy runtime return an
    /// `"error"` report without raising; every other failure is captured
    /// into the report as `status: "error"`. The `changed_files` ledger and
    /// `last_report` are always refreshed, and the writer lock is always
    /// released.
    pub fn run(&mut self, task: &str) -> Value {
        if task.trim().is_empty()
            || task.chars().count() > self.config.agent().max_task_chars() as usize
        {
            return error_report("Invalid or oversized task");
        }
        let writer = self.writer.clone();
        let _guard = match writer.try_lock() {
            Ok(guard) => guard,
            Err(_) => return error_report("Runtime busy: single writer"),
        };
        // The provenance gate's user-turn producer: the task is
        // the session's genuine user turn, noted before any role
        // runs. A refused declaration (corpus bounds) fails the
        // run closed, like the gate layer itself.
        let noted = self
            .provenance_gate
            .as_mut()
            .map(|gate| gate.note_user_turn(PROVENANCE_GATE_CALLER, None, task));
        if let Some(Err(error)) = noted {
            return error_report(error);
        }
        let mut report = new_report(task);
        self.drain_cues_into(&mut report);
        let run_started = Instant::now();
        match self.run_inner(task, &mut report) {
            Ok(()) => {}
            Err(error) => {
                report_mut::set(&mut report, "status", Value::String("error".to_owned()));
                report_mut::set(&mut report, "error", Value::String(error.to_string()));
            }
        }
        report_mut::set(
            &mut report,
            "changed_files",
            Value::Array(
                self.changed_files_sorted()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        let mut last = Map::new();
        for key in ["status", "verified", "changed_files", "cycles"] {
            last.insert(
                key.to_owned(),
                report.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        self.last_report = Some(Value::Object(last));
        self.record_run_outcome(&mut report, run_started);
        report
    }

    /// Set the feedback-store path for the per-run outcome record
    /// (PH-1). Every later [`Runtime::run`] appends exactly one
    /// outcome row to that store when the run finishes — including
    /// runs that end in `error` — written by this runtime code, never
    /// by the model. Recording failure is surfaced on the report as
    /// `outcome_error`; it never rewrites the run's own verdict.
    pub fn set_outcome_db(&mut self, path: PathBuf) {
        self.outcome_db = Some(path);
    }

    /// The configured outcome-store path, if any.
    pub fn outcome_db(&self) -> Option<&Path> {
        self.outcome_db.as_deref()
    }

    /// Set the cue directory for the PH-K2 live drain. Every later
    /// [`Runtime::run`] first reaps expired cues there and answers
    /// live `run-this` cues addressed to phlow — see
    /// [`crate::cues`]. Embedders that never call this get the
    /// default cue home ([`phlow_checks::cue::phlow_cue_dir`]).
    pub fn set_cue_dir(&mut self, path: PathBuf) {
        self.cue_dir = Some(path);
    }

    /// The configured cue directory, if one was set explicitly.
    pub fn cue_dir(&self) -> Option<&Path> {
        self.cue_dir.as_deref()
    }

    /// Set the lane scope the cue drain enforces (PH-K2).
    pub fn set_cue_scope(&mut self, scope: phlow_checks::cue::LaneScope) {
        self.cue_scope = scope;
    }

    /// Drain this runtime's cue directory into the run report
    /// (PH-K2). No-op when no directory resolves. Consumed cues land
    /// on the report as `cues` (cue id, sender, verdict, answer id),
    /// reaped expiries as `cues_expired`, and a drain failure —
    /// including a malformed cue file, refused by name — as
    /// `cues_error`. A drain failure never fails the run: the fleet
    /// protocol must not be able to take the worker down with it.
    fn drain_cues_into(&mut self, report: &mut Value) {
        let Some(dir) = self
            .cue_dir
            .clone()
            .or_else(phlow_checks::cue::phlow_cue_dir)
        else {
            return;
        };
        match crate::cues::drain_cues(
            &self.workspace,
            self.config.checks(),
            &self.check_pins,
            &dir,
            self.cue_scope,
        ) {
            Ok(drain) => {
                if !drain.expired.is_empty() {
                    report_mut::set(
                        report,
                        "cues_expired",
                        Value::Array(
                            drain
                                .expired
                                .iter()
                                .map(|id| Value::String(id.clone()))
                                .collect(),
                        ),
                    );
                }
                if !drain.consumed.is_empty() {
                    let entries: Vec<Value> = drain
                        .consumed
                        .iter()
                        .map(|cue| {
                            let mut entry = Map::new();
                            entry.insert("cue_id".to_owned(), Value::String(cue.cue_id.clone()));
                            entry.insert("from".to_owned(), Value::String(cue.from.clone()));
                            entry.insert("verdict".to_owned(), Value::String(cue.verdict.clone()));
                            entry.insert(
                                "done_cue_id".to_owned(),
                                Value::String(cue.done_cue_id.clone()),
                            );
                            Value::Object(entry)
                        })
                        .collect();
                    report_mut::set(report, "cues", Value::Array(entries));
                }
            }
            Err(error) => {
                report_mut::set(report, "cues_error", Value::String(error.to_string()));
            }
        }
    }

    /// Append this run's outcome row (PH-1). No-op when no store is
    /// configured. The run id is minted here, by the runtime:
    /// `run-<pid>-<unix-nanos>-<counter>` — unique per process and
    /// across processes without coordination.
    fn record_run_outcome(&mut self, report: &mut Value, started: Instant) {
        static RUN_COUNTER: AtomicU64 = AtomicU64::new(0);
        let Some(db_path) = self.outcome_db.clone() else {
            return;
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let run_id = format!(
            "run-{}-{nanos}-{}",
            std::process::id(),
            RUN_COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        // PH-6: the seat's declared task class keys the record; a
        // seat that declares none records the surface name, exactly
        // as before PH-6.
        let task_class = self
            .config
            .agent()
            .task_class()
            .unwrap_or("phlow_run")
            .to_owned();
        let outcome =
            phlow_self_improve::RunOutcome::from_report(&run_id, &task_class, report, wall_ms);
        match phlow_self_improve::OutcomeStore::open(&db_path)
            .and_then(|store| store.record(&outcome))
        {
            Ok(_) => {
                report_mut::set(report, "outcome_run_id", Value::String(run_id.clone()));
            }
            Err(error) => {
                report_mut::set(report, "outcome_error", Value::String(error.to_string()));
                return;
            }
        }
        // PH-6: the plan-versus-actual divergence rides beside the
        // outcome row, derived from the same report, carrying the
        // outcome row's lane labels. A divergence failure never
        // fails the run; it is named on the report, mirroring
        // outcome_error.
        let divergence = phlow_self_improve::derive_divergence(
            &run_id,
            &task_class,
            report,
            &outcome.origin_lane,
            &outcome.content_label,
        );
        if let Err(error) = phlow_self_improve::DivergenceStore::open(&db_path)
            .and_then(|store| store.record(&divergence))
        {
            report_mut::set(report, "divergence_error", Value::String(error.to_string()));
        }
        // PH-7: the run's lesson capture for bloch rides beside the
        // outcome row too. The main planner→coder→reviewer loop
        // folds no phlowgard trajectory (trajectories exist only in
        // the multi-agent session path, which writes no PH-1 rows),
        // so the capture is taken with no trajectory evidence and
        // lands in the restricted lane by the fail-closed rule —
        // the lane is derived inside the capture from the
        // trajectory, never from the outcome row's own labels. A
        // capture failure never fails the run; it is named on the
        // report, mirroring divergence_error.
        let capture_result = phlow_self_improve::CaptureStore::open(&db_path).and_then(|store| {
            let outcomes = phlow_self_improve::OutcomeStore::open(&db_path)?;
            store.capture(&outcomes, &run_id, None)
        });
        if let Err(error) = capture_result {
            report_mut::set(report, "capture_error", Value::String(error.to_string()));
        }
    }

    /// PH-6 lesson retrieval: the current lesson card for this
    /// seat's task class, rendered as planner context.
    ///
    /// Lessons travel as run context (the user-side message), never
    /// as a prompt edit: the planner's system prompt is
    /// operator-owned and byte-identical with or without a card.
    /// Retrieval fails open — no store, no card, or a store error
    /// all yield the empty context a pre-PH-6 run used, with a store
    /// error named on the report.
    fn planner_context(&self, report: &mut Value) -> Value {
        let Some(db_path) = self.outcome_db.clone() else {
            return Value::Object(Map::new());
        };
        let task_class = self
            .config
            .agent()
            .task_class()
            .unwrap_or("phlow_run")
            .to_owned();
        // This runtime's runs record the fail-closed `nsfw` content
        // label (unclassified), so retrieval is scoped with that
        // label: a run sees exactly the cards its own label admits.
        match phlow_self_improve::LessonStore::open(&db_path)
            .and_then(|store| store.current_card(&task_class, "nsfw"))
        {
            Ok(Some(card)) => {
                report_mut::set(
                    report,
                    "lessons",
                    serde_json::json!({
                        "task_class": card.task_class,
                        "card_version": card.version,
                        "built_over_runs": card.built_over_runs,
                    }),
                );
                serde_json::json!({"lessons": phlow_self_improve::render_card(&card)})
            }
            Ok(None) => Value::Object(Map::new()),
            Err(error) => {
                report_mut::set(report, "lessons_error", Value::String(error.to_string()));
                Value::Object(Map::new())
            }
        }
    }

    /// The fallible body of [`Runtime::run`].
    fn run_inner(&mut self, task: &str, report: &mut Value) -> Result<(), RuntimeError> {
        if self.closed {
            return Err(RuntimeError::Closed);
        }
        self.workspace.assert_current()?;
        self.run_changed.clear();
        self.run_model_override = None;
        self.run_max_cycles = None;
        // Utility pre-gate: with `[pregate]` enabled, a cheap model
        // scores the task before the first dispatch and advises the
        // route (as planned, downgraded, or queued). The gate cannot
        // allow, deny, or widen anything — permission gates are
        // upstream and untouched — and it fails open: any scorer
        // failure dispatches as planned with the failure recorded.
        if self.config.pregate().enabled() {
            let verdict = self.consult_pregate(task);
            report_mut::set(report, "utility_pregate", verdict.record);
            match verdict.route {
                crate::pregate::PreGateRoute::AsPlanned => {}
                crate::pregate::PreGateRoute::Downgraded { model, max_cycles } => {
                    self.run_model_override = model;
                    self.run_max_cycles = max_cycles;
                }
                crate::pregate::PreGateRoute::Queued => {
                    report_mut::set(report, "status", Value::String("queued".to_owned()));
                    report_mut::set(
                        report,
                        "error",
                        Value::String(
                            "Utility pre-gate queued this task: expected utility at or below the configured low threshold"
                                .to_owned(),
                        ),
                    );
                    return Ok(());
                }
            }
        }
        let planner_context = self.planner_context(report);
        let planner = self.role("planner", task, &planner_context, report)?;
        if planner.get("status") != Some(&Value::String("ok".to_owned())) {
            report_mut::set(report, "status", planner["status"].clone());
            report_mut::set(
                report,
                "error",
                planner
                    .get("error")
                    .cloned()
                    .unwrap_or(Value::String("Planning failed".to_owned())),
            );
            return Ok(());
        }
        // Joint-attention gate: with `[attention]` enabled and a gate
        // installed, publish this run's focus and apply the coordination
        // rule before any coder dispatch. Losing a contended target
        // defers the run — two unfamiliar agents never edit the same
        // file in parallel on a shared frame.
        if self.config.attention().enabled()
            && let Some(gate) = &self.attention_gate
        {
            let plan_text = planner["summary"].as_str().unwrap_or("");
            let snapshot =
                crate::attention::snapshot_from_workspace(&self.workspace, task, plan_text);
            match gate.consult(&snapshot) {
                crate::attention::GateVerdict::Proceed { record } => {
                    report_mut::set(report, "attention", record);
                }
                crate::attention::GateVerdict::Defer {
                    holder,
                    reason,
                    record,
                    target,
                } => {
                    report_mut::set(report, "attention", record);
                    report_mut::set(report, "status", Value::String("deferred".to_owned()));
                    report_mut::set(
                        report,
                        "error",
                        Value::String(format!(
                            "Attention gate ({reason}): focus target {target} is held by {holder}"
                        )),
                    );
                    return Ok(());
                }
            }
        }
        let mut context = Map::new();
        context.insert("plan".to_owned(), planner["summary"].clone());
        let max_cycles = match self.run_max_cycles {
            Some(cap) => cap.min(self.config.agent().max_cycles()),
            None => self.config.agent().max_cycles(),
        };
        // Best-of-k: the first cycle's result may already be generated
        // (up to k candidates, winner selected by verification). Later
        // cycles are ordinary single-sample repair cycles.
        let mut best_of_k_first: Option<(Value, Value, Value)> = if self.best_of_k > 1 {
            Some(self.best_of_k_first_cycle(task, &Value::Object(context.clone()), report)?)
        } else {
            None
        };
        for _ in 0..max_cycles {
            report_mut::add(report, "cycles", 1);
            let (coder, reviewer, verification) = match best_of_k_first.take() {
                Some(first) => first,
                None => self.cycle(task, &Value::Object(context.clone()), report)?,
            };
            let approved = reviewer.get("approved") == Some(&Value::Bool(true))
                && reviewer.get("status") == Some(&Value::String("ok".to_owned()))
                && verification.get("verified") == Some(&Value::Bool(true));
            if coder.get("status") == Some(&Value::String("ok".to_owned())) && approved {
                report_mut::set(report, "status", Value::String("ok".to_owned()));
                report_mut::set(report, "verified", Value::Bool(true));
                break;
            }
            let failed = verification.get("status") == Some(&Value::String("failed".to_owned()))
                || reviewer.get("approved") == Some(&Value::Bool(false));
            report_mut::set(
                report,
                "status",
                Value::String(if failed { "failed" } else { "unverified" }.to_owned()),
            );
            if coder.get("status") == Some(&Value::String("error".to_owned()))
                || reviewer.get("status") == Some(&Value::String("error".to_owned()))
            {
                report_mut::set(report, "status", Value::String("error".to_owned()));
                break;
            }
            let mut next = Map::new();
            next.insert("plan".to_owned(), planner["summary"].clone());
            next.insert("previous_implementation".to_owned(), coder);
            next.insert("verification".to_owned(), verification);
            next.insert("review".to_owned(), reviewer);
            next.insert(
                "instruction".to_owned(),
                Value::String(
                    "Repair the concrete failures. Do not change trust/config.".to_owned(),
                ),
            );
            context = next;
        }
        Ok(())
    }

    /// Generate the first cycle up to `best_of_k` times from `context`
    /// and select the winner by verification.
    ///
    /// Every candidate starts from the identical workspace snapshot.
    /// Selection rank, highest first: host verification `verified`,
    /// host verification status `"ok"`, reviewer approval, coder status
    /// `"ok"`; ties keep the earliest candidate. Consensus or voting
    /// among candidates plays no part. Generation stops early at the
    /// first candidate the ordinary cycle-approval rule accepts.
    ///
    /// The winner's changed files are re-applied to the restored
    /// snapshot and the fingerprint is recomputed: a mismatch marks the
    /// winner's verification `"stale"`, exactly as post-review drift
    /// does, so the returned evidence never describes another state.
    fn best_of_k_first_cycle(
        &mut self,
        task: &str,
        context: &Value,
        report: &mut Value,
    ) -> Result<(Value, Value, Value), RuntimeError> {
        if self.editor_configured {
            return Err(RuntimeError::Invalid(
                "best-of-k mode requires a headless workspace (no editor bridge)".to_owned(),
            ));
        }
        let snapshot = self.snapshot_workspace()?;
        let mut candidates: Vec<CandidateOutcome> = Vec::new();
        for index in 0..self.best_of_k {
            self.restore_workspace(&snapshot)?;
            self.run_changed.clear();
            let (coder, reviewer, verification) = self.cycle(task, context, report)?;
            let fingerprint = self.fingerprint();
            let changed = self.capture_changed_files();
            let approved = cycle_approved(&coder, &reviewer, &verification);
            candidates.push(CandidateOutcome {
                index,
                coder,
                reviewer,
                verification,
                changed,
                fingerprint,
            });
            if approved {
                break;
            }
        }
        assert!(
            !candidates.is_empty(),
            "best-of-k generates at least one candidate"
        );
        let mut winner = 0usize;
        for slot in 1..candidates.len() {
            if candidate_rank(&candidates[slot]) > candidate_rank(&candidates[winner]) {
                winner = slot;
            }
        }
        let mut summaries = Vec::new();
        for candidate in &candidates {
            summaries.push(candidate_summary(candidate));
        }
        let outcome = candidates.swap_remove(winner);
        self.restore_workspace(&snapshot)?;
        self.run_changed.clear();
        for (path, bytes) in &outcome.changed {
            match bytes {
                Some(bytes) => {
                    let target = self.workspace.root().join(path);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent).map_err(|error| {
                            RuntimeError::Workspace(format!(
                                "best-of-k reapply mkdir for {path}: {error}"
                            ))
                        })?;
                    }
                    std::fs::write(&target, bytes).map_err(|error| {
                        RuntimeError::Workspace(format!("best-of-k reapply write {path}: {error}"))
                    })?;
                }
                None => {
                    let target = self.workspace.root().join(path);
                    if target.exists() {
                        std::fs::remove_file(&target).map_err(|error| {
                            RuntimeError::Workspace(format!(
                                "best-of-k reapply remove {path}: {error}"
                            ))
                        })?;
                    }
                }
            }
            self.run_changed.insert(path.clone());
        }
        let mut verification = outcome.verification;
        if self.fingerprint() != outcome.fingerprint {
            mark_stale(
                &mut verification,
                "Best-of-k winner reapply diverged from its verified state",
            );
            Self::sync_verification(report, &verification);
        }
        report_mut::set(
            report,
            "best_of_k",
            serde_json::json!({
                "k": self.best_of_k,
                "generated": summaries.len(),
                "selected": outcome.index,
                "candidates": summaries,
            }),
        );
        Ok((outcome.coder, outcome.reviewer, verification))
    }

    /// Capture every regular file under the workspace root, keyed by
    /// `/`-joined relative path. Bounded by the `SNAPSHOT_*_MAX` caps;
    /// symlinks, special files, and `.git` internals are rejected or
    /// skipped so a snapshot can never escape the root.
    fn snapshot_workspace(&self) -> Result<WorkspaceSnapshot, RuntimeError> {
        let mut files = std::collections::BTreeMap::new();
        let mut total_bytes: u64 = 0;
        for (relative, absolute) in self.walk_workspace_files()? {
            let metadata = std::fs::metadata(&absolute).map_err(|error| {
                RuntimeError::Workspace(format!("best-of-k snapshot stat {relative}: {error}"))
            })?;
            if metadata.len() > SNAPSHOT_FILE_BYTES_MAX {
                return Err(RuntimeError::Workspace(format!(
                    "best-of-k snapshot file {relative} exceeds SNAPSHOT_FILE_BYTES_MAX"
                )));
            }
            total_bytes = total_bytes.saturating_add(metadata.len());
            if total_bytes > SNAPSHOT_TOTAL_BYTES_MAX {
                return Err(RuntimeError::Workspace(
                    "best-of-k snapshot exceeds SNAPSHOT_TOTAL_BYTES_MAX".to_owned(),
                ));
            }
            let bytes = std::fs::read(&absolute).map_err(|error| {
                RuntimeError::Workspace(format!("best-of-k snapshot read {relative}: {error}"))
            })?;
            files.insert(relative, bytes);
            if files.len() > SNAPSHOT_FILES_MAX {
                return Err(RuntimeError::Workspace(
                    "best-of-k snapshot exceeds SNAPSHOT_FILES_MAX".to_owned(),
                ));
            }
        }
        Ok(WorkspaceSnapshot { files })
    }

    /// Restore the workspace tree to `snapshot`: files created since are
    /// removed, changed or deleted files are rewritten from the capture.
    fn restore_workspace(&self, snapshot: &WorkspaceSnapshot) -> Result<(), RuntimeError> {
        for (relative, _absolute) in self.walk_workspace_files()? {
            if !snapshot.files.contains_key(&relative) {
                std::fs::remove_file(self.workspace.root().join(&relative)).map_err(|error| {
                    RuntimeError::Workspace(format!("best-of-k restore remove {relative}: {error}"))
                })?;
            }
        }
        for (relative, bytes) in &snapshot.files {
            let target = self.workspace.root().join(relative);
            let current = std::fs::read(&target).ok();
            if current.as_deref() != Some(bytes.as_slice()) {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        RuntimeError::Workspace(format!(
                            "best-of-k restore mkdir for {relative}: {error}"
                        ))
                    })?;
                }
                std::fs::write(&target, bytes).map_err(|error| {
                    RuntimeError::Workspace(format!("best-of-k restore write {relative}: {error}"))
                })?;
            }
        }
        Ok(())
    }

    /// List regular files under the workspace root as
    /// `(relative, absolute)` pairs, sorted by relative path. `.git`
    /// directories are not entered; symlinks and non-regular files are
    /// a typed error, never silently followed.
    fn walk_workspace_files(&self) -> Result<Vec<(String, PathBuf)>, RuntimeError> {
        let root = self.workspace.root().to_path_buf();
        let mut found = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|error| {
                RuntimeError::Workspace(format!("best-of-k walk {}: {error}", dir.display()))
            })?;
            for entry in entries {
                let entry = entry.map_err(|error| {
                    RuntimeError::Workspace(format!("best-of-k walk entry: {error}"))
                })?;
                let path = entry.path();
                let file_type = entry.file_type().map_err(|error| {
                    RuntimeError::Workspace(format!("best-of-k walk type: {error}"))
                })?;
                if file_type.is_dir() {
                    if entry.file_name() != ".git" {
                        stack.push(path);
                    }
                } else if file_type.is_file() {
                    let relative = path
                        .strip_prefix(&root)
                        .expect("walk stays under the root")
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    found.push((relative, path));
                } else {
                    return Err(RuntimeError::Workspace(format!(
                        "best-of-k walk: non-regular file {}",
                        path.display()
                    )));
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Runtime status snapshot. Never contacts the model, mirroring
    /// `Runtime.status`.
    pub fn status(&mut self) -> Value {
        let state = match self.workspace.assert_current() {
            Ok(()) => {
                if self.closed {
                    "unavailable"
                } else {
                    "ok"
                }
            }
            Err(_) => "stale",
        };
        let editor = self.editor_status();
        let mut status = Map::new();
        status.insert("status".to_owned(), Value::String(state.to_owned()));
        status.insert(
            "workspace".to_owned(),
            Value::String(self.workspace.root().display().to_string()),
        );
        status.insert("trusted".to_owned(), Value::Bool(self.config.trusted()));
        status.insert("backend".to_owned(), Value::Object(self.backend_status()));
        status.insert("models".to_owned(), Value::Object(self.models_status()));
        status.insert("checks".to_owned(), Value::Array(self.checks_status()));
        status.insert("editor".to_owned(), editor);
        status.insert(
            "warnings".to_owned(),
            Value::Array(
                self.config
                    .warnings()
                    .iter()
                    .map(|warning| Value::String(warning.clone()))
                    .collect(),
            ),
        );
        status.insert(
            "capabilities".to_owned(),
            Value::Object(capabilities_status()),
        );
        status.insert("busy".to_owned(), Value::Bool(self.is_busy()));
        status.insert(
            "last_report".to_owned(),
            self.last_report.clone().unwrap_or(Value::Null),
        );
        Value::Object(status)
    }

    /// The editor section of the status report, attaching live context when
    /// the socket is configured.
    fn editor_status(&mut self) -> Value {
        let mut editor = self.editor.status();
        if self.editor_configured {
            match self.editor_context() {
                Ok(context) => {
                    let object = editor.as_object_mut().expect("bridge status is an object");
                    object.insert("attached".to_owned(), Value::Bool(true));
                    object.insert("workspace".to_owned(), context["workspace"].clone());
                    object.insert("context".to_owned(), context);
                }
                Err(error) => {
                    let object = editor.as_object_mut().expect("bridge status is an object");
                    object.insert("status".to_owned(), Value::String("unavailable".to_owned()));
                    object.insert("attached".to_owned(), Value::Bool(false));
                    object.insert("error".to_owned(), Value::String(error.to_string()));
                }
            }
        } else {
            editor["attached"] = Value::Bool(false);
        }
        editor
    }

    /// The backend section: Ollama endpoint with unverified connectivity
    /// (status never contacts the model).
    fn backend_status(&self) -> Map<String, Value> {
        let mut backend = Map::new();
        backend.insert("type".to_owned(), Value::String("ollama".to_owned()));
        backend.insert(
            "base_url".to_owned(),
            Value::String(self.config.ollama().base_url().to_owned()),
        );
        backend.insert(
            "connectivity".to_owned(),
            Value::String("unverified".to_owned()),
        );
        backend.insert(
            "note".to_owned(),
            Value::String("status does not contact the model".to_owned()),
        );
        backend
    }

    /// The per-role model names.
    fn models_status(&self) -> Map<String, Value> {
        let mut models = Map::new();
        for (role, model_role) in [
            ("planner", ModelRole::Planner),
            ("coder", ModelRole::Coder),
            ("reviewer", ModelRole::Reviewer),
        ] {
            models.insert(
                role.to_owned(),
                Value::String(self.config.model_for(model_role).to_owned()),
            );
        }
        models
    }

    /// The configured checks with their name/required/kind/filetypes.
    fn checks_status(&self) -> Vec<Value> {
        self.config
            .checks()
            .iter()
            .map(|(name, check)| {
                let mut item = Map::new();
                item.insert("name".to_owned(), Value::String(name.clone()));
                item.insert("required".to_owned(), Value::Bool(check.required()));
                item.insert(
                    "kind".to_owned(),
                    Value::String(check.kind().as_str().to_owned()),
                );
                item.insert(
                    "filetypes".to_owned(),
                    Value::Array(
                        check
                            .filetypes()
                            .iter()
                            .map(|filetype| Value::String(filetype.clone()))
                            .collect(),
                    ),
                );
                Value::Object(item)
            })
            .collect()
    }

    /// Switch the model for all roles, mirroring Python's `/model` command:
    /// `ollama.model` is replaced and every per-role override is reset to
    /// defaults, so later turns resolve through [`FlowConfig::model_for`].
    /// The name must be non-empty; the TUI rejects empty names first.
    pub fn select_model(&mut self, model: &str) -> Result<(), RuntimeError> {
        self.config
            .select_model(model.to_owned())
            .map_err(|error| RuntimeError::Invalid(error.to_string()))
    }

    /// Replace the reverse editor request timeout (`--editor-timeout`).
    /// Out-of-range values are rejected; the previous timeout is kept.
    pub fn set_editor_timeout(&mut self, timeout: Duration) -> Result<(), RuntimeError> {
        self.editor
            .set_timeout(timeout)
            .map_err(|error| RuntimeError::Editor(error.to_string()))
    }

    /// Installed model names from the Ollama backend (`GET /api/tags`),
    /// mirroring `OllamaClient.list_models` for the TUI's `/models` panel.
    /// Any backend failure — refused, reset, timeout, bad shape — is an
    /// error; the caller decides whether to degrade.
    pub fn list_models(&mut self) -> Result<Vec<String>, RuntimeError> {
        let backend = self.backend.as_mut().ok_or(RuntimeError::Closed)?;
        backend
            .list_models()
            .map_err(|error| RuntimeError::Backend(error.to_string()))
    }

    /// The host limits the Mandate judges against, derived from the
    /// live config, workspace, and tool schemas — the same state a run
    /// would meet, snapshotted at call time.
    fn host_limits(&self) -> crate::intake::HostLimits {
        let agent = self.config.agent();
        let mut tool_universe: BTreeSet<String> = crate::tools::file_schemas()
            .iter()
            .filter_map(|schema| schema["function"]["name"].as_str().map(str::to_owned))
            .collect();
        for name in phlow_editor::contract::EDITOR_TOOLS {
            tool_universe.insert(name.to_owned());
        }
        let write_tools: BTreeSet<String> =
            ["editor_check", "editor_lint", "file_write", "phlow_check"]
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
        let workspace_root = std::fs::canonicalize(self.workspace.root())
            .unwrap_or_else(|_| crate::intake::normalize_lexical(self.workspace.root()));
        crate::intake::HostLimits {
            bounds_ceiling: crate::intake::TaskBounds {
                max_iterations: agent.max_iterations(),
                max_cycles: agent.max_cycles(),
                max_tool_calls: agent.max_tool_calls(),
                max_context_chars: agent.max_context_chars(),
            },
            max_task_chars: agent.max_task_chars(),
            workspace_root,
            tool_universe,
            write_tools,
            configured_checks: self.config.checks().keys().cloned().collect(),
            trusted: self.config.trusted(),
        }
    }

    /// The most recent intake approval held by this runtime, if any.
    pub fn last_approval(&self) -> Option<&crate::intake::Approval> {
        self.intake_approval.as_ref()
    }

    /// The most recent intake admission held by this runtime, if any.
    pub fn last_admission(&self) -> Option<&crate::intake::Admission> {
        self.intake_admission.as_ref()
    }

    /// Run task intake for `spec`: the Mandate first, then — only on
    /// approval — one tool-less Eval call and admission. See
    /// [`crate::intake`] for the layer contract.
    ///
    /// The report's `status` is one of `"admitted"`, `"rejected"`,
    /// `"refused"` (the Eval tried to widen the approved bounds), or
    /// `"eval_failed"` (the assessment call or its reply failed; the
    /// Mandate approval is still stored). A rejected task never reaches
    /// the model: no Eval call is made. On admission, the approval and
    /// admission are stored for [`Runtime::resume_task`].
    pub fn intake_task(&mut self, spec: &crate::intake::TaskSpec) -> Value {
        if self.closed {
            return error_report("Runtime closed");
        }
        let writer = self.writer.clone();
        let _guard = match writer.try_lock() {
            Ok(guard) => guard,
            Err(_) => return error_report("Runtime busy: single writer"),
        };
        let limits = self.host_limits();
        let approval = match crate::intake::evaluate_mandate(spec, &limits) {
            crate::intake::MandateVerdict::Approved(approval) => approval,
            rejected => {
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("rejected".to_owned()));
                report.insert("verified".to_owned(), Value::Bool(false));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert("mandate".to_owned(), rejected.to_value());
                return Value::Object(report);
            }
        };
        self.intake_approval = Some(approval.clone());
        self.run_eval(spec, approval)
    }

    /// The Eval half of [`Runtime::intake_task`]: one bounded,
    /// tool-less model call (the planner's model), parse, admit.
    fn run_eval(
        &mut self,
        spec: &crate::intake::TaskSpec,
        approval: crate::intake::Approval,
    ) -> Value {
        let configured = self.config.model_for(ModelRole::Planner).to_owned();
        let (model, _) = self.effective_model(ModelRole::Planner, &configured);
        let messages = vec![
            serde_json::json!({"role": "system", "content": crate::intake::EVAL_SYSTEM_PROMPT}),
            serde_json::json!({"role": "user", "content": crate::intake::eval_prompt(spec, &approval)}),
        ];
        let (content, _calls) = match self.chat(&messages, &[], &model) {
            Ok(pair) => pair,
            Err(error) => return self.eval_failed_report(spec, &approval, &error.to_string()),
        };
        let eval = match crate::intake::parse_eval_report(&content) {
            Ok(eval) => eval,
            Err(error) => return self.eval_failed_report(spec, &approval, &error.to_string()),
        };
        match crate::intake::admit(approval, eval) {
            Ok(admission) => {
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("admitted".to_owned()));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert("admission".to_owned(), admission.to_value());
                self.intake_admission = Some(admission);
                Value::Object(report)
            }
            Err(error) => {
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("refused".to_owned()));
                report.insert("verified".to_owned(), Value::Bool(false));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert("error".to_owned(), Value::String(error.to_string()));
                Value::Object(report)
            }
        }
    }

    /// The `"eval_failed"` intake report: the Mandate approved, the
    /// Eval layer could not produce an admissible report.
    fn eval_failed_report(
        &self,
        spec: &crate::intake::TaskSpec,
        approval: &crate::intake::Approval,
        detail: &str,
    ) -> Value {
        let mut report = Map::new();
        report.insert("status".to_owned(), Value::String("eval_failed".to_owned()));
        report.insert("verified".to_owned(), Value::Bool(false));
        report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
        report.insert(
            "spec_fingerprint".to_owned(),
            Value::String(approval.spec_fingerprint.clone()),
        );
        report.insert("error".to_owned(), Value::String(detail.to_owned()));
        Value::Object(report)
    }

    /// Revalidate the stored approval for a resume of `spec`. With no
    /// stored approval the resume halts — there is nothing to carry.
    pub fn resume_task(&mut self, spec: &crate::intake::TaskSpec) -> Value {
        match self.intake_approval.clone() {
            Some(approval) => self.resume_with(&approval, spec),
            None => {
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("halted".to_owned()));
                report.insert("verified".to_owned(), Value::Bool(false));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert(
                    "error".to_owned(),
                    Value::String("no stored approval to revalidate".to_owned()),
                );
                Value::Object(report)
            }
        }
    }

    /// Revalidate a caller-held approval record against this runtime's
    /// current limits and tree state — the cross-session resume path,
    /// where an earlier process persisted the record. On success the
    /// fresh approval replaces the stored one and the report's
    /// `limits_changed` says whether the host state moved since the
    /// original approval. On any failure the resume halts: the stored
    /// approval is left untouched and the report carries the failure.
    pub fn resume_with(
        &mut self,
        approval: &crate::intake::Approval,
        spec: &crate::intake::TaskSpec,
    ) -> Value {
        if self.closed {
            return error_report("Runtime closed");
        }
        let limits = self.host_limits();
        match crate::intake::revalidate(approval, spec, &limits) {
            Ok(fresh) => {
                let limits_changed = fresh.limits_fingerprint != approval.limits_fingerprint;
                if let Some(admission) = &mut self.intake_admission
                    && admission.approval.spec_fingerprint == fresh.spec_fingerprint
                {
                    admission.approval = fresh.clone();
                }
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("resumed".to_owned()));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert("limits_changed".to_owned(), Value::Bool(limits_changed));
                report.insert(
                    "spec_fingerprint".to_owned(),
                    Value::String(fresh.spec_fingerprint.clone()),
                );
                report.insert(
                    "limits_fingerprint".to_owned(),
                    Value::String(fresh.limits_fingerprint.clone()),
                );
                self.intake_approval = Some(fresh);
                Value::Object(report)
            }
            Err(failure) => {
                let mut report = Map::new();
                report.insert("status".to_owned(), Value::String("halted".to_owned()));
                report.insert("verified".to_owned(), Value::Bool(false));
                report.insert("task_id".to_owned(), Value::String(spec.id.clone()));
                report.insert("revalidation".to_owned(), failure.to_value());
                Value::Object(report)
            }
        }
    }

    /// Run the named checks (or all), mirroring `Runtime.check`.
    pub fn check(&mut self, name: Option<&str>) -> Value {
        let writer = self.writer.clone();
        let _guard = match writer.try_lock() {
            Ok(guard) => guard,
            Err(_) => return error_report("Runtime busy"),
        };
        if self.closed {
            return error_report("Runtime closed");
        }
        self.run_checks(name, "runtime.check")
    }

    /// Release the editor bridge and the model backend. Idempotent.
    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            self.editor.close();
            if let Some(backend) = self.backend.take() {
                backend.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn static_check(name: &str, filetypes: &[&str]) -> Value {
        serde_json::json!({
            "name": name,
            "required": true,
            "status": "ok",
            "kind": "diagnostics",
            "filetypes": filetypes,
        })
    }

    #[test]
    fn evidence_accepts_language_dotted_and_undotted_spellings() {
        // Validation: every natural spelling of a filetype covers the
        // path — the language name, the dotted extension, the undotted
        // extension, and the wildcard.
        for filetypes in [["rust"], [".rs"], ["rs"], ["*"]] {
            let checks = vec![static_check("diag", &filetypes)];
            assert_eq!(
                check_evidence(&checks, "rust", ".rs"),
                vec!["diag".to_owned()],
                "filetypes {filetypes:?} must cover a .rs path"
            );
        }
        // The rung-3 corpus seat's exact shape: undotted extensions
        // for two languages in one check.
        let checks = vec![static_check("theodolite_zero", &["rs", "toml"])];
        assert_eq!(
            check_evidence(&checks, "rust", ".rs"),
            vec!["theodolite_zero".to_owned()]
        );
    }

    #[test]
    fn evidence_rejects_non_covering_or_unqualified_checks() {
        // Adversarial: a filetype for another language covers nothing.
        let checks = vec![static_check("diag", &["python"])];
        assert!(check_evidence(&checks, "rust", ".rs").is_empty());
        // A check that is not required is not evidence.
        let mut check = static_check("diag", &["rs"]);
        check["required"] = Value::Bool(false);
        assert!(check_evidence(&[check], "rust", ".rs").is_empty());
        // A check that did not pass is not evidence.
        let mut check = static_check("diag", &["rs"]);
        check["status"] = Value::String("failed".to_owned());
        assert!(check_evidence(&[check], "rust", ".rs").is_empty());
        // A passing required check of a non-static kind is not
        // evidence: the gate is about static analysis specifically.
        let mut check = static_check("diag", &["rs"]);
        check["kind"] = Value::String("test".to_owned());
        assert!(check_evidence(&[check], "rust", ".rs").is_empty());
        // A check with no filetypes array covers nothing.
        let mut check = static_check("diag", &["rs"]);
        check
            .as_object_mut()
            .expect("check object")
            .remove("filetypes");
        assert!(check_evidence(&[check], "rust", ".rs").is_empty());
    }

    /// The pre-fix truncated encoding: a fixed 38,000-char preview. The
    /// fix must reproduce it byte-for-byte whenever it already fit.
    fn legacy_truncated(encoded: &str) -> String {
        let preview: String = encoded.chars().take(TOOL_RESULT_PREVIEW_CHARS).collect();
        must_dumps(&serde_json::json!({
            "status": "unverified",
            "truncated": true,
            "preview": preview,
        }))
    }

    /// Truncate `value` and assert the contract: within the cap, the
    /// `{status, truncated, preview}` shape, and a preview that is a
    /// prefix of the full encoding. Returns the encoded result.
    fn assert_truncated_within_cap(value: &Value) -> String {
        let full = must_dumps(value);
        assert!(
            full.chars().count() > TOOL_RESULT_CHARS_MAX,
            "fixture must be over the cap"
        );
        let encoded = truncate_tool_result(value);
        assert!(encoded.chars().count() <= TOOL_RESULT_CHARS_MAX);
        let decoded: Value = serde_json::from_str(&encoded).expect("truncated result is JSON");
        let object = decoded.as_object().expect("truncated result is an object");
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(keys, ["status", "truncated", "preview"]);
        assert_eq!(object["status"], Value::String("unverified".to_owned()));
        assert_eq!(object["truncated"], Value::Bool(true));
        let preview = object["preview"].as_str().expect("preview is a string");
        assert!(!preview.is_empty(), "preview must carry content");
        assert!(
            full.starts_with(preview),
            "preview must be a prefix of the encoding"
        );
        encoded
    }

    #[test]
    fn tool_result_under_cap_passes_through_byte_identical() {
        // Validation: an under-cap result is exactly its encoding.
        let value = serde_json::json!({"status": "ok", "text": "caf\u{e9} \"q\" \\ \u{4e00}"});
        assert_eq!(truncate_tool_result(&value), must_dumps(&value));
    }

    #[test]
    fn tool_result_at_the_cap_boundary() {
        // Validation: a string encodes to its chars plus two quotes, so
        // this encodes to exactly the cap and passes through untouched.
        let at_cap = Value::String("a".repeat(TOOL_RESULT_CHARS_MAX - 2));
        assert_eq!(must_dumps(&at_cap).chars().count(), TOOL_RESULT_CHARS_MAX);
        assert_eq!(truncate_tool_result(&at_cap), must_dumps(&at_cap));
        // One more char crosses the cap and truncates.
        let over_cap = Value::String("a".repeat(TOOL_RESULT_CHARS_MAX - 1));
        assert_truncated_within_cap(&over_cap);
    }

    #[test]
    fn tool_result_plain_ascii_over_cap_matches_legacy_bytes() {
        // Validation: escape-free over-cap payloads already fit with the
        // fixed preview; their bytes must not change.
        let value = serde_json::json!({"status": "ok", "text": "abc ".repeat(30_000)});
        let encoded = assert_truncated_within_cap(&value);
        assert_eq!(encoded, legacy_truncated(&must_dumps(&value)));
    }

    #[test]
    fn tool_result_all_cjk_fits_the_cap() {
        // Adversarial: every char encodes to `\uXXXX`, whose backslash
        // re-escapes inside the preview.
        assert_truncated_within_cap(&Value::String("\u{4e00}".repeat(20_000)));
    }

    #[test]
    fn tool_result_quote_and_backslash_dense_fits_the_cap() {
        // Adversarial: maximal re-escape inflation (each encoded char is
        // a `\` or `"`, which re-encodes to two chars).
        assert_truncated_within_cap(&Value::String("\"".repeat(50_000)));
        assert_truncated_within_cap(&Value::String("\\".repeat(50_000)));
        assert_truncated_within_cap(&Value::String("\\\"".repeat(30_000)));
    }

    #[test]
    fn tool_result_mixed_scripts_and_huge_payload_fit_the_cap() {
        // Adversarial: mixed scripts, astral chars (surrogate pairs) and
        // control chars, then the same mix past 1 MB.
        let unit = "a\"\\\u{4e00}\u{3042}\u{416}\u{1f600}\t\n\u{1}\u{7f}";
        assert_truncated_within_cap(&Value::String(unit.repeat(5_000)));
        let huge = Value::String(unit.repeat(120_000));
        assert!(must_dumps(&huge).len() > 1_000_000);
        assert_truncated_within_cap(&huge);
    }

    #[test]
    fn tool_result_diff_shaped_payload_fits_the_cap() {
        // Adversarial: mirrors the 2026-11-16 repro (a ~130 KB diff,
        // quote and escape dense) inside a tool-result object.
        let hunk = concat!(
            "@@ -1,4 +1,4 @@\n",
            "-    let path = \"C:\\\\tmp\\\\out.json\";\n",
            "+    let path = format!(\"{}\\\\{}\", dir, \"out.json\");\n",
            "     assert_eq!(s, \"\\\"quoted\\\"\\t\\n\");\n",
        );
        let diff = hunk.repeat(131_698 / hunk.len() + 1);
        assert!(diff.len() >= 131_698);
        assert_truncated_within_cap(&serde_json::json!({"status": "ok", "diff": diff}));
    }
}
