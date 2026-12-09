//! The Tool-Prune tranche-1 evaluation battery, re-run through the
//! wired phlow path (tranche 2's acceptance gate).
//!
//! "Wired path" means: sessions are pruned by
//! [`phlow_runtime::pruning::ToolPruning`] — the exact type the
//! runtime's role loop starts per run — and the active slice is
//! verified against the real pre-transport boundary,
//! `phlow_llm::build_chat_payload`, whose payload must carry the
//! active tools, in order, by name. The tranche-1 crate harness
//! (the `tool-prune` CLI's `eval`) is not involved.
//!
//! Battery semantics replicate tranche 1 exactly (DESIGN.md §6):
//! fresh index per session, k_max = 12, no always-on set, one
//! `note_step` per gold tool (one for an empty gold), a gold tool
//! absent at its step is a wrong-prune incident, and with escalation
//! disabled the first denied gold tool fails the session. The
//! tranche-1 numbers asserted below are the record's (RECORD.md):
//! any drift is a regression in the wiring or the crate, and this
//! test failing is the correct outcome — the numbers are not to be
//! adjusted to fit.
//!
//! The hints arm and the adversarial battery are tranche 2's own:
//! the hints arm runs the fathom battery with the domain criteria
//! hint the wiring would carry plus the record's one priced catalog
//! hint (`get_function_xrefs` ← "cross-reference"); the adversarial
//! battery pits the retriever against confusable sibling catalogs
//! designed to make it confident and wrong, where only escalation
//! can save the session.

use phlow_runtime::PruneAccess;
use phlow_runtime::pruning::ToolPruning;
use serde_json::{Value, json};
use tool_prune::session::SessionConfig;

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/tool-prune/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

fn tool_name_of(raw: &Value) -> Option<&str> {
    raw.get("name").and_then(Value::as_str).or_else(|| {
        raw.get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
    })
}

#[derive(Default, Debug)]
struct ArmTotals {
    clean: usize,
    with_incidents: usize,
    failed: usize,
    wrong_prunes: usize,
    escalations: usize,
    tokens_actual: u64,
    tokens_counterfactual: u64,
    details: Vec<String>,
}

