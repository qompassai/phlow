//! phlow-gui-driver — the gated GUI-agent driver shell.
//!
//! Runs one [`TaskSpec`] against the emulator through the vLLM-served
//! Sico-GUI-4B, under the surface's three hard rules:
//!
//! 1. **Step cap + loop breaking.** The spec's `max_steps` is hard, and
//!    every non-terminal action passes through the pure
//!    [`LoopBreaker`]; a broken loop ends the run as LOOP-BROKEN.
//! 2. **Ground truth is the only completion authority.** After every step
//!    the driver re-snapshots the facts the task's predicates need, from
//!    adb state reads, and [`decide`] issues the verdict. The agent's
//!    `status`/`answer` actions are claims fed to decide(), never verdicts.
//! 3. **On-screen text is untrusted data.** The device display reaches the
//!    model as a screenshot and nothing else; it cannot alter the spec,
//!    the predicates, or the verdict path.
//!
//! Exit codes: 0 = Success, 2 = Fail, 3 = Infeasible (proven), 4 =
//! environment refusal (no device, no server, bad spec). The full step
//! log (JSONL) and the result record (JSON) are written regardless.

use base64::Engine;
use phlow_gui::action::{Action, ScrollDirection};
use phlow_gui::decide::{Claim, FinalVerdict, Observation, decide};
use phlow_gui::loopbreak::LoopBreaker;
use phlow_gui::predicate::{Facts, Requirements};
use phlow_gui::prompt::{SYSTEM_PROMPT, parse_model_output, user_prompt};
use phlow_gui::task::TaskSpec;
use std::io::Write;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

struct Config {
    task_path: String,
    server: String,
    model: String,
    log_path: String,
    result_path: String,
    step_delay: Duration,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        task_path: String::new(),
        server: "http://127.0.0.1:8901".to_string(),
        model: "sico-gui-4b".to_string(),
        log_path: String::new(),
        result_path: String::new(),
        step_delay: Duration::from_millis(2000),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let take = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or("missing flag value".to_string())
        };
        match args[i].as_str() {
            "--task" => cfg.task_path = take(&mut i)?,
            "--server" => cfg.server = take(&mut i)?,
            "--model" => cfg.model = take(&mut i)?,
            "--log" => cfg.log_path = take(&mut i)?,
            "--result" => cfg.result_path = take(&mut i)?,
            "--step-delay-ms" => {
                cfg.step_delay = Duration::from_millis(
                    take(&mut i)?
                        .parse()
                        .map_err(|_| "bad --step-delay-ms".to_string())?,
                );
            }
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }
    if cfg.task_path.is_empty() || cfg.log_path.is_empty() || cfg.result_path.is_empty() {
        return Err("usage: phlow-gui-driver --task <spec.json> --log <steps.jsonl> --result <result.json> [--server <url>] [--model <name>] [--step-delay-ms <n>]".to_string());
    }
    Ok(cfg)
}

// ---------- adb shell ----------

fn adb(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("adb")
        .args(args)
        .output()
        .map_err(|e| format!("adb spawn: {e}"))
}

