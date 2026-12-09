//! `tool-prune` CLI: catalog info, one-shot session prune, and the
//! fixed-battery evaluation (DESIGN.md §6).
//!
//! Usage:
//!   tool-prune info  --catalog <tools.json>
//!   tool-prune prune --catalog <tools.json> --brief "<text>" [--k-max N] [--always-on a,b]
//!   tool-prune eval  --catalog <tools.json> --battery <battery.json> [--events <events.jsonl>] [--k-max N]

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::ExitCode;

use serde_json::{json, Value};
use tool_prune::est_tokens;
use tool_prune::retriever::Catalog;
use tool_prune::session::{Event, SessionConfig, SessionPruner, ToolAccess};

fn arg(args: &[String], key: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].clone())
}

fn load_catalog(path: &str) -> Result<(Vec<Value>, Catalog), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("parse {path}: {e}"))?;
    let tools = value
        .as_array()
        .ok_or_else(|| format!("{path}: top level is not a JSON array"))?
        .clone();
    let catalog = Catalog::build(&tools).map_err(|e| format!("index {path}: {e}"))?;
    Ok((tools, catalog))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("usage: tool-prune <info|prune|eval> [options]");
        return ExitCode::FAILURE;
    };
    match cmd {
        "info" => cmd_info(&args),
        "prune" => cmd_prune(&args),
        "eval" => cmd_eval(&args),
        other => {
            eprintln!("unknown subcommand: {other}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_info(args: &[String]) -> ExitCode {
    let Some(path) = arg(args, "--catalog") else {
        eprintln!("info: --catalog is required");
        return ExitCode::FAILURE;
    };
    match load_catalog(&path) {
        Ok((tools, catalog)) => {
            let serialized = serde_json::to_string(&tools).unwrap_or_default();
            println!(
                "{}",
                json!({
                    "catalog": path,
                    "tools": catalog.len(),
                    "bytes": serialized.len(),
                    "est_tokens": est_tokens(&serialized),
                })
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_prune(args: &[String]) -> ExitCode {
    let (Some(path), Some(brief)) = (arg(args, "--catalog"), arg(args, "--brief")) else {
        eprintln!("prune: --catalog and --brief are required");
        return ExitCode::FAILURE;
    };
    let mut config = SessionConfig::default();
    if let Some(k) = arg(args, "--k-max") {
        match k.parse::<usize>() {
            Ok(k) => config.k_max = k,
            Err(_) => {
                eprintln!("prune: --k-max must be a positive integer");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(list) = arg(args, "--always-on") {
        config.always_on = list.split(',').map(|s| s.trim().to_string()).collect();
    }
    match load_catalog(&path) {
        Ok((_, catalog)) => {
            let mut pruner = SessionPruner::new(catalog, config, "cli");
            let report = pruner.prune(&brief);
            println!(
                "{}",
                json!({
                    "top_tool": report.top_tool,
                    "top_score": report.top_score,
                    "top_confidence": report.top_confidence,
                    "widened": report.widened,
                    "fell_back_to_full": report.fell_back_to_full,
                    "active_tools": report.active_names,
                    "active_count": report.active_names.len(),
                    "active_tokens": pruner.active_tokens(),
                    "full_tokens": pruner.full_tokens(),
                })
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Default)]
struct ArmResult {
    clean: usize,
    with_incidents: usize,
    failed: usize,
    wrong_prunes: usize,
    escalations: usize,
    tokens_actual: u64,
    tokens_counterfactual: u64,
    fell_back: usize,
}

fn cmd_eval(args: &[String]) -> ExitCode {
    let (Some(catalog_path), Some(battery_path)) = (arg(args, "--catalog"), arg(args, "--battery"))
    else {
        eprintln!("eval: --catalog and --battery are required");
        return ExitCode::FAILURE;
    };
    let k_max: usize = arg(args, "--k-max")
        .and_then(|k| k.parse().ok())
        .unwrap_or(12);
    let (tools, catalog) = match load_catalog(&catalog_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let battery_text = match std::fs::read_to_string(&battery_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("read {battery_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let battery: Value = match serde_json::from_str(&battery_text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("parse {battery_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(sessions) = battery["sessions"].as_array() else {
        eprintln!("battery: no sessions array");
        return ExitCode::FAILURE;
    };
    // Battery validation: every gold name must exist in the catalog.
    for session in sessions {
        let id = session["id"].as_str().unwrap_or("?");
        if let Some(gold) = session["gold"].as_array() {
            for g in gold {
                let name = g.as_str().unwrap_or("");
                if catalog.index_of(name).is_none() {
                    eprintln!("battery error: session {id} names unknown tool {name}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    let full_tokens = est_tokens(&serde_json::to_string(&tools).unwrap_or_default()) as u64;
    let mut all_events: Vec<Event> = Vec::new();
    let mut summary = BTreeMap::new();
    // First-gold Top-5 recall (paper-comparable retrieval number).
    let mut top5_hits = 0usize;
    let mut top5_total = 0usize;

    for arm_name in ["pruned_no_escalation", "pruned_with_escalation"] {
        let escalation = arm_name == "pruned_with_escalation";
        let mut arm = ArmResult::default();
        let mut detail: Vec<String> = Vec::new();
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
            if arm_name == "pruned_with_escalation" && !gold.is_empty() {
                let scored = catalog.score_all(brief, &[]);
                top5_total += 1;
                if scored.iter().take(5).any(|s| s.name == gold[0]) {
                    top5_hits += 1;
                }
            }
            // Fresh index per session: Catalog is consumed by the
            // pruner, so rebuild from the raw tools (cheap at battery
            // scale, and it keeps sessions independent).
            let session_catalog = match Catalog::build(&tools) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("rebuild catalog: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let mut config = SessionConfig {
                k_max,
                escalation_enabled: escalation,
                ..SessionConfig::default()
            };
            config.always_on = vec![];
            let mut pruner =
                SessionPruner::new(session_catalog, config, format!("{arm_name}:{id}"));
            let report = pruner.prune(brief);
            if report.fell_back_to_full {
                arm.fell_back += 1;
            }
            let mut failed = false;
            if gold.is_empty() {
                pruner.note_step();
            }
            for tool in &gold {
                pruner.note_step();
                match pruner.request_tool(tool) {
                    ToolAccess::Granted | ToolAccess::GrantedAfterEscalation => {}
                    ToolAccess::DeniedPruned => {
                        failed = true;
                        break;
                    }
                    ToolAccess::UnknownTool => {
                        eprintln!("battery error: {id} gold tool {tool} unknown at runtime");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let incidents = pruner.incidents();
            let end = pruner.finish();
            if let Event::SessionEnd {
                tokens_full_catalog_counterfactual,
                tokens_active_actual,
                escalations,
                ..
            } = &end
            {
                arm.tokens_counterfactual += tokens_full_catalog_counterfactual;
                arm.tokens_actual += tokens_active_actual;
                arm.escalations += escalations;
            }
            arm.wrong_prunes += incidents;
            let outcome = if failed {
                arm.failed += 1;
                "FAILED"
            } else if incidents > 0 {
                arm.with_incidents += 1;
                "completed_with_incidents"
            } else {
                arm.clean += 1;
                "clean"
            };
            detail.push(format!(
                "  [{class}] {id}: {outcome} (incidents={incidents}, active={})",
                report.active_names.len()
            ));
            all_events.extend(pruner.events().iter().cloned());
        }
        println!("arm {arm_name}:");
        for line in &detail {
            println!("{line}");
        }
        let saved = if arm.tokens_counterfactual > 0 {
            100.0 * (1.0 - arm.tokens_actual as f64 / arm.tokens_counterfactual as f64)
        } else {
            0.0
        };
        println!(
            "  totals: clean={} with_incidents={} failed={} wrong_prunes={} escalations={} fell_back_to_full={} tokens_actual={} tokens_full={} saved={:.1}%",
            arm.clean,
            arm.with_incidents,
            arm.failed,
            arm.wrong_prunes,
            arm.escalations,
            arm.fell_back,
            arm.tokens_actual,
            arm.tokens_counterfactual,
            saved
        );
        summary.insert(
            arm_name.to_string(),
            json!({
                "clean": arm.clean,
                "with_incidents": arm.with_incidents,
                "failed": arm.failed,
                "wrong_prunes": arm.wrong_prunes,
                "escalations": arm.escalations,
                "fell_back_to_full": arm.fell_back,
                "tokens_actual": arm.tokens_actual,
                "tokens_counterfactual": arm.tokens_counterfactual,
                "tokens_saved_pct": saved,
            }),
        );
    }
    // Control arm (arithmetic): full catalog always succeeds, cost =
    // full tokens × steps.
    let mut control_tokens = 0u64;
    for session in sessions {
        let steps = session["gold"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0)
            .max(1) as u64;
        control_tokens += full_tokens * steps;
    }
    println!(
        "arm full_catalog_control: sessions={} tokens={} (all succeed by construction)",
        sessions.len(),
        control_tokens
    );
    println!("first-gold Top-5 recall: {top5_hits}/{top5_total}");
    println!(
        "{}",
        json!({"summary": summary, "control_tokens": control_tokens})
    );
    if let Some(events_path) = arg(args, "--events") {
        let mut out = String::new();
        for e in &all_events {
            out.push_str(&serde_json::to_string(e).unwrap_or_default());
            out.push('\n');
        }
        if let Err(e) = std::fs::write(&events_path, out) {
            eprintln!("write {events_path}: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
