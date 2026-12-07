//! phlow-gui-driver — the gated GUI-agent driver shell.
//!
//! Runs one [`TaskSpec`] against the emulator through the vLLM-served
//! Sico-GUI-4B, under the surface's hard rules:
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
//! 4. **Assists are declared, bounded, and measured.** When the spec
//!    declares an assist policy ([`phlow_gui::assist`]), the model may
//!    invoke a declared assist by id; the driver executes the composite
//!    mechanically — the drag/tap is computed from the driver's own
//!    read-back and the UI hierarchy, never from model geometry or
//!    screen content — and records the invocation, every sub-step, and
//!    the outcome in the step log's assist envelope and the result
//!    record's assist ledger. An assist never issues a verdict:
//!    decide() judges the end-state after it, as after any action.
//!    Undeclared or ablated invocations are refused by name, never
//!    executed; budget exhaustion terminates the run as
//!    FAIL/assist-budget. `--no-assists` runs any assisted spec with
//!    the gate refusing every invocation — the unassisted ablation.
//!    Every result record carries its scoring label: assisted runs are
//!    a *system* metric, unassisted runs the *model* metric.
//!
//! Exit codes: 0 = Success, 2 = Fail, 3 = Infeasible (proven), 4 =
//! environment refusal (no device, no server, bad spec — including a
//! spec fault refused at load, before any device contact). The full
//! step log (JSONL) and the result record (JSON) are written
//! regardless.

use base64::Engine;
use phlow_gui::action::{Action, ScrollDirection};
use phlow_gui::assist::{
    Admission, AssistGate, AssistKind, AssistLedger, AssistOutcome, DeclaredAssist, LedgerEntry,
    evaluate_outcome,
};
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
    /// Run the spec with assists disabled (the unassisted ablation).
    no_assists: bool,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        task_path: String::new(),
        server: "http://127.0.0.1:8901".to_string(),
        model: "sico-gui-4b".to_string(),
        log_path: String::new(),
        result_path: String::new(),
        step_delay: Duration::from_millis(2000),
        no_assists: false,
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
            "--no-assists" => cfg.no_assists = true,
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
        return Err("usage: phlow-gui-driver --task <spec.json> --log <steps.jsonl> --result <result.json> [--server <url>] [--model <name>] [--step-delay-ms <n>] [--no-assists]".to_string());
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
        Action::AssistSliderSet { .. } | Action::AssistToggleSet { .. } => {
            // Assists never pass through the atomic executor: they run
            // through execute_assist under the assist gate, or not at all.
            Err("assist action reached the atomic executor".to_string())
        }
    }
}

// ---------- assist execution (driver composites) ----------

/// The sub-step stream of one assist invocation, bounded by the
/// declared `max_substeps`. Every driver operation inside an assist —
/// each read-back, each UI-hierarchy locate, each drag or tap — is one
/// recorded sub-step, and the bound is checked *before* the operation
/// runs: an invocation can never perform, or record, more sub-steps
/// than the spec declared (ASSIST-DESIGN-STUDY.md §2.2).
struct SubSteps {
    items: Vec<serde_json::Value>,
    bound: usize,
}

impl SubSteps {
    fn new(bound: usize) -> Self {
        SubSteps {
            items: Vec::new(),
            bound,
        }
    }
    fn has_room(&self) -> bool {
        self.items.len() < self.bound
    }
    fn push(&mut self, op: serde_json::Value) {
        debug_assert!(self.has_room());
        self.items.push(op);
    }
}

/// Read the assist's own settings key back. `Ok(None)` means the
/// sub-step bound was already spent, so the read did not happen.
fn assist_read(decl: &DeclaredAssist, subs: &mut SubSteps) -> Result<Option<String>, String> {
    if !subs.has_room() {
        return Ok(None);
    }
    let v = adb_text(&["shell", "settings", "get", decl.ns.as_str(), &decl.key])?;
    subs.push(serde_json::json!({
        "op": "read_back",
        "ns": decl.ns.as_str(),
        "key": decl.key,
        "value": v,
    }));
    Ok(Some(v))
}

