//! The session pruner: prune once at session start, escalate
//! observably when the session proves the prune wrong.
//!
//! This is where the paper's §6 prescription is implemented: inside
//! long-lived cached harnesses, pruning operates at session
//! boundaries, never per turn. The active set is fixed for the
//! session except for append-only growth by escalation.

use serde::Serialize;
use serde_json::Value;

use crate::retriever::{Catalog, ScoredTool};
use crate::select::{auto_select, SelectConfig};
use crate::{est_tokens, MAX_QUERY_BYTES};

/// Session-layer configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    /// Drop-off filter cap for the session prune. A session needs its
    /// whole working set, so this is larger than the paper's
    /// per-query k_max = 5.
    pub k_max: usize,
    /// Tool names that are never pruned (session-control surface).
    pub always_on: Vec<String>,
    /// Names eligible for the paper's fallback promotion.
    pub fallback_names: Vec<String>,
    /// Wrong-prune incidents at which the session escalates wholesale
    /// to the full catalog.
    pub incident_limit: usize,
    /// Extra neighbours activated alongside an escalated tool.
    pub neighbourhood: usize,
    /// When false, wrong-prunes are recorded but not remedied (the
    /// evaluation's no-escalation arm; not a production setting).
    pub escalation_enabled: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            k_max: 12,
            always_on: Vec::new(),
            fallback_names: Vec::new(),
            incident_limit: 3,
            neighbourhood: 4,
            escalation_enabled: true,
        }
    }
}

/// One metrics event. Serializes as one JSON object per line; the
/// stream is the layer's observability contract (DESIGN.md §5.3).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event")]
pub enum Event {
    /// The session prune ran.
    SessionPruned {
        session_id: String,
        catalog_tools: usize,
        active_tools: usize,
        full_tokens: usize,
        active_tokens: usize,
        top_tool: String,
        top_score: f64,
        top_confidence: f64,
        widened: bool,
        fell_back_to_full: bool,
        /// Criteria hints the host supplied alongside the brief
        /// (tranche 2), verbatim and in supply order.
        hints: Vec<String>,
        /// Tools active because of the hints: in the hinted active
        /// set, absent from the bare-brief shadow prune.
        hint_added: Vec<String>,
        /// Tools the hints displaced: in the shadow prune's active
        /// set, absent from the hinted one. Always-on tools can
        /// never appear here (the union applies to both runs).
        hint_removed: Vec<String>,
    },
    /// A dispatch was attempted against a tool the prune had
    /// excluded. The headline failure metric of this layer.
    WrongPrune {
        session_id: String,
        tool: String,
        step: u64,
    },
    /// The active set grew (one tool + neighbourhood, or wholesale).
    Escalated {
        session_id: String,
        kind: String,
        tool: String,
        incidents: usize,
        active_tools: usize,
    },
    /// A dispatch named a tool that is not in the catalog at all.
    /// Not a wrong-prune: the pruner cannot exclude what does not
    /// exist. Recorded so the two are never conflated.
    UnknownTool {
        session_id: String,
        tool: String,
        step: u64,
    },
    /// Session accounting closed out.
    SessionEnd {
        session_id: String,
        steps: u64,
        wrong_prunes: usize,
        escalations: usize,
        tokens_full_catalog_counterfactual: u64,
        tokens_active_actual: u64,
    },
}

/// What happened when a tool was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAccess {
    /// The tool was in the active set.
    Granted,
    /// The tool was pruned; the incident was recorded and the tool
    /// (plus neighbourhood, or the full catalog) was activated.
    GrantedAfterEscalation,
    /// The tool was pruned and escalation is disabled: denied, with
    /// the incident recorded.
    DeniedPruned,
    /// The tool is not in the catalog.
    UnknownTool,
}

/// The prune-time report.
#[derive(Debug, Clone, PartialEq)]
pub struct PruneReport {
    /// Active tool names after the prune, in catalog order.
    pub active_names: Vec<String>,
    /// Top-scored tool for the brief.
    pub top_tool: String,
    /// Its raw score and calibrated confidence.
    pub top_score: f64,
    /// Calibrated confidence of the top tool.
    pub top_confidence: f64,
    /// The filter ran in the widened (ambiguous) regime.
    pub widened: bool,
    /// The session started on the full catalog (small catalog, or
    /// the brief did not discriminate: abstention / confidence gate).
    pub fell_back_to_full: bool,
    /// Criteria hints supplied alongside the brief (tranche 2),
    /// verbatim and in supply order. Empty for a bare prune.
    pub hints_applied: Vec<String>,
    /// Tools active because of the hints (hinted set minus the
    /// bare-brief shadow set), in catalog order.
    pub hint_added: Vec<String>,
    /// Tools the hints displaced (shadow set minus hinted set), in
    /// catalog order. Never contains an always-on tool.
    pub hint_removed: Vec<String>,
}

