//! Session tool-catalog pruning: the Tool-Prune layer wired into
//! the runtime's role loop (tranche 2 of the adaptation; the design
//! of record is `crates/tool-prune/DESIGN.md`, §§4–5).
//!
//! Plain words: a role run assembles its tool catalog once
//! ([`crate::runtime::Runtime::schemas`]), and every model turn pays
//! for the whole catalog in the payload. This module prunes that
//! catalog once per role run, from the run's task text plus criteria
//! hints, and hands the turn loop the active slice instead. The seam
//! is exactly the one the design names: between catalog assembly and
//! `phlow_llm::build_chat_payload`, which the loop reaches through
//! the backend's `chat` — no payload, transport, or MCP code knows
//! the pruner exists.
//!
//! # Fail-open contract
//!
//! Pruning can only ever *offer* a smaller catalog; it can never
//! take one away on an error path. If the catalog cannot be indexed
//! (duplicate names, bad shapes), [`ToolPruning::start`] returns the
//! full-catalog mode and records why. If a prune's brief does not
//! discriminate the catalog, the session layer itself falls back to
//! the full catalog (the confidence gate). If a tool the model
//! actually calls was pruned, that is a wrong-prune incident —
//! recorded first, then remedied by append-only escalation (the
//! tool and its retrieval neighbourhood join the active set; at the
//! incident limit, the full catalog). Escalation is always enabled
//! in this wiring: no configuration reachable from here can deny a
//! dispatch because of a prune.
//!
//! # Bounds
//!
//! - One pruner per role run; it lives exactly as long as the run.
//! - The catalog is the role's assembled schemas, already bounded by
//!   `schemas_for_role`'s own assertion; the index adds the
//!   `tool_prune` crate's caps (`MAX_TOOLS`, `MAX_TEXT_BYTES`,
//!   `MAX_QUERY_BYTES`).
//! - Events reach the run report only when pruning actually engaged
//!   (the prune discriminated, an incident occurred, or indexing
//!   failed and the session ran unpruned on the record); a
//!   pass-through session leaves the report untouched.

use serde_json::{Value, json};
use tool_prune::retriever::Catalog;
use tool_prune::session::{PruneReport, SessionConfig, SessionPruner};

pub use tool_prune::session::ToolAccess as PruneAccess;

/// The runtime's built-in tool names: the session-control surface
/// that is never pruned (DESIGN.md §5's always-on core set — the
/// file tools and the check runner are how a session reads, writes,
/// and verifies, whatever the brief retrieval thinks of them).
pub const ALWAYS_ON_TOOLS: [&str; 4] = ["file_read", "file_list", "file_write", "phlow_check"];

/// The standing criteria hint for a role: the task criteria a role
/// run carries alongside its brief, so the prune scores the catalog
/// against what the role is *for*, not only against the task's
/// wording. One short text per role; embedder-supplied hints are
/// appended after it by the runtime.
pub fn role_criteria_hint(role: &str) -> &'static str {
    match role {
        "planner" => {
            "plan the work before doing it: inspect the workspace, read and list \
                      files, examine editor context, diagnostics, symbols and references, \
                      then write the plan"
        }
        "coder" => {
            "implement the planned change: read and write workspace files, run the \
                    configured checks, use editor lint, check, diagnostics and references"
        }
        "reviewer" => {
            "review the change without writing: read files, inspect diagnostics \
                       and check results, verify the work against the plan"
        }
        _ => "",
    }
}

enum Mode {
    /// Indexing the catalog failed; the session runs on the full
    /// catalog and the reason stays on the record.
    Full { reason: String },
    /// The session layer is live over an indexed catalog. The
    /// pruner is boxed: it owns the whole catalog index, and the
    /// enum stays small.
    Pruned {
        pruner: Box<SessionPruner>,
        report: PruneReport,
    },
}

/// One role run's pruner, in whichever mode the catalog allowed.
/// Constructed by [`ToolPruning::start`], which never fails: every
/// failure mode is a value of this type, not an error return.
pub struct ToolPruning {
    mode: Mode,
    /// The assembled catalog, in catalog order — the fail-open
    /// active set and the membership oracle for the full mode.
    full: Vec<Value>,
}

