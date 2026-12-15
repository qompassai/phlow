//! By-hand and by-script surface for the lane status store
//! (`phlow lane-status ...`).
//!
//! The dual of the `phlow-lanestatus` API: every write a lane
//! performs through the crate can be performed from a terminal or a
//! bash script here — which is the point, because primo lane drivers
//! are shell scripts, so the emitter is a CLI first. `report` and
//! `beat` write and require `--trusted`, matching phlow's read-only
//! default; `board`, `classify`, and `dir` never write a lane record.
//!
//! `classify` is the observe-mode watchdog (D-718): it appends its
//! verdicts to the store's observation log and prints them. It takes
//! no action on any lane — no pings, no steering, no kills; promotion
//! to live mode is an operator decision on the log's evidence.

use phlow_config::FlowConfig;
use phlow_lanestatus::{
    Board, LaneStatus, Outcome, Phase, ProcProbe, Progress, StatusStore, Thresholds, Verdict,
    now_unix_ms, observe, read_board,
};
use phlow_tools::python_json_dumps;
use serde_json::json;

use crate::cli::{Cli, LaneStatusCommands, ProgressArgs};

/// Run one `lane-status` operation and return the process exit code.
/// `Err` is a usage/config-class failure (the caller prints it and
/// exits 2); read outcomes live in the output.
pub fn run_lane_status(
    cli: &Cli,
    config: &FlowConfig,
    action: &LaneStatusCommands,
) -> Result<i32, String> {
    let store = StatusStore::at_default()?;
    match action {
        LaneStatusCommands::Dir => {
            println!("{}", store.dir().display());
            Ok(0)
        }
        LaneStatusCommands::Board => {
            let board = read_board(&store, &ProcProbe, now_unix_ms(), Thresholds::default())?;
            print_board(cli, &board);
            Ok(0)
        }
        LaneStatusCommands::Classify => {
            let now = now_unix_ms();
            let verdicts = observe(&store, &ProcProbe, now, Thresholds::default())?;
            print_verdicts(cli, now, &verdicts);
            Ok(0)
        }
        LaneStatusCommands::Report {
            lane,
            commission,
            phase,
            step,
            pid,
            summary,
            progress,
        } => {
            require_trusted(config)?;
            let status = report(
                &store,
                &ReportArgs {
                    lane,
                    commission: commission.as_deref(),
                    phase,
                    step: step.as_deref(),
                    pid: *pid,
                    summary: summary.as_deref(),
                    progress,
                },
            )?;
            print_status(cli, &status);
            Ok(0)
        }
        LaneStatusCommands::Beat {
            lane,
            step,
            progress,
        } => {
            require_trusted(config)?;
            let merged = match store.read(lane)? {
                Some(existing) if progress.any() => {
                    Some(merge_progress(&existing.progress, progress))
                }
                _ if progress.any() => Some(merge_progress(&Progress::default(), progress)),
                _ => None,
            };
            let status = store.beat(lane, step.as_deref(), merged, now_unix_ms())?;
            print_status(cli, &status);
            Ok(0)
        }
    }
}

/// The inputs of one `report` call: the clap variant's fields,
/// borrowed. Bundled so the merge policy below reads as one table.
struct ReportArgs<'a> {
    lane: &'a str,
    commission: Option<&'a str>,
    phase: &'a str,
    step: Option<&'a str>,
    pid: Option<u32>,
    summary: Option<&'a str>,
    progress: &'a ProgressArgs,
}

/// Build and store one report. Field-merge policy: a flag given
/// overrides, a flag omitted keeps the existing record's value — so
/// a phase-boundary report restates only what changed.
fn report(store: &StatusStore, args: &ReportArgs) -> Result<LaneStatus, String> {
    let phase = Phase::parse(args.phase).ok_or_else(|| {
        format!(
            "--phase {:?} is not queued|running|waiting|blocked|done|failed",
            args.phase
        )
    })?;
    let existing = store.read(args.lane)?;
    let commission = match (args.commission, existing.as_ref()) {
        (Some(text), _) => text.to_string(),
        (None, Some(existing)) => existing.commission.clone(),
        (None, None) => {
            return Err("--commission is required for a lane's first report".to_string());
        }
    };
    let step = args
        .step
        .map(str::to_string)
        .or_else(|| existing.as_ref().map(|existing| existing.step.clone()))
        .unwrap_or_default();
    let mut status = LaneStatus::new(args.lane, &commission, phase, &step, now_unix_ms());
    status.pid = args
        .pid
        .or_else(|| existing.as_ref().and_then(|existing| existing.pid));
    let base = existing
        .as_ref()
        .map(|existing| existing.progress.clone())
        .unwrap_or_default();
    status.progress = merge_progress(&base, args.progress);
    status.outcome = build_outcome(phase, args.summary)?;
    store.report(&status, now_unix_ms())
}

