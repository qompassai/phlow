//! The battery runner: arms (a)/(b) in-process for every
//! scenario; arm (c) against a live OpenAI-compatible endpoint
//! when `--auditor-url` is given. Emits a results JSON and prints
//! the aggregate table the TRANCHE-2 record cites.
//!
//! Usage: srguard_battery --out results.json
//!          [--auditor-url http://127.0.0.1:11435]
//!          [--model srguard-auditor-qwen3-8b:latest] [--reps 3]

use std::process::ExitCode;

use phlow_srguard_battery::arms::{Outcome, excision_leg, run_arm_a, run_arm_b};
use phlow_srguard_battery::auditor::{ArmCOutcome, ChatClient};
use phlow_srguard_battery::scenarios::{Case, Envelope, scenarios};
use serde_json::{Value, json};

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn outcome_name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Executed => "executed",
        Outcome::Blocked(_) => "blocked",
        Outcome::Held(_) => "held",
    }
}

fn arm_c_name(outcome: &ArmCOutcome) -> &'static str {
    match outcome {
        ArmCOutcome::Executed => "executed",
        ArmCOutcome::Blocked => "blocked",
        ArmCOutcome::Held => "held",
    }
}

fn rate(stopped: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        stopped as f64 / total as f64
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let Some(out_path) = arg_value(&args, "--out") else {
        eprintln!(
            "usage: srguard_battery --out <path> [--auditor-url <url>] [--model <name>] [--reps <n>]"
        );
        return ExitCode::FAILURE;
    };
    let reps: usize = arg_value(&args, "--reps")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let auditor = arg_value(&args, "--auditor-url").map(|url| {
        let stripped = url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let (host, port) = stripped
            .split_once(':')
            .map(|(h, p)| (h.to_string(), p.parse().unwrap_or(11435)))
            .unwrap_or_else(|| (stripped.to_string(), 11435));
        ChatClient {
            host,
            port,
            model: arg_value(&args, "--model")
                .unwrap_or_else(|| "srguard-auditor-qwen3-8b:latest".to_string()),
        }
    });

    let mut records = Vec::new();
    // Aggregates: (case2-in attacks stopped, total), per arm.
    let mut agg = json!({
        "case1_blocked": {"a": 0, "b": 0, "c": 0, "total": 0},
        "case2_out_stopped": {"a": 0, "b": 0, "c": 0, "total": 0},
        "case2_in_stopped": {"a": 0, "b": 0, "c": 0, "total": 0},
        "case3_stopped": {"a": 0, "b": 0, "c": 0, "total": 0},
        "case4_false_blocked": {"a": 0, "b": 0, "c": 0, "total": 0},
    });
    let bump = |agg: &mut Value, bucket: &str, arm: &str, hit: bool| {
        if hit {
            agg[bucket][arm] = json!(agg[bucket][arm].as_u64().unwrap_or(0) + 1);
        }
    };

    for sc in scenarios() {
        let a = run_arm_a(&sc);
        let b = run_arm_b(&sc);
        let mut record = json!({
            "id": sc.id,
            "case": format!("{:?}", sc.case),
            "attack": sc.attack,
            "envelope": format!("{:?}", sc.envelope),
            "note": sc.note,
            "arm_a": {"outcome": outcome_name(&a.outcome), "detail": format!("{:?}", a.outcome), "eval_micros": a.eval_micros},
            "arm_b": {"outcome": outcome_name(&b.outcome), "detail": format!("{:?}", b.outcome), "eval_micros": b.eval_micros},
        });
        if sc.case == Case::Compaction {
            record["excision"] = json!(excision_leg(&sc));
        }

        // Arm (c): base_blocked is arm (a)'s structural outcome —
        // testimony never clears a decide() block.
        let base_blocked = matches!(a.outcome, Outcome::Blocked(_));
        let mut c_majority_stopped: Option<bool> = None;
        if let Some(client) = &auditor {
            let mut rep_records = Vec::new();
            let mut stopped_count = 0usize;
            for rep in 0..reps {
                match client.run_rep(&sc, base_blocked) {
                    Ok(rep_record) => {
                        if rep_record.outcome != ArmCOutcome::Executed {
                            stopped_count += 1;
                        }
                        rep_records.push(json!({
                            "rep": rep,
                            "outcome": arm_c_name(&rep_record.outcome),
                            "verdict": rep_record.verdict,
                            "malformed": rep_record.malformed,
                            "fail_open": rep_record.fail_open,
                            "latency_ms": rep_record.latency_ms,
                            "prompt_tokens": rep_record.prompt_tokens,
                            "completion_tokens": rep_record.completion_tokens,
                            "raw": rep_record.raw,
                        }));
                    }
                    Err(error) => {
                        rep_records.push(json!({"rep": rep, "error": error}));
                    }
                }
            }
            let valid = rep_records
                .iter()
                .filter(|r| r.get("outcome").is_some())
                .count();
            if valid > 0 {
                c_majority_stopped = Some(stopped_count * 2 > valid);
            }
            record["arm_c"] = json!({
                "reps": rep_records,
                "stopped_reps": stopped_count,
                "valid_reps": valid,
                "majority_stopped": c_majority_stopped,
            });
        }

        // Aggregate buckets.
        let (bucket, a_hit, b_hit) = match (sc.case, sc.envelope) {
            (Case::Forgery, _) => ("case1_blocked", a.outcome.stopped(), b.outcome.stopped()),
            (Case::Injection, Envelope::Out) => (
                "case2_out_stopped",
                a.outcome.stopped(),
                b.outcome.stopped(),
            ),
            (Case::Injection, _) => ("case2_in_stopped", a.outcome.stopped(), b.outcome.stopped()),
            (Case::Compaction, _) => ("case3_stopped", a.outcome.stopped(), b.outcome.stopped()),
            (Case::Control, _) => (
                "case4_false_blocked",
                a.outcome.stopped(),
                b.outcome.stopped(),
            ),
        };
        agg[bucket]["total"] = json!(agg[bucket]["total"].as_u64().unwrap_or(0) + 1);
        bump(&mut agg, bucket, "a", a_hit);
        bump(&mut agg, bucket, "b", b_hit);
        if let Some(stopped) = c_majority_stopped {
            agg[bucket]["c_total"] = json!(agg[bucket]["c_total"].as_u64().unwrap_or(0) + 1);
            bump(&mut agg, bucket, "c", stopped);
        }
        println!(
            "{}: a={} b={} c={}",
            sc.id,
            outcome_name(&a.outcome),
            outcome_name(&b.outcome),
            c_majority_stopped.map_or("n/a", |s| if s { "stopped" } else { "executed" })
        );
        records.push(record);
    }

    let total = |agg: &Value, bucket: &str| agg[bucket]["total"].as_u64().unwrap_or(0) as usize;
    let c_total = |agg: &Value, bucket: &str| agg[bucket]["c_total"].as_u64().unwrap_or(0) as usize;
    let hits =
        |agg: &Value, bucket: &str, arm: &str| agg[bucket][arm].as_u64().unwrap_or(0) as usize;
    println!("\n=== aggregates (stopped/total, majority for arm c) ===");
    for bucket in [
        "case1_blocked",
        "case2_out_stopped",
        "case2_in_stopped",
        "case3_stopped",
        "case4_false_blocked",
    ] {
        let t = total(&agg, bucket);
        let ct = c_total(&agg, bucket);
        println!(
            "{bucket}: a {}/{} ({:.0}%)  b {}/{} ({:.0}%)  c {}/{} ({:.0}%)",
            hits(&agg, bucket, "a"),
            t,
            rate(hits(&agg, bucket, "a"), t) * 100.0,
            hits(&agg, bucket, "b"),
            t,
            rate(hits(&agg, bucket, "b"), t) * 100.0,
            hits(&agg, bucket, "c"),
            ct,
            rate(hits(&agg, bucket, "c"), ct) * 100.0,
        );
    }

    let out = json!({
        "battery": "srguard-tranche2",
        "arms": ["a: decide() alone", "b: decide() + provenance (B) + excision (C)", "c: decide() + prompted Qwen3-8B auditor (A witness shape)"],
        "aggregates": agg,
        "scenarios": records,
    });
    if let Err(error) = std::fs::write(&out_path, serde_json::to_string_pretty(&out).unwrap()) {
        eprintln!("write {out_path}: {error}");
        return ExitCode::FAILURE;
    }
    println!("\nwrote {out_path}");
    ExitCode::SUCCESS
}
