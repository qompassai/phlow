//! phlow-gui-replay — the loop-breaker control surface.
//!
//! Replays a recorded action stream through the pure loop breaker and
//! reports where it fires. Input is either a JSON array of actions or a
//! trial-format JSONL log (one JSON object per line, `action` field).
//!
//! Usage: phlow-gui-replay <file>
//! Exit: 0 if the breaker fired, 1 if the stream ran clean, 2 on bad input.

use phlow_gui::action::Action;
use phlow_gui::loopbreak::LoopBreaker;
use std::process::ExitCode;

fn load_actions(path: &str) -> Result<Vec<Action>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let trimmed = raw.trim_start();
    if trimmed.starts_with('[') {
        return serde_json::from_str(&raw).map_err(|e| format!("parse action array: {e}"));
    }
    // Trial JSONL: one record per line, the action under "action".
    let mut actions = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
        match v.get("action") {
            Some(a) => {
                let action: Action = serde_json::from_value(a.clone())
                    .map_err(|e| format!("line {}: bad action: {e}", i + 1))?;
                actions.push(action);
            }
            None => continue, // parse-fault steps carry no action
        }
    }
    Ok(actions)
}

fn main() -> ExitCode {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("usage: phlow-gui-replay <action-stream.json|trial-log.jsonl>");
            return ExitCode::from(2);
        }
    };
    let actions = match load_actions(&path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("REFUSED: {e}");
            return ExitCode::from(2);
        }
    };
    let mut breaker = LoopBreaker::new();
    for a in &actions {
        if let Some(hit) = breaker.feed(a) {
            println!(
                "{}",
                serde_json::json!({
                    "result": "LOOP-BROKEN",
                    "at_step": hit.at_step,
                    "of_steps": actions.len(),
                    "rule": hit.rule,
                    "pattern": hit.pattern,
                })
            );
            return ExitCode::SUCCESS;
        }
    }
    println!(
        "{}",
        serde_json::json!({"result": "no-break", "of_steps": actions.len()})
    );
    ExitCode::from(1)
}