/// The outcome for a terminal report; `--summary` is required there
/// and refused everywhere else.
fn build_outcome(phase: Phase, summary: Option<&str>) -> Result<Option<Outcome>, String> {
    match (phase.is_terminal(), summary) {
        (true, Some(summary)) => Ok(Some(Outcome {
            kind: if phase == Phase::Done {
                "completed"
            } else {
                "failed"
            }
            .to_string(),
            summary: summary.to_string(),
        })),
        (true, None) => Err("--summary is required when --phase is done|failed".to_string()),
        (false, Some(_)) => Err("--summary belongs to a terminal phase (done|failed)".to_string()),
        (false, None) => Ok(None),
    }
}

/// Overlay the given progress flags over a base progress value.
fn merge_progress(base: &Progress, args: &ProgressArgs) -> Progress {
    let mut merged = base.clone();
    if let Some(value) = args.bytes_done {
        merged.bytes_done = Some(value);
    }
    if let Some(value) = args.bytes_total {
        merged.bytes_total = Some(value);
    }
    if let Some(value) = args.items_done {
        merged.items_done = Some(value);
    }
    if let Some(value) = args.items_total {
        merged.items_total = Some(value);
    }
    if let Some(value) = &args.broker_job {
        merged.broker_job_id = Some(value.clone());
    }
    if let Some(value) = &args.broker_state {
        merged.broker_state = Some(value.clone());
    }
    merged
}

/// Lane-status writes follow the same rule as Time-Skip's: the
/// read-only default stands until the operator passes `--trusted`.
fn require_trusted(config: &FlowConfig) -> Result<(), String> {
    if config.trusted() {
        Ok(())
    } else {
        Err("lane-status writes require --trusted".to_string())
    }
}

/// Print one lane's record: one JSON line under `--json`, a short
/// labeled block otherwise (mirrors the timeskip summary shape).
fn print_status(cli: &Cli, status: &LaneStatus) {
    if cli.json {
        let value = serde_json::to_value(status).unwrap_or(serde_json::Value::Null);
        println!(
            "{}",
            python_json_dumps(&json!({"status": "ok", "lane": value}))
        );
        return;
    }
    println!("lane {} ({})", status.lane_id, status.phase.as_str());
    println!("commission: {}", status.commission);
    println!("step: {}", status.step);
    if let Some(pid) = status.pid {
        println!("pid: {pid}");
    }
    if let Some(outcome) = &status.outcome {
        println!("outcome: {} — {}", outcome.kind, outcome.summary);
    }
}

/// Print the board: one JSON line under `--json`, one line per lane
/// otherwise, with the first evidence line behind stalled/unknown
/// verdicts (the rows a reader will ask "why" about).
fn print_board(cli: &Cli, board: &Board) {
    if cli.json {
        println!("{}", python_json_dumps(&board.to_json()));
        return;
    }
    println!("lane status store: {}", board.store_dir);
    if board.lanes.is_empty() {
        println!("no lanes in the store");
        return;
    }
    for lane in &board.lanes {
        let verdict = &lane.verdict;
        let phase = lane
            .status
            .as_ref()
            .map(|status| status.phase.as_str())
            .unwrap_or("-");
        let age = verdict
            .heartbeat_age_ms
            .map(|age| format!("{}s", age / 1_000))
            .unwrap_or_else(|| "-".to_string());
        let step = lane
            .status
            .as_ref()
            .map(|status| status.step.as_str())
            .unwrap_or("");
        let mut line = format!(
            "{}  {}  phase={}  heartbeat age {}  {}",
            verdict.lane_id,
            verdict.classification.as_str(),
            phase,
            age,
            step
        );
        if matches!(
            verdict.classification,
            phlow_lanestatus::Classification::Stalled | phlow_lanestatus::Classification::Unknown
        ) && let Some(first) = verdict.evidence.first()
        {
            line.push_str(&format!("  [{first}]"));
        }
        println!("{line}");
    }
}

/// Print classify verdicts: one JSON line under `--json`, one line
/// per lane otherwise.
fn print_verdicts(cli: &Cli, now_ms: u64, verdicts: &[Verdict]) {
    if cli.json {
        let value = serde_json::to_value(verdicts).unwrap_or(serde_json::Value::Null);
        println!(
            "{}",
            python_json_dumps(&json!({
                "status": "ok",
                "observed_unix_ms": now_ms,
                "mode": "observe",
                "verdicts": value,
            }))
        );
        return;
    }
    if verdicts.is_empty() {
        println!("no lanes in the store");
        return;
    }
    for verdict in verdicts {
        println!(
            "{}: {} — {}",
            verdict.lane_id,
            verdict.classification.as_str(),
            verdict.evidence.join("; ")
        );
    }
}