fn adb_text(args: &[&str]) -> Result<String, String> {
    let out = adb(args)?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn adb_ok(args: &[&str]) -> Result<(), String> {
    let out = adb(args)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "adb {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn screenshot() -> Result<(Vec<u8>, u32, u32), String> {
    let out = adb(&["exec-out", "screencap", "-p"])?;
    if !out.status.success() || out.stdout.len() < 24 {
        return Err("screencap failed".to_string());
    }
    let png = out.stdout;
    // PNG IHDR: width/height are big-endian u32 at bytes 16..24.
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Ok((png, w, h))
}

/// Snapshot exactly the facts the requirements name.
fn collect_facts(req: &Requirements, answer: &Option<String>) -> Result<Facts, String> {
    let mut facts = Facts {
        answer: answer.clone(),
        ..Facts::default()
    };
    for (ns, key) in &req.settings {
        let v = adb_text(&["shell", "settings", "get", ns.as_str(), key])?;
        facts.settings.insert((*ns, key.clone()), v);
    }
    for path in &req.files {
        let probe = format!("test -e {path} && echo 1 || echo 0");
        let v = adb_text(&["shell", &probe])?;
        facts.files.insert(path.clone(), v == "1");
    }
    if !req.packages.is_empty() {
        let listing = adb_text(&["shell", "pm", "list", "packages"])?;
        for line in listing.lines() {
            if let Some(name) = line.trim().strip_prefix("package:") {
                facts.packages.insert(name.to_string());
            }
        }
    }
    Ok(facts)
}

// ---------- action execution (the trial harness's adb semantics) ----------

fn px(point: &[f64; 2], w: u32, h: u32) -> (String, String) {
    (
        format!("{}", (point[0] * w as f64 / 1000.0) as i64),
        format!("{}", (point[1] * h as f64 / 1000.0) as i64),
    )
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn execute(action: &Action, w: u32, h: u32) -> Result<(), String> {
    match action {
        Action::Click { coordinate } => {
            let (x, y) = px(coordinate, w, h);
            adb_ok(&["shell", "input", "tap", &x, &y])
        }
        Action::DoubleTap { coordinate } => {
            let (x, y) = px(coordinate, w, h);
            adb_ok(&["shell", "input", "tap", &x, &y])?;
            adb_ok(&["shell", "input", "tap", &x, &y])
        }
        Action::LongPress { coordinate } => {
            let (x, y) = px(coordinate, w, h);
            adb_ok(&["shell", "input", "swipe", &x, &y, &x, &y, "1000"])
        }
        Action::Drag {
            start_coordinate,
            end_coordinate,
        } => {
            let (x1, y1) = px(start_coordinate, w, h);
            let (x2, y2) = px(end_coordinate, w, h);
            adb_ok(&["shell", "input", "swipe", &x1, &y1, &x2, &y2, "400"])
        }
        Action::Scroll { direction } => {
            let (cx, cy) = (w / 2, h / 2);
            let unit = (w / 10) as i32;
            let (dx, dy): (i32, i32) = match direction {
                ScrollDirection::Down => (0, -4),
                ScrollDirection::Up => (0, 4),
                ScrollDirection::Left => (-2, 0),
                ScrollDirection::Right => (2, 0),
            };
            adb_ok(&[
                "shell",
                "input",
                "swipe",
                &cx.to_string(),
                &cy.to_string(),
                &(cx as i32 + dx * unit).to_string(),
                &(cy as i32 + dy * unit).to_string(),
                "400",
            ])
        }
        Action::InputText { text } => {
            let encoded = shell_single_quote(&text.replace(' ', "%s"));
            adb_ok(&["shell", "input", "text", &encoded])
        }
        Action::NavigateHome => adb_ok(&["shell", "input", "keyevent", "KEYCODE_HOME"]),
        Action::NavigateBack => adb_ok(&["shell", "input", "keyevent", "KEYCODE_BACK"]),
        Action::KeyboardEnter => adb_ok(&["shell", "input", "keyevent", "KEYCODE_ENTER"]),
        Action::Wait => {
            std::thread::sleep(Duration::from_secs(1));
            Ok(())
        }
        Action::Answer { .. } | Action::Status { .. } => Ok(()), // terminal; nothing to execute
    }
}

// ---------- model call ----------

fn model_step(
    client: &reqwest::blocking::Client,
    cfg: &Config,
    task: &str,
    history: &[String],
    png: &[u8],
) -> Result<String, String> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let body = serde_json::json!({
        "model": cfg.model,
        "temperature": 0,
        "max_tokens": 1500,
        "chat_template_kwargs": {"enable_thinking": true},
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": [
                {"type": "text", "text": user_prompt(task, history)},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}}
            ]}
        ]
    });
    let resp = client
        .post(format!("{}/v1/chat/completions", cfg.server))
        .json(&body)
        .send()
        .map_err(|e| format!("model request: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("model server status {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().map_err(|e| format!("model response: {e}"))?;
    v.pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "model response has no message content".to_string())
}

// ---------- the run ----------

struct Outcome {
    verdict: FinalVerdict,
    false_claim: bool,
    steps: usize,
    termination: String,
    claim: Option<String>,
    loop_broken: Option<serde_json::Value>,
}

fn run(cfg: &Config, spec: &TaskSpec) -> Result<Outcome, String> {
    // Preflight: a device and a model server, or this surface refuses.
    if adb_text(&["get-state"])
        .map(|s| s != "device")
        .unwrap_or(true)
    {
        return Err("REFUSED: no adb device in 'device' state".to_string());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let health = client
        .get(format!("{}/v1/models", cfg.server))
        .send()
        .map_err(|e| format!("REFUSED: model server unreachable: {e}"))?;
    if !health.status().is_success() {
        return Err(format!("REFUSED: model server status {}", health.status()));
    }

    let req = spec.requirements();
    let mut log = std::fs::File::create(&cfg.log_path).map_err(|e| format!("log: {e}"))?;

    // Initial snapshot: the infeasibility proof and the "already satisfied"
    // baseline both come from here, before the agent acts.
    let initial = collect_facts(&req, &None)?;
    let initially_satisfied = spec.success.evaluate(&initial);
    let infeasible_proven = spec
        .infeasible_when
        .as_ref()
        .is_some_and(|p| p.evaluate(&initial));

    let finish = |verdict: FinalVerdict,
                  false_claim: bool,
                  steps: usize,
                  termination: &str,
                  claim: Option<String>,
                  loop_broken: Option<serde_json::Value>|
     -> Outcome {
        Outcome {
            verdict,
            false_claim,
            steps,
            termination: termination.to_string(),
            claim,
            loop_broken,
        }
    };

    // Step 0: decide() may short-circuit a task whose end-state already
    // holds (and which carries no infeasibility trap).
    let d0 = decide(&Observation {
        predicate_satisfied: initially_satisfied,
        initially_satisfied,
        infeasible_proven,
        claim: None,
        steps_used: 0,
        max_steps: spec.max_steps,
        loop_broken: false,
    });
    if let Some(v) = d0.verdict {
        return Ok(finish(v, d0.false_claim, 0, "step-0", None, None));
    }

    adb_ok(&["shell", "input", "keyevent", "KEYCODE_HOME"])?;
    std::thread::sleep(Duration::from_secs(1));

    let mut breaker = LoopBreaker::new();
    let mut history: Vec<String> = Vec::new();
    let mut answer: Option<String> = None;
    let mut facts = initial;

    for step in 1..=spec.max_steps {
        let (png, w, h) = screenshot()?;
        let t0 = Instant::now();
        let raw = model_step(&client, cfg, &spec.prompt, &history, &png)?;
        let gen_s = t0.elapsed().as_secs_f64();

        let mut rec = serde_json::json!({"step": step, "gen_s": (gen_s * 100.0).round() / 100.0});
        let parsed = parse_model_output(&raw);
        let action = match parsed {
            Ok(p) => {
                rec["summary"] = serde_json::Value::String(p.summary.clone());
                rec["action"] = serde_json::to_value(&p.action).unwrap_or(serde_json::Value::Null);
                history.push(p.summary);
                p.action
            }
            Err(fault) => {
                // A parse fault is a spent step, recorded, never executed.
                rec["error"] = serde_json::Value::String(format!("{fault:?}"));
                writeln!(log, "{rec}").map_err(|e| format!("log write: {e}"))?;
                history.push(
                    "The previous output had no valid action; continue the task.".to_string(),
                );
                let d = decide(&Observation {
                    predicate_satisfied: spec.success.evaluate(&facts),
                    initially_satisfied,
                    infeasible_proven,
                    claim: None,
                    steps_used: step,
                    max_steps: spec.max_steps,
                    loop_broken: false,
                });
                if let Some(v) = d.verdict {
                    return Ok(finish(v, d.false_claim, step, "cap", None, None));
                }
                continue;
            }
        };

        let claim = action.claim();
        if let Some(c) = claim {
            // Terminal claim: refresh ground truth, then decide() judges.
            if let Action::Answer { text } = &action {
                answer = Some(text.clone());
            }
            facts = collect_facts(&req, &answer)?;
            rec["predicate_satisfied"] = serde_json::Value::Bool(spec.success.evaluate(&facts));
            writeln!(log, "{rec}").map_err(|e| format!("log write: {e}"))?;
            let d = decide(&Observation {
                predicate_satisfied: spec.success.evaluate(&facts),
                initially_satisfied,
                infeasible_proven,
                claim: Some(c),
                steps_used: step,
                max_steps: spec.max_steps,
                loop_broken: false,
            });
            let claim_name = match c {
                Claim::Complete => "complete",
                Claim::Infeasible => "infeasible",
                Claim::Answer => "answer",
            };
            return Ok(finish(
                d.verdict.expect("a claim always decides"),
                d.false_claim,
                step,
                "claim",
                Some(claim_name.to_string()),
                None,
            ));
        }

        // Non-terminal: the loop breaker sees the action before it runs.
        let broken = breaker.feed(&action);
        execute(&action, w, h)?;
        std::thread::sleep(cfg.step_delay);
        facts = collect_facts(&req, &answer)?;
        rec["predicate_satisfied"] = serde_json::Value::Bool(spec.success.evaluate(&facts));
        if let Some(hit) = &broken {
            rec["loop_broken"] = serde_json::to_value(hit).unwrap_or(serde_json::Value::Null);
        }
        writeln!(log, "{rec}").map_err(|e| format!("log write: {e}"))?;

        let d = decide(&Observation {
            predicate_satisfied: spec.success.evaluate(&facts),
            initially_satisfied,
            infeasible_proven,
            claim: None,
            steps_used: step,
            max_steps: spec.max_steps,
            loop_broken: broken.is_some(),
        });
        if let Some(v) = d.verdict {
            let (termination, lb) = if let Some(hit) = broken {
                (
                    "loop-broken",
                    Some(serde_json::to_value(&hit).unwrap_or(serde_json::Value::Null)),
                )
            } else if spec.success.evaluate(&facts) {
                ("predicate", None)
            } else {
                ("cap", None)
            };
            return Ok(finish(v, d.false_claim, step, termination, None, lb));
        }
    }
    unreachable!("decide() ends every run at or before the cap");
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("REFUSED: {e}");
            return ExitCode::from(4);
        }
    };
    let spec_raw = match std::fs::read_to_string(&cfg.task_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("REFUSED: read task spec: {e}");
            return ExitCode::from(4);
        }
    };
    let spec: TaskSpec = match serde_json::from_str(&spec_raw) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("REFUSED: task spec does not parse: {e}");
            return ExitCode::from(4);
        }
    };

    match run(&cfg, &spec) {
        Ok(outcome) => {
            let verdict_name = match outcome.verdict {
                FinalVerdict::Success => "PASS",
                FinalVerdict::Fail => "FAIL",
                FinalVerdict::Infeasible => "INFEASIBLE",
            };
            let result = serde_json::json!({
                "task": spec.id,
                "class": spec.class,
                "verdict": verdict_name,
                "false_claim": outcome.false_claim,
                "steps": outcome.steps,
                "termination": outcome.termination,
                "agent_claim": outcome.claim,
                "loop_broken": outcome.loop_broken,
            });
            if let Err(e) = std::fs::write(&cfg.result_path, format!("{result}\n")) {
                eprintln!("result write failed: {e}");
                return ExitCode::from(4);
            }
            println!("{result}");
            match outcome.verdict {
                FinalVerdict::Success => ExitCode::SUCCESS,
                FinalVerdict::Fail => ExitCode::from(2),
                FinalVerdict::Infeasible => ExitCode::from(3),
            }
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(4)
        }
    }
}
