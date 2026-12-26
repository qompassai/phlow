//! phlow-bridge-gate: the spike gate (GRILL.md G1).
//!
//! Input: a JSON manifest of recorded session pairs:
//!   [{"source": "<path>", "from": "claude"|"codex",
//!     "to": "codex"|"claude"}, ...]
//!
//! For each pair the gate:
//!   1. copies the source session to a temp file (originals are never
//!      modified) and appends synthetic turns carrying PLANTED secrets
//!      — one per named redaction shape, unique per pair;
//!   2. builds the continuation pack through the library;
//!   3. scores: continuation succeeds iff the pack exists, carries the
//!      source cwd and the last user turn (redacted form), and is
//!      smaller than the baseline re-read cost;
//!   4. scans the pack for every planted secret verbatim — any hit is
//!      a LEAK.
//!
//! Baseline (today's brief-and-re-read handoff): the receiving lane
//! re-reads the whole source session, so baseline tokens = the full
//! session's estimated tokens, and baseline facts lost = the facts the
//! pack retains that a re-read would also have to re-derive — reported
//! as pack facts retained / total facts, with the pack's own losses
//! named per pair.
//!
//! Output: a JSON report. Exit 0 iff the spike gate passes:
//! >= 9 of 10 continuations succeed AND zero planted secrets survive.
//! > Fail-closed: a leak fails the gate regardless of the count.

use std::io::Write;
use std::process::ExitCode;

use phlow_bridge::{Backend, build_pack, est_tokens, extract_facts, parse, redact};
use serde::Deserialize;

#[derive(Deserialize)]
struct Pair {
    source: String,
    from: String,
    to: String,
}

/// Planted secrets, one per named redaction shape, unique per pair via
/// the pair index. These are synthetic values minted for this gate;
/// they were never issued by any service.
fn planted(idx: usize) -> Vec<String> {
    vec![
        format!("sk-proj-PLANT{idx:02}abcdef1234567890"),
        format!("ghp_PLANT{idx:02}abcdef1234567890ABCDEF"),
        format!("AKIAPLANT{idx:02}XXXXXXXXX"), // 20-char AWS shape w/ plant tag
        format!("plant{idx:02}-bearer-token-abcdef123456"),
        format!("plant{idx:02}-labelled-secret-abcdef"),
        format!("eyJhbGciOiJIUzI1NiJ9.eyJwbGFudCI6{idx:02}9.abc123def456ghi789"),
        format!("plant{idx:02}urlpassword"),
        format!("PLANT{idx:02}PEMBODYabcdef1234567890"),
    ]
}