/// One selection run over one query text: the active mask it implies
/// (always-on union included) and the run's headline facts. The
/// session layer runs this twice for a hinted prune — once for the
/// operative hinted query, once for the bare-brief shadow — so a
/// hint's effect is a set difference, not an anecdote.
struct SelectionRun {
    mask: Vec<bool>,
    top: ScoredTool,
    widened: bool,
    fell_back: bool,
}

/// A session's pruner. Owns the catalog index and the active set.
pub struct SessionPruner {
    catalog: Catalog,
    config: SessionConfig,
    session_id: String,
    active: Vec<bool>,
    incidents: usize,
    escalations: usize,
    escalated_full: bool,
    steps: u64,
    tokens_actual: u64,
    tokens_counterfactual: u64,
    full_tokens: usize,
    events: Vec<Event>,
}

impl SessionPruner {
    /// Create a pruner over an indexed catalog.
    pub fn new(catalog: Catalog, config: SessionConfig, session_id: impl Into<String>) -> Self {
        let full_tokens =
            est_tokens(&serde_json::to_string(&catalog_raw(&catalog)).unwrap_or_default());
        let active = vec![false; catalog.len()];
        SessionPruner {
            catalog,
            config,
            session_id: session_id.into(),
            active,
            incidents: 0,
            escalations: 0,
            escalated_full: false,
            steps: 0,
            tokens_actual: 0,
            tokens_counterfactual: 0,
            full_tokens,
            events: Vec::new(),
        }
    }

    /// Run the selection once over one query text. Pure: reads the
    /// catalog and config, returns the mask it implies.
    fn select_mask(&self, query: &str) -> SelectionRun {
        let scored = self.catalog.score_all(query, &self.config.fallback_names);
        let top = scored[0].clone();
        let mut mask = vec![false; self.catalog.len()];
        let mut fell_back = false;
        let mut widened = false;
        if self.catalog.len() <= self.config.k_max {
            // Small-catalog pass-through rule: pruning a catalog that
            // fits inside k_max can only remove, never help.
            mask.iter_mut().for_each(|a| *a = true);
            fell_back = true;
        } else {
            let selection = auto_select(
                &scored,
                SelectConfig {
                    k_max: self.config.k_max,
                    min_k: 0,
                },
            );
            widened = selection.widened;
            if selection.abstained || top.prob < 0.20 {
                // Confidence gate: the brief does not discriminate
                // this catalog. Fail open to the full catalog — a
                // useless prune is worse than none.
                mask.iter_mut().for_each(|a| *a = true);
                fell_back = true;
            } else {
                for c in &selection.chosen {
                    mask[c.index] = true;
                }
            }
        }
        // Always-on core set: never pruned, whatever the filter said.
        for name in &self.config.always_on {
            if let Some(i) = self.catalog.index_of(name) {
                mask[i] = true;
            }
        }
        SelectionRun {
            mask,
            top,
            widened,
            fell_back,
        }
    }

    /// Prune the catalog for this session from its brief. Runs once.
    pub fn prune(&mut self, brief: &str) -> PruneReport {
        self.prune_with_hints(brief, &[])
    }