impl ToolPruning {
    /// Start the pruner over an assembled catalog. `brief` is the
    /// session's task text; `session_hints` are criteria hints that
    /// ride alongside it; `catalog_hints` are per-tool criteria
    /// hints applied at index time; `config` is the session layer's
    /// own configuration (the runtime passes escalation enabled,
    /// always — see the module's fail-open contract).
    pub fn start(
        catalog: &[Value],
        brief: &str,
        session_hints: &[String],
        catalog_hints: &[(String, String)],
        config: SessionConfig,
        session_id: impl Into<String>,
    ) -> ToolPruning {
        match Catalog::build_with_hints(catalog, catalog_hints) {
            Ok(index) => {
                let mut pruner = Box::new(SessionPruner::new(index, config, session_id));
                let report = pruner.prune_with_hints(brief, session_hints);
                ToolPruning {
                    mode: Mode::Pruned { pruner, report },
                    full: catalog.to_vec(),
                }
            }
            Err(error) => ToolPruning {
                mode: Mode::Full {
                    reason: error.to_string(),
                },
                full: catalog.to_vec(),
            },
        }
    }

    /// The active set's original schema objects, in catalog order —
    /// exactly the slice the turn loop hands to the payload builder.
    pub fn active_tools(&self) -> Vec<Value> {
        match &self.mode {
            Mode::Full { .. } => self.full.clone(),
            Mode::Pruned { pruner, .. } => pruner.active_tools(),
        }
    }

    /// Charge one model turn at the current active set.
    pub fn note_step(&mut self) {
        if let Mode::Pruned { pruner, .. } = &mut self.mode {
            pruner.note_step();
        }
    }

    /// Ask whether `name` may be dispatched now. In the pruned mode
    /// this is the session layer's own accounting (a pruned tool is
    /// a recorded wrong-prune, remedied by escalation before this
    /// returns). In the full mode every catalog tool is granted and
    /// anything else is unknown — the caller's own validation stays
    /// the authority, exactly as without the pruner.
    pub fn request_tool(&mut self, name: &str) -> PruneAccess {
        match &mut self.mode {
            Mode::Pruned { pruner, .. } => pruner.request_tool(name),
            Mode::Full { .. } => {
                if self.full.iter().any(|raw| tool_name_of(raw) == Some(name)) {
                    PruneAccess::Granted
                } else {
                    PruneAccess::UnknownTool
                }
            }
        }
    }

    /// Wrong-prune incidents so far (always 0 in the full mode).
    pub fn incidents(&self) -> usize {
        match &self.mode {
            Mode::Full { .. } => 0,
            Mode::Pruned { pruner, .. } => pruner.incidents(),
        }
    }

    /// The prune-time report, when a prune ran.
    pub fn report(&self) -> Option<&PruneReport> {
        match &self.mode {
            Mode::Full { .. } => None,
            Mode::Pruned { report, .. } => Some(report),
        }
    }

    /// Why the session is running unpruned, when it is.
    pub fn disabled_reason(&self) -> Option<&str> {
        match &self.mode {
            Mode::Full { reason } => Some(reason),
            Mode::Pruned { .. } => None,
        }
    }

    /// Whether this pruner's life belongs on the run report: the
    /// prune discriminated the catalog, an incident occurred, or
    /// indexing failed and the session ran unpruned on the record.
    /// A pass-through session (small catalog, or a brief the
    /// confidence gate could not discriminate) is not engaged.
    pub fn engaged(&self) -> bool {
        match &self.mode {
            Mode::Full { .. } => true,
            Mode::Pruned { pruner, report } => !report.fell_back_to_full || pruner.incidents() > 0,
        }
    }

    /// Close out the session and return its metrics stream as JSON
    /// values (the `tool_prune` crate's typed events, serialized;
    /// the full mode yields its single `PruningDisabled` record).
    pub fn finish_events(&mut self) -> Vec<Value> {
        match &mut self.mode {
            Mode::Full { reason } => vec![json!({
                "event": "PruningDisabled",
                "reason": reason,
            })],
            Mode::Pruned { pruner, .. } => {
                pruner.finish();
                pruner
                    .events()
                    .iter()
                    .map(|event| serde_json::to_value(event).unwrap_or(Value::Null))
                    .collect()
            }
        }
    }
}