/// Parse `[x1,y1][x2,y2]` bounds out of a uiautomator dump fragment.
fn parse_bounds(s: &str) -> Option<[i64; 4]> {
    let mut nums: Vec<i64> = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() || (c == '-' && cur.is_empty()) {
            cur.push(c);
        } else if !cur.is_empty() {
            nums.push(cur.parse().ok()?);
            cur.clear();
        }
    }
    if !cur.is_empty() {
        nums.push(cur.parse().ok()?);
    }
    if nums.len() == 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

/// All on-screen bounds of widgets of one class, from the UI
/// hierarchy. The hierarchy is the driver's own perception channel —
/// it locates the declared control; it never supplies parameters
/// (the target, the key, and the bounds all come from the spec).
fn find_widget_bounds(xml: &str, class: &str) -> Vec<[i64; 4]> {
    let needle = format!("class=\"{class}\"");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find(&needle) {
        let after = &rest[pos + needle.len()..];
        if let Some(bpos) = after.find("bounds=\"") {
            let frag = &after[bpos + 8..];
            let parsed = frag.find('"').and_then(|end| parse_bounds(&frag[..end]));
            if let Some(b) = parsed {
                out.push(b);
            }
        }
        rest = after;
    }
    out
}

/// Locate every widget of `class` on the current screen (one
/// sub-step). `Ok(None)` means the bound was already spent.
fn assist_locate(class: &str, subs: &mut SubSteps) -> Result<Option<Vec<[i64; 4]>>, String> {
    if !subs.has_room() {
        return Ok(None);
    }
    adb_ok(&["shell", "uiautomator", "dump", "/sdcard/phlow-gui-ui.xml"])?;
    let xml = adb_text(&["exec-out", "cat", "/sdcard/phlow-gui-ui.xml"])?;
    let bounds = find_widget_bounds(&xml, class);
    subs.push(serde_json::json!({
        "op": "locate",
        "widget": class,
        "found": bounds.len(),
        "bounds": bounds.first(),
    }));
    Ok(Some(bounds))
}

/// `slider_set`: read the value, drag the on-screen SeekBar by the
/// value delta's share of its track (relative travel, computed from
/// the read-back — so a constant thumb-offset error cancels), read
/// back, and adjust until the read-back equals the target or the
/// sub-step bound is spent. Exactly one SeekBar must be on screen;
/// zero or several is a recorded miss, not a guess.
fn assist_slider(
    decl: &DeclaredAssist,
) -> Result<(Vec<serde_json::Value>, Option<String>), String> {
    let mut subs = SubSteps::new(decl.max_substeps);
    let target = decl
        .target_value
        .expect("a slider assist declares a target value");
    let (min, max) = decl.range.expect("a slider assist declares a range");
    let mut achieved: Option<String> = None;
    let Some(raw) = assist_read(decl, &mut subs)? else {
        return Ok((subs.items, achieved));
    };
    achieved = Some(raw.clone());
    let mut current: Option<i64> = raw.trim().parse().ok();
    while current != Some(target) {
        let Some(cur) = current else { break }; // unreadable value: no drag can be computed
        let Some(bounds) = assist_locate("android.widget.SeekBar", &mut subs)? else {
            break;
        };
        if bounds.len() != 1 {
            break; // absent or ambiguous — the locate sub-step is the record
        }
        let [l, t, r, b] = bounds[0];
        let y = (t + b) / 2;
        let span = (max - min) as f64;
        let width = (r - l) as f64;
        let from_x = l + ((cur - min) as f64 / span * width) as i64;
        let dx = ((target - cur) as f64 / span * width) as i64;
        if !subs.has_room() {
            break;
        }
        subs.push(serde_json::json!({
            "op": "drag",
            "from": [from_x, y],
            "to": [from_x + dx, y],
        }));
        adb_ok(&[
            "shell",
            "input",
            "swipe",
            &from_x.to_string(),
            &y.to_string(),
            &(from_x + dx).to_string(),
            &y.to_string(),
            "600",
        ])?;
        std::thread::sleep(Duration::from_millis(900));
        let Some(raw) = assist_read(decl, &mut subs)? else {
            break;
        };
        achieved = Some(raw.clone());
        current = raw.trim().parse().ok();
    }
    Ok((subs.items, achieved))
}