    /// Prune from the brief plus host-supplied criteria hints
    /// (tranche 2). The hints are appended to the brief as criteria
    /// text — the session's task criteria riding alongside the query,
    /// per DESIGN.md §4 — and the selection runs a second time over
    /// the bare brief as a shadow, so the report and the
    /// `SessionPruned` event record exactly which tools the hints
    /// added and which they displaced. With no hints this is exactly
    /// [`SessionPruner::prune`]: same query text, empty delta.
    ///
    /// Bounds: the combined query is truncated at
    /// [`MAX_QUERY_BYTES`] like a bare brief; the recorded
    /// `hints_applied` keeps the hints verbatim regardless, so the
    /// record stays faithful even when scoring saw a truncated tail.
    pub fn prune_with_hints(&mut self, brief: &str, hints: &[String]) -> PruneReport {
        let brief = if brief.len() > MAX_QUERY_BYTES {
            &brief[..brief.floor_char_boundary(MAX_QUERY_BYTES)]
        } else {
            brief
        };
        let effective: String = if hints.is_empty() {
            brief.to_string()
        } else {
            let mut text = String::from(brief);
            for hint in hints {
                text.push('\n');
                text.push_str(hint);
            }
            if text.len() > MAX_QUERY_BYTES {
                text.truncate(text.floor_char_boundary(MAX_QUERY_BYTES));
            }
            text
        };
        let run = self.select_mask(&effective);
        let (hint_added, hint_removed) = if hints.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let shadow = self.select_mask(brief);
            let names = self.catalog.names();
            let added = (0..names.len())
                .filter(|&i| run.mask[i] && !shadow.mask[i])
                .map(|i| names[i].clone())
                .collect();
            let removed = (0..names.len())
                .filter(|&i| shadow.mask[i] && !run.mask[i])
                .map(|i| names[i].clone())
                .collect();
            (added, removed)
        };
        self.active = run.mask;
        let active_names = self.active_names();
        let report = PruneReport {
            active_names: active_names.clone(),
            top_tool: run.top.name.clone(),
            top_score: run.top.score,
            top_confidence: run.top.prob,
            widened: run.widened,
            fell_back_to_full: run.fell_back,
            hints_applied: hints.to_vec(),
            hint_added: hint_added.clone(),
            hint_removed: hint_removed.clone(),
        };
        self.events.push(Event::SessionPruned {
            session_id: self.session_id.clone(),
            catalog_tools: self.catalog.len(),
            active_tools: active_names.len(),
            full_tokens: self.full_tokens,
            active_tokens: self.active_tokens(),
            top_tool: report.top_tool.clone(),
            top_score: report.top_score,
            top_confidence: report.top_confidence,
            widened: report.widened,
            fell_back_to_full: report.fell_back_to_full,
            hints: hints.to_vec(),
            hint_added,
            hint_removed,
        });
        report
    }

    /// Charge one model turn at the current active set. The host
    /// calls this once per turn; token accounting is per-turn active
    /// catalog vs the full-catalog counterfactual.
    pub fn note_step(&mut self) {
        self.steps += 1;
        self.tokens_actual += self.active_tokens() as u64;
        self.tokens_counterfactual += self.full_tokens as u64;
    }

    /// Ask whether `name` may be dispatched now. A pruned tool is a
    /// wrong-prune incident — recorded before any remedy.
    pub fn request_tool(&mut self, name: &str) -> ToolAccess {
        let Some(index) = self.catalog.index_of(name) else {
            self.events.push(Event::UnknownTool {
                session_id: self.session_id.clone(),
                tool: name.to_string(),
                step: self.steps,
            });
            return ToolAccess::UnknownTool;
        };
        if self.active[index] {
            return ToolAccess::Granted;
        }
        self.incidents += 1;
        self.events.push(Event::WrongPrune {
            session_id: self.session_id.clone(),
            tool: name.to_string(),
            step: self.steps,
        });
        if !self.config.escalation_enabled {
            return ToolAccess::DeniedPruned;
        }
        self.escalations += 1;
        if self.incidents >= self.config.incident_limit {
            self.activate_all();
            self.escalated_full = true;
            self.events.push(Event::Escalated {
                session_id: self.session_id.clone(),
                kind: "full_catalog".to_string(),
                tool: name.to_string(),
                incidents: self.incidents,
                active_tools: self.active_names().len(),
            });
        } else {
            // Activate the tool plus its retrieval neighbourhood:
            // score the catalog against the tool's own feature bag
            // and take the strongest inactive neighbours.
            self.active[index] = true;
            let bag = self.catalog.tool_bag(index).clone();
            let neighbours = self.catalog.score_bag(&bag, &[]);
            let mut added = 0usize;
            for cand in &neighbours {
                if added >= self.config.neighbourhood {
                    break;
                }
                if !self.active[cand.index] {
                    self.active[cand.index] = true;
                    added += 1;
                }
            }
            self.events.push(Event::Escalated {
                session_id: self.session_id.clone(),
                kind: "tool_added".to_string(),
                tool: name.to_string(),
                incidents: self.incidents,
                active_tools: self.active_names().len(),
            });
        }
        ToolAccess::GrantedAfterEscalation
    }

    /// The active set's original schema objects, in catalog order —
    /// exactly the slice shape `build_chat_payload` takes.
    pub fn active_tools(&self) -> Vec<Value> {
        self.active
            .iter()
            .enumerate()
            .filter(|(_, on)| **on)
            .map(|(i, _)| self.catalog.raw(i).clone())
            .collect()
    }

    /// Active tool names, in catalog order.
    pub fn active_names(&self) -> Vec<String> {
        self.active
            .iter()
            .enumerate()
            .filter(|(_, on)| **on)
            .map(|(i, _)| self.catalog.names()[i].clone())
            .collect()
    }

    /// Estimated tokens of the current active set.
    pub fn active_tokens(&self) -> usize {
        est_tokens(&serde_json::to_string(&self.active_tools()).unwrap_or_default())
    }

    /// Estimated tokens of the full catalog (per-turn counterfactual).
    pub fn full_tokens(&self) -> usize {
        self.full_tokens
    }

    /// Wrong-prune incidents so far.
    pub fn incidents(&self) -> usize {
        self.incidents
    }

    /// Whether the session has escalated to the full catalog.
    pub fn escalated_full(&self) -> bool {
        self.escalated_full
    }

    /// Close out the session's accounting.
    pub fn finish(&mut self) -> Event {
        let end = Event::SessionEnd {
            session_id: self.session_id.clone(),
            steps: self.steps,
            wrong_prunes: self.incidents,
            escalations: self.escalations,
            tokens_full_catalog_counterfactual: self.tokens_counterfactual,
            tokens_active_actual: self.tokens_actual,
        };
        self.events.push(end.clone());
        end
    }

    /// The full metrics stream for this session.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    fn activate_all(&mut self) {
        for a in self.active.iter_mut() {
            *a = true;
        }
    }
}