/// A tool's name from its raw schema object: the top-level `name`
/// (MCP shape) or the nested `function.name` (OpenAI shape) — the
/// same rule the index applies.
fn tool_name_of(raw: &Value) -> Option<&str> {
    raw.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            raw.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
        })
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn big_catalog() -> Vec<Value> {
        let mut tools: Vec<Value> = (0..30)
            .map(|i| {
                json!({"name": format!("tool_{i}"), "description": format!("Does task number {i} things with widgets and gadgets"), "inputSchema": {"type": "object", "properties": {"x": {"type": "string"}}}})
            })
            .collect();
        tools.push(json!({"name": "scan_gguf_artifact", "description": "Scan a GGUF model artifact for structure and metadata", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}}));
        tools
    }

    fn config() -> SessionConfig {
        SessionConfig {
            always_on: ALWAYS_ON_TOOLS.iter().map(ToString::to_string).collect(),
            ..SessionConfig::default()
        }
    }

    #[test]
    fn validation_small_catalog_passes_through_unengaged() {
        let catalog = vec![
            json!({"name": "file_read", "description": "Read a file"}),
            json!({"name": "editor_context", "description": "Editor context"}),
        ];
        let pruning = ToolPruning::start(&catalog, "read the file", &[], &[], config(), "t1");
        assert_eq!(pruning.active_tools(), catalog);
        assert!(!pruning.engaged());
        assert!(pruning.disabled_reason().is_none());
    }

    #[test]
    fn validation_prune_then_escalate_through_the_wrapper() {
        let catalog = big_catalog();
        let mut pruning = ToolPruning::start(
            &catalog,
            "scan this gguf model artifact",
            &[],
            &[],
            config(),
            "t2",
        );
        let report = pruning.report().expect("a prune ran");
        assert!(
            report
                .active_names
                .contains(&"scan_gguf_artifact".to_string())
        );
        assert!(pruning.engaged());
        // A dispatch against a pruned tool is granted after a
        // recorded escalation — never denied.
        let before = pruning.active_tools().len();
        let access = pruning.request_tool("tool_7");
        assert!(matches!(
            access,
            PruneAccess::Granted | PruneAccess::GrantedAfterEscalation
        ));
        if access == PruneAccess::GrantedAfterEscalation {
            assert_eq!(pruning.incidents(), 1);
            assert!(pruning.active_tools().len() > before);
        }
        let events = pruning.finish_events();
        assert!(events.iter().any(|e| e["event"] == json!("SessionPruned")));
        assert!(events.iter().any(|e| e["event"] == json!("SessionEnd")));
    }

    #[test]
    fn validation_session_hint_is_recorded_with_its_delta() {
        let catalog = big_catalog();
        let hints = vec!["widget gadget inventory listing".to_string()];
        let pruning = ToolPruning::start(
            &catalog,
            "scan this gguf model artifact",
            &hints,
            &[],
            config(),
            "t3",
        );
        let report = pruning.report().expect("a prune ran");
        assert_eq!(report.hints_applied, hints);
        // The delta is the true set difference against a bare prune
        // of the same brief (the crate's contract, re-checked here
        // at the wiring seam).
        let bare = ToolPruning::start(
            &catalog,
            "scan this gguf model artifact",
            &[],
            &[],
            config(),
            "t3",
        );
        let bare_names = bare.report().expect("a prune ran").active_names.clone();
        for name in &report.hint_added {
            assert!(report.active_names.contains(name));
            assert!(!bare_names.contains(name));
        }
        for name in &report.hint_removed {
            assert!(!report.active_names.contains(name));
            assert!(bare_names.contains(name));
        }
    }

    #[test]
    fn adversarial_unindexable_catalog_fails_open() {
        // Duplicate names refuse the index; the session must run on
        // the full catalog with the reason on the record.
        let catalog = vec![
            json!({"name": "dup", "description": "one"}),
            json!({"name": "dup", "description": "two"}),
        ];
        let mut pruning = ToolPruning::start(&catalog, "do things", &[], &[], config(), "t4");
        assert!(pruning.disabled_reason().is_some());
        assert!(pruning.engaged());
        assert_eq!(pruning.active_tools(), catalog);
        assert_eq!(pruning.request_tool("dup"), PruneAccess::Granted);
        assert_eq!(pruning.request_tool("nope"), PruneAccess::UnknownTool);
        let events = pruning.finish_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], json!("PruningDisabled"));
    }

    #[test]
    fn adversarial_nameless_entry_fails_open() {
        let catalog = vec![json!({"description": "no name at all"})];
        let mut pruning = ToolPruning::start(&catalog, "do things", &[], &[], config(), "t5");
        assert!(pruning.disabled_reason().is_some());
        assert_eq!(pruning.active_tools(), catalog);
        assert_eq!(pruning.request_tool("anything"), PruneAccess::UnknownTool);
    }
}