/// Run one battery through the wired path. When `check_payload` is
/// set, every session's prune is also driven through
/// `build_chat_payload` and the payload's tool names must equal the
/// active set's names, in order — the seam assertion.
fn run_battery(
    catalog: &Value,
    battery: &Value,
    escalation: bool,
    session_hints: &[String],
    catalog_hints: &[(String, String)],
    check_payload: bool,
) -> ArmTotals {
    let tools: Vec<Value> = catalog.as_array().expect("catalog is an array").clone();
    let sessions = battery["sessions"].as_array().expect("battery sessions");
    let mut totals = ArmTotals::default();
    for session in sessions {
        let id = session["id"].as_str().unwrap_or("?").to_string();
        let class = session["class"].as_str().unwrap_or("?").to_string();
        let brief = session["brief"].as_str().unwrap_or("");
        let gold: Vec<String> = session["gold"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let config = SessionConfig {
            k_max: 12,
            escalation_enabled: escalation,
            ..SessionConfig::default()
        };
        let mut pruning = ToolPruning::start(
            &tools,
            brief,
            session_hints,
            catalog_hints,
            config,
            format!("battery:{id}"),
        );
        if check_payload {
            let active = pruning.active_tools();
            let payload = phlow_llm::build_chat_payload(
                &phlow_config::OllamaConfig::default(),
                &[json!({"role": "user", "content": "battery"})],
                &active,
                None,
            )
            .expect("payload builds");
            let payload_names: Vec<&str> = payload["tools"]
                .as_array()
                .expect("payload carries tools")
                .iter()
                .filter_map(tool_name_of)
                .collect();
            let active_names: Vec<&str> = active.iter().filter_map(tool_name_of).collect();
            assert_eq!(
                payload_names, active_names,
                "session {id}: payload tools differ from the active set"
            );
        }
        let mut failed = false;
        if gold.is_empty() {
            pruning.note_step();
        }
        for tool in &gold {
            pruning.note_step();
            match pruning.request_tool(tool) {
                PruneAccess::Granted | PruneAccess::GrantedAfterEscalation => {}
                PruneAccess::DeniedPruned => {
                    failed = true;
                    break;
                }
                PruneAccess::UnknownTool => {
                    panic!("session {id}: gold tool {tool} unknown to the catalog")
                }
            }
        }
        let incidents = pruning.incidents();
        let (active_count, hint_note) = {
            let report = pruning.report().expect("battery sessions always prune");
            let hint_note = if report.hints_applied.is_empty() {
                String::new()
            } else {
                format!(
                    ", hint_added={:?} hint_removed={:?}",
                    report.hint_added, report.hint_removed
                )
            };
            (report.active_names.len(), hint_note)
        };
        let events = pruning.finish_events();
        let end = events
            .iter()
            .find(|e| e["event"] == json!("SessionEnd"))
            .expect("session end event");
        totals.tokens_actual += end["tokens_active_actual"].as_u64().unwrap_or(0);
        totals.tokens_counterfactual += end["tokens_full_catalog_counterfactual"]
            .as_u64()
            .unwrap_or(0);
        totals.escalations += end["escalations"].as_u64().unwrap_or(0) as usize;
        totals.wrong_prunes += incidents;
        let outcome = if failed {
            totals.failed += 1;
            "FAILED"
        } else if incidents > 0 {
            totals.with_incidents += 1;
            "completed_with_incidents"
        } else {
            totals.clean += 1;
            "clean"
        };
        totals.details.push(format!(
            "[{class}] {id}: {outcome} (incidents={incidents}, active={active_count}{hint_note})"
        ));
    }
    totals
}

fn dump(totals: &ArmTotals) {
    for line in &totals.details {
        println!("  {line}");
    }
    println!(
        "  totals: clean={} with_incidents={} failed={} wrong_prunes={} escalations={} tokens_actual={} tokens_full={}",
        totals.clean,
        totals.with_incidents,
        totals.failed,
        totals.wrong_prunes,
        totals.escalations,
        totals.tokens_actual,
        totals.tokens_counterfactual
    );
}

#[test]
fn battery_fathom_no_escalation_matches_tranche1() {
    let totals = run_battery(
        &fixture("fathom-full-tools.json"),
        &fixture("battery-fathom.json"),
        false,
        &[],
        &[],
        true,
    );
    dump(&totals);
    // Tranche-1 record, arm B: 15 clean / 5 failed, 54,202 tokens.
    assert_eq!(totals.clean, 15);
    assert_eq!(totals.failed, 5);
    assert_eq!(totals.wrong_prunes, 5);
    assert_eq!(totals.tokens_actual, 54_202);
    assert_eq!(totals.tokens_counterfactual, 1_477_890);
}

#[test]
fn battery_fathom_escalation_matches_tranche1() {
    let totals = run_battery(
        &fixture("fathom-full-tools.json"),
        &fixture("battery-fathom.json"),
        true,
        &[],
        &[],
        true,
    );
    dump(&totals);
    // Tranche-1 record, arm C: 15 clean / 5 with incidents / 0
    // failed, 56,480 tokens against the 1,576,416 counterfactual.
    assert_eq!(totals.clean, 15);
    assert_eq!(totals.with_incidents, 5);
    assert_eq!(totals.failed, 0);
    assert_eq!(totals.wrong_prunes, 6);
    assert_eq!(totals.tokens_actual, 56_480);
    assert_eq!(totals.tokens_counterfactual, 1_576_416);
}

#[test]
fn battery_torogao_no_escalation_matches_tranche1() {
    let totals = run_battery(
        &fixture("torogao-tools.json"),
        &fixture("battery-torogao.json"),
        false,
        &[],
        &[],
        true,
    );
    dump(&totals);
    // Tranche-1 record, arm B: 3 clean / 4 failed, 22,274 tokens.
    assert_eq!(totals.clean, 3);
    assert_eq!(totals.failed, 4);
    assert_eq!(totals.wrong_prunes, 4);
    assert_eq!(totals.tokens_actual, 22_274);
}

#[test]
fn battery_torogao_escalation_matches_tranche1() {
    let totals = run_battery(
        &fixture("torogao-tools.json"),
        &fixture("battery-torogao.json"),
        true,
        &[],
        &[],
        true,
    );
    dump(&totals);
    // Tranche-1 record, arm C: 3 clean / 4 with incidents / 0
    // failed, 25,706 tokens against the 175,392 counterfactual.
    assert_eq!(totals.clean, 3);
    assert_eq!(totals.with_incidents, 4);
    assert_eq!(totals.failed, 0);
    assert_eq!(totals.wrong_prunes, 4);
    assert_eq!(totals.tokens_actual, 25_706);
    assert_eq!(totals.tokens_counterfactual, 175_392);
}

#[test]
fn battery_fathom_hints_arm_completes_and_records_deltas() {
    let session_hints = vec!["binary reverse engineering and program analysis".to_string()];
    let catalog_hints = vec![(
        "get_function_xrefs".to_string(),
        "cross-reference".to_string(),
    )];
    let totals = run_battery(
        &fixture("fathom-full-tools.json"),
        &fixture("battery-fathom.json"),
        true,
        &session_hints,
        &catalog_hints,
        true,
    );
    dump(&totals);
    // The contract: escalation still guarantees completion, and the
    // per-session hint deltas are printed above for the record. The
    // priced case — session f02, whose gold opens with
    // get_function_xrefs — must show the tool either active from the
    // prune (clean) or present in the record as an incident; both
    // are visible in the detail lines.
    assert_eq!(totals.failed, 0);
    assert!(
        totals.details.iter().any(|d| d.contains("f02")),
        "f02 detail line present"
    );
}

#[test]
fn battery_adversarial_escalation_catches_what_pruning_misses() {
    let catalog = fixture("adversarial-tools.json");
    let battery = fixture("battery-adversarial.json");
    let denied = run_battery(&catalog, &battery, false, &[], &[], true);
    println!("adversarial, escalation disabled:");
    dump(&denied);
    let totals = run_battery(&catalog, &battery, true, &[], &[], true);
    println!("adversarial, escalation enabled:");
    dump(&totals);
    // The catalog is built around the paper's named failure classes:
    // a zero-shared-stem paraphrase (a1, the §6 failure mode (b)
    // shape) and a second-step sibling cut after a confident first
    // pick (a3). Without the net both must fail — else the battery
    // is not adversarial — and with the net every session must
    // complete, those two at the price of one incident each.
    assert_eq!(denied.failed, 2);
    assert!(
        denied
            .details
            .iter()
            .any(|d| d.contains("a1") && d.contains("FAILED")),
        "a1 (paraphrase) fails without escalation: {denied:?}"
    );
    assert!(
        denied
            .details
            .iter()
            .any(|d| d.contains("a3") && d.contains("FAILED")),
        "a3 (second-step sibling) fails without escalation: {denied:?}"
    );
    assert_eq!(totals.failed, 0);
    assert_eq!(totals.with_incidents, 2);
    assert_eq!(totals.clean + totals.with_incidents, 7);
}