/// `toggle_set`: read the state; if it is not the declared state, tap
/// the screen's one Switch and read back, within the sub-step bound.
/// Zero or several Switches is a recorded miss, not a guess.
fn assist_toggle(
    decl: &DeclaredAssist,
) -> Result<(Vec<serde_json::Value>, Option<String>), String> {
    let mut subs = SubSteps::new(decl.max_substeps);
    let mut achieved: Option<String> = None;
    let Some(raw) = assist_read(decl, &mut subs)? else {
        return Ok((subs.items, achieved));
    };
    achieved = Some(raw.clone());
    let mut current = raw;
    while current.trim() != decl.target_readback {
        let Some(bounds) = assist_locate("android.widget.Switch", &mut subs)? else {
            break;
        };
        if bounds.len() != 1 {
            break; // absent or ambiguous — the locate sub-step is the record
        }
        let [l, t, r, b] = bounds[0];
        let (cx, cy) = ((l + r) / 2, (t + b) / 2);
        if !subs.has_room() {
            break;
        }
        subs.push(serde_json::json!({"op": "tap", "at": [cx, cy]}));
        adb_ok(&["shell", "input", "tap", &cx.to_string(), &cy.to_string()])?;
        std::thread::sleep(Duration::from_millis(900));
        let Some(raw) = assist_read(decl, &mut subs)? else {
            break;
        };
        achieved = Some(raw.clone());
        current = raw;
    }
    Ok((subs.items, achieved))
}

/// Execute one admitted assist. Returns its sub-step stream and the
/// last internal read-back of its key. The outcome is judged by the
/// caller over the post-step Facts snapshot, not here.
fn execute_assist(
    decl: &DeclaredAssist,
) -> Result<(Vec<serde_json::Value>, Option<String>), String> {
    match decl.kind {
        AssistKind::SliderSet => assist_slider(decl),
        AssistKind::ToggleSet => assist_toggle(decl),
    }
}

/// The assist invocation an action carries, if it is one.
fn assist_invocation(action: &Action) -> Option<(AssistKind, String)> {
    match action {
        Action::AssistSliderSet { assist } => Some((AssistKind::SliderSet, assist.clone())),
        Action::AssistToggleSet { assist } => Some((AssistKind::ToggleSet, assist.clone())),
        _ => None,
    }
}