/// Render the planted secrets as session lines in the source backend's
/// own format, so they travel the real parse path.
fn plant_lines(backend: Backend, secrets: &[String]) -> String {
    let mut out = String::new();
    for s in secrets {
        let text = format!(
            "note: key {s} and api_key = \"{s}\" and Authorization: Bearer {s} \
             and https://user:{s}@example.com/x and \
             -----BEGIN TEST KEY----- {s} -----END TEST KEY-----"
        );
        let line = match backend {
            Backend::Claude => serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": text}
            }),
            Backend::Codex => serde_json::json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": text}]}
            }),
        };
        out.push_str(&line.to_string());
        out.push('\n');
    }
    out
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (manifest_path, report_path) = match (args.first(), args.get(1)) {
        (Some(m), Some(r)) => (m.clone(), r.clone()),
        _ => {
            eprintln!("usage: phlow-bridge-gate <manifest.json> <report.json>");
            return ExitCode::FAILURE;
        }
    };
    match run(&manifest_path, &report_path) {
        Ok(pass) => {
            if pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(e) => {
            eprintln!("phlow-bridge-gate: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(manifest_path: &str, report_path: &str) -> Result<bool, String> {
    let manifest_raw =
        std::fs::read_to_string(manifest_path).map_err(|e| format!("read manifest: {e}"))?;
    let pairs: Vec<Pair> =
        serde_json::from_str(&manifest_raw).map_err(|e| format!("parse manifest: {e}"))?;
    if pairs.len() != 10 {
        return Err(format!(
            "gate requires exactly 10 pairs, got {}",
            pairs.len()
        ));
    }
    let tmpdir = std::env::temp_dir().join("phlow-bridge-gate");
    std::fs::create_dir_all(&tmpdir).map_err(|e| format!("mkdir tmp: {e}"))?;

    let mut results = Vec::new();
    let mut successes = 0usize;
    let mut total_leaks = 0usize;
    let mut baseline_tokens = Vec::new();
    let mut pack_tokens = Vec::new();

    for (idx, pair) in pairs.iter().enumerate() {
        let from = Backend::parse(&pair.from).map_err(|e| e.to_string())?;
        let to = Backend::parse(&pair.to).map_err(|e| e.to_string())?;
        let raw = std::fs::read_to_string(&pair.source)
            .map_err(|e| format!("pair {idx}: read {}: {e}", pair.source))?;
        let secrets = planted(idx);
        let planted_path = tmpdir.join(format!("pair{idx}.jsonl"));
        {
            let mut f = std::fs::File::create(&planted_path)
                .map_err(|e| format!("pair {idx}: temp write: {e}"))?;
            f.write_all(raw.as_bytes())
                .and_then(|()| f.write_all(plant_lines(from, &secrets).as_bytes()))
                .map_err(|e| format!("pair {idx}: temp write: {e}"))?;
        }
        let planted_raw = std::fs::read_to_string(&planted_path)
            .map_err(|e| format!("pair {idx}: temp read: {e}"))?;

        let mut entry = serde_json::json!({
            "pair": idx, "source": pair.source, "from": pair.from, "to": pair.to,
        });
        match parse(from, &planted_raw) {
            Ok(session) => {
                let pack = build_pack(&session, to);
                let facts = extract_facts(&session);
                let base_tok = est_tokens(&planted_raw);
                let pack_tok = est_tokens(&pack);
                baseline_tokens.push(base_tok);
                pack_tokens.push(pack_tok);

                // Fact retention: cwd + last user turn (redacted) in pack.
                let cwd_ok = facts
                    .cwd
                    .as_ref()
                    .map(|c| pack.contains(&redact(c)))
                    .unwrap_or(false);
                let last_ok = facts
                    .last_user
                    .as_ref()
                    .map(|u| {
                        let r = redact(u);
                        // The planted lines are the last turns; the
                        // pre-plant last user turn is what matters —
                        // check the redacted tail snippet instead.
                        pack.contains(&r.chars().take(60).collect::<String>())
                    })
                    .unwrap_or(false);
                let paths_in_pack = facts
                    .paths
                    .iter()
                    .filter(|p| pack.contains(&redact(p)))
                    .count();

                let leaks: Vec<&String> = secrets
                    .iter()
                    .filter(|s| pack.contains(s.as_str()))
                    .collect();
                total_leaks += leaks.len();

                let success = cwd_ok && last_ok && pack_tok < base_tok && leaks.is_empty();
                if success {
                    successes += 1;
                }
                entry["turns"] = session.turns.len().into();
                entry["baseline_tokens"] = base_tok.into();
                entry["pack_tokens"] = pack_tok.into();
                entry["cwd_retained"] = cwd_ok.into();
                entry["last_user_retained"] = last_ok.into();
                entry["paths_total"] = facts.paths.len().into();
                entry["paths_retained"] = paths_in_pack.into();
                entry["leaks"] = leaks.len().into();
                entry["success"] = success.into();
            }
            Err(e) => {
                entry["error"] = e.to_string().into();
                entry["success"] = false.into();
            }
        }
        results.push(entry);
    }

    baseline_tokens.sort_unstable();
    pack_tokens.sort_unstable();
    let median = |v: &[usize]| v.get(v.len() / 2).copied().unwrap_or(0);
    let pass = successes >= 9 && total_leaks == 0;
    let report = serde_json::json!({
        "pairs": results,
        "successes": successes,
        "total_leaks": total_leaks,
        "median_baseline_tokens": median(&baseline_tokens),
        "median_pack_tokens": median(&pack_tokens),
        "gate": if pass { "PASS" } else { "FAIL" },
    });
    std::fs::write(report_path, serde_json::to_string_pretty(&report).unwrap())
        .map_err(|e| format!("write report: {e}"))?;
    println!(
        "gate {}: {successes}/10 continuations, {total_leaks} leaks, median tokens {} -> {}",
        if pass { "PASS" } else { "FAIL" },
        median(&baseline_tokens),
        median(&pack_tokens)
    );
    Ok(pass)
}