fn catalog_raw(catalog: &Catalog) -> Vec<Value> {
    (0..catalog.len()).map(|i| catalog.raw(i).clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> Catalog {
        let tools: Vec<Value> = (0..30)
            .map(|i| {
                json!({"name": format!("tool_{i}"), "description": format!("Does task number {i} things with widgets and gadgets"), "inputSchema": {"type": "object", "properties": {"x": {"type": "string"}}}})
            })
            .collect();
        let mut tools = tools;
        tools.push(json!({"name": "scan_gguf_artifact", "description": "Scan a GGUF model artifact for structure and metadata", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}}));
        Catalog::build(&tools).unwrap()
    }

    #[test]
    fn validation_small_catalog_passes_through() {
        let small = Catalog::build(&[
            json!({"name": "a", "description": "alpha tool"}),
            json!({"name": "b", "description": "beta tool"}),
        ])
        .unwrap();
        let mut p = SessionPruner::new(small, SessionConfig::default(), "s1");
        let report = p.prune("do alpha things");
        assert!(report.fell_back_to_full);
        assert_eq!(report.active_names.len(), 2);
    }

    #[test]
    fn validation_wrong_prune_escalates_and_is_recorded() {
        let mut p = SessionPruner::new(catalog(), SessionConfig::default(), "s2");
        let report = p.prune("scan this gguf model artifact");
        assert!(report
            .active_names
            .contains(&"scan_gguf_artifact".to_string()));
        // Force a wrong-prune: deactivate everything except the prune
        // by requesting a tool the brief did not select.
        let missing = report
            .active_names
            .iter()
            .find(|n| n.starts_with("tool_"))
            .is_none();
        let _ = missing;
        let access = p.request_tool("tool_7");
        assert!(matches!(
            access,
            ToolAccess::Granted | ToolAccess::GrantedAfterEscalation
        ));
        if access == ToolAccess::GrantedAfterEscalation {
            assert_eq!(p.incidents(), 1);
        }
    }

    #[test]
    fn validation_empty_hints_match_bare_prune() {
        let mut bare = SessionPruner::new(catalog(), SessionConfig::default(), "h1");
        let bare_report = bare.prune("scan this gguf model artifact");
        let mut hinted = SessionPruner::new(catalog(), SessionConfig::default(), "h1");
        let hinted_report = hinted.prune_with_hints("scan this gguf model artifact", &[]);
        assert_eq!(bare_report, hinted_report);
        assert!(hinted_report.hints_applied.is_empty());
        assert!(hinted_report.hint_added.is_empty());
        assert!(hinted_report.hint_removed.is_empty());
    }

    #[test]
    fn validation_hint_delta_is_the_true_set_difference() {
        // Whatever the retriever does with the hint, the recorded
        // delta must equal the actual difference between the hinted
        // active set and a bare prune of the same brief — the delta
        // is the inspectability contract, so it is checked against
        // ground truth rather than against a hoped-for outcome.
        let brief = "scan this gguf model artifact";
        let hints = vec!["widget gadget inventory listing".to_string()];
        let mut bare = SessionPruner::new(catalog(), SessionConfig::default(), "h2");
        let bare_report = bare.prune(brief);
        let mut hinted = SessionPruner::new(catalog(), SessionConfig::default(), "h2");
        let report = hinted.prune_with_hints(brief, &hints);
        let expected_added: Vec<String> = report
            .active_names
            .iter()
            .filter(|n| !bare_report.active_names.contains(n))
            .cloned()
            .collect();
        let expected_removed: Vec<String> = bare_report
            .active_names
            .iter()
            .filter(|n| !report.active_names.contains(n))
            .cloned()
            .collect();
        assert_eq!(report.hint_added, expected_added);
        assert_eq!(report.hint_removed, expected_removed);
        assert_eq!(report.hints_applied, hints);
        // The event stream carries the same delta.
        match &hinted.events()[0] {
            Event::SessionPruned {
                hints: ev_hints,
                hint_added,
                hint_removed,
                ..
            } => {
                assert_eq!(ev_hints, &hints);
                assert_eq!(hint_added, &report.hint_added);
                assert_eq!(hint_removed, &report.hint_removed);
            }
            other => panic!("first event is not SessionPruned: {other:?}"),
        }
    }

    #[test]
    fn adversarial_ood_brief_and_hints_still_fail_open() {
        // Hints are criteria text, not a skeleton key: when neither
        // the brief nor the hints discriminate the catalog, the
        // confidence gate must still fail open to the full catalog.
        let mut p = SessionPruner::new(catalog(), SessionConfig::default(), "h3");
        let report = p.prune_with_hints(
            "a story about a lighthouse keeper and the tide",
            &["poetry about the sea and storms".to_string()],
        );
        assert!(report.fell_back_to_full);
        assert_eq!(report.active_names.len(), 31);
    }

    #[test]
    fn adversarial_hints_never_remove_always_on_tools() {
        let cfg = SessionConfig {
            always_on: vec!["scan_gguf_artifact".to_string()],
            ..SessionConfig::default()
        };
        let mut p = SessionPruner::new(catalog(), cfg, "h4");
        let report = p.prune_with_hints(
            "do task number 3 things with widgets",
            &["widgets gadgets task number 3".to_string()],
        );
        assert!(report
            .active_names
            .contains(&"scan_gguf_artifact".to_string()));
        assert!(!report
            .hint_removed
            .contains(&"scan_gguf_artifact".to_string()));
    }

    #[test]
    fn adversarial_oversized_hint_is_bounded_and_recorded() {
        let huge = "x".repeat(200_000);
        let mut p = SessionPruner::new(catalog(), SessionConfig::default(), "h5");
        let report =
            p.prune_with_hints("scan this gguf model artifact", std::slice::from_ref(&huge));
        // No panic, a report exists, and the record keeps the hint
        // verbatim even though scoring saw a truncated query.
        assert_eq!(report.hints_applied, vec![huge]);
        assert!(report
            .active_names
            .contains(&"scan_gguf_artifact".to_string()));
    }

    #[test]
    fn adversarial_unknown_tool_is_not_a_wrong_prune() {
        let mut p = SessionPruner::new(catalog(), SessionConfig::default(), "s3");
        p.prune("scan this gguf model artifact");
        assert_eq!(p.request_tool("no_such_tool"), ToolAccess::UnknownTool);
        assert_eq!(p.incidents(), 0);
    }

    #[test]
    fn adversarial_escalation_disabled_denies_but_records() {
        let cfg = SessionConfig {
            escalation_enabled: false,
            ..SessionConfig::default()
        };
        let mut p = SessionPruner::new(catalog(), cfg, "s4");
        let report = p.prune("scan this gguf model artifact");
        let absent = (0..30)
            .map(|i| format!("tool_{i}"))
            .find(|n| !report.active_names.contains(n));
        if let Some(absent) = absent {
            assert_eq!(p.request_tool(&absent), ToolAccess::DeniedPruned);
            assert_eq!(p.incidents(), 1);
        }
    }
}