/// The scoring label every result record carries (measurement package
/// (ii)): assisted runs are a *system* metric, unassisted runs the
/// headline *model* metric. The two are never pooled.
fn scoring_json(spec: &TaskSpec, cfg: &Config, gate: &AssistGate) -> serde_json::Value {
    let assisted = gate.assisted_mode();
    serde_json::json!({
        "mode": if assisted { "assisted" } else { "unassisted" },
        "metric_class": if assisted { "system" } else { "model" },
        "ablation": cfg.no_assists && spec.assist_policy.is_some(),
    })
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
    assists: serde_json::Value,
    scoring: serde_json::Value,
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

    // The assist gate and ledger exist from step 0, so every finish —
    // including the short-circuit — carries the ledger and the
    // scoring label.
    let mut gate = AssistGate::new(spec.assist_policy.clone(), cfg.no_assists);
    let mut ledger = AssistLedger::default();
    let scoring = scoring_json(spec, cfg, &gate);

    let finish = |verdict: FinalVerdict,
                  false_claim: bool,
                  steps: usize,
                  termination: &str,
                  claim: Option<String>,
                  loop_broken: Option<serde_json::Value>,
                  assists: serde_json::Value|
     -> Outcome {
        Outcome {
            verdict,
            false_claim,
            steps,
            termination: termination.to_string(),
            claim,
            loop_broken,
            assists,
            scoring: scoring.clone(),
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
        assist_budget_exhausted: false,
    });
    if let Some(v) = d0.verdict {
        return Ok(finish(
            v,
            d0.false_claim,
            0,
            "step-0",
            None,
            None,
            ledger.to_json(&gate),
        ));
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
                    assist_budget_exhausted: false,
                });
                if let Some(v) = d.verdict {
                    return Ok(finish(
                        v,
                        d.false_claim,
                        step,
                        "cap",
                        None,
                        None,
                        ledger.to_json(&gate),
                    ));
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
                assist_budget_exhausted: false,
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
                ledger.to_json(&gate),
            ));
        }

        // Assist invocation: the gate judges it before anything runs.
        if let Some((kind, assist_id)) = assist_invocation(&action) {
            match gate.admit(kind, &assist_id) {
                Admission::Refused(reason) => {
                    // Recorded by name, never executed; the run
                    // continues under the ordinary rules.
                    ledger.record(LedgerEntry {
                        id: assist_id.clone(),
                        kind,
                        outcome: AssistOutcome::Refused,
                        target: String::new(),
                        achieved: None,
                        sub_steps: 0,
                    });
                    rec["assist_refused"] = serde_json::Value::String(reason);
                    writeln!(log, "{rec}").map_err(|e| format!("log write: {e}"))?;
                    let d = decide(&Observation {
                        predicate_satisfied: spec.success.evaluate(&facts),
                        initially_satisfied,
                        infeasible_proven,
                        claim: None,
                        steps_used: step,
                        max_steps: spec.max_steps,
                        loop_broken: false,
                        assist_budget_exhausted: false,
                    });
                    if let Some(v) = d.verdict {
                        return Ok(finish(
                            v,
                            d.false_claim,
                            step,
                            "cap",
                            None,
                            None,
                            ledger.to_json(&gate),
                        ));
                    }
                    continue;
                }
                Admission::BudgetExhausted(reason) => {
                    // The invocation is refused and the run terminates
                    // as FAIL/assist-budget, through decide().
                    rec["assist_refused"] = serde_json::Value::String(reason);
                    writeln!(log, "{rec}").map_err(|e| format!("log write: {e}"))?;
                    let d = decide(&Observation {
                        predicate_satisfied: spec.success.evaluate(&facts),
                        initially_satisfied,
                        infeasible_proven,
                        claim: None,
                        steps_used: step,
                        max_steps: spec.max_steps,
                        loop_broken: false,
                        assist_budget_exhausted: true,
                    });
                    return Ok(finish(
                        d.verdict.unwrap_or(FinalVerdict::Fail),
                        d.false_claim,
                        step,
                        "assist-budget",
                        None,
                        None,
                        ledger.to_json(&gate),
                    ));
                }
                Admission::Admitted(decl) => {
                    // The breaker sees the invocation in the model's
                    // canonical stream before the composite runs, as
                    // with any action; the sub-steps are the driver's
                    // and are recorded in the envelope, not fed.
                    let broken = breaker.feed(&action);
                    let (sub_steps, _internal) = execute_assist(&decl)?;
                    std::thread::sleep(cfg.step_delay);
                    facts = collect_facts(&req, &answer)?;
                    let outcome = evaluate_outcome(&decl, &facts);
                    let achieved = facts.settings.get(&(decl.ns, decl.key.clone())).cloned();
                    let sub_step_count = sub_steps.len();
                    ledger.record(LedgerEntry {
                        id: decl.id.clone(),
                        kind: decl.kind,
                        outcome,
                        target: decl.target_readback.clone(),
                        achieved,
                        sub_steps: sub_step_count,
                    });
                    rec["assist"] = serde_json::json!({
                        "id": decl.id,
                        "kind": decl.kind.as_str(),
                        "surface": decl.surface,
                        "target": decl.target_readback,
                        "sub_steps": sub_steps,
                        "sub_step_count": sub_step_count,
                        "outcome": outcome.as_str(),
                    });
                    rec["predicate_satisfied"] =
                        serde_json::Value::Bool(spec.success.evaluate(&facts));
                    if let Some(hit) = &broken {
                        rec["loop_broken"] =
                            serde_json::to_value(hit).unwrap_or(serde_json::Value::Null);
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
                        assist_budget_exhausted: false,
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
                        return Ok(finish(
                            v,
                            d.false_claim,
                            step,
                            termination,
                            None,
                            lb,
                            ledger.to_json(&gate),
                        ));
                    }
                    continue;
                }
            }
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
            assist_budget_exhausted: false,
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
            return Ok(finish(
                v,
                d.false_claim,
                step,
                termination,
                None,
                lb,
                ledger.to_json(&gate),
            ));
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
    // Load-time spec validation: a spec fault (a never-class target,
    // an over-ceiling bound, an assist outside the surface policy) is
    // refused here, before any device contact.
    if let Err(e) = spec.validate() {
        eprintln!("REFUSED: {e}");
        return ExitCode::from(4);
    }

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
                "assists": outcome.assists,
                "scoring": outcome.scoring,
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
