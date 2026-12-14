//! By-hand surface for Time-Skip transactions (`phlow timeskip ...`).
//!
//! The dual of the `phlow-timeskip` API: every lifecycle step an agent
//! runtime performs through the crate can be performed by a human in a
//! terminal here — begin, status, list, diff, check, keep, restore,
//! gc. Write operations require `--trusted`, matching phlow's
//! read-only default; the read-only operations never do.
//!
//! Every summary this surface prints — human or `--json` — carries the
//! transaction's judgment line. When no checks are configured that
//! line is the crate's disclosure, verbatim: an unjudged result is
//! disclosed, never silently passed.

use std::time::{SystemTime, UNIX_EPOCH};

use phlow_config::FlowConfig;
use phlow_timeskip::{GcReport, Judgment, Timeskip, TxSummary};
use phlow_tools::python_json_dumps;
use phlow_workspace::Workspace;
use serde_json::{Value, json};

use crate::cli::{Cli, TimeskipCommands};
use crate::signal::EXIT_COMMAND_FAILED;

/// Actor label recorded in manifests begun from this surface.
const ACTOR: &str = "phlow-cli";

/// Run one `timeskip` operation and return the process exit code.
/// `Err` is a usage/config-class failure (the caller prints it and
/// exits 2); command outcomes live in the return code and the output.
pub fn run_timeskip(
    cli: &Cli,
    config: &FlowConfig,
    action: &TimeskipCommands,
) -> Result<i32, String> {
    let skip = Timeskip::open(config.workspace_dir()).map_err(|error| error.to_string())?;
    match action {
        TimeskipCommands::Begin { files } => {
            require_trusted(config)?;
            let paths: Vec<&str> = files.iter().map(String::as_str).collect();
            let summary = skip
                .begin(&paths, ACTOR, config.checks().len())
                .map_err(|error| error.to_string())?;
            print_summary(cli, &summary);
            Ok(0)
        }
        TimeskipCommands::Status { id } => match id {
            Some(id) => {
                let summary = skip.status(id).map_err(|error| error.to_string())?;
                print_summary(cli, &summary);
                Ok(0)
            }
            None => print_list(cli, &skip),
        },
        TimeskipCommands::List => print_list(cli, &skip),
        TimeskipCommands::Diff { id } => {
            let diff = skip.diff(id).map_err(|error| error.to_string())?;
            if cli.json {
                println!("{}", python_json_dumps(&json!({"id": id, "diff": diff})));
            } else if diff.is_empty() {
                println!("no changes");
            } else {
                print!("{diff}");
            }
            Ok(0)
        }
        TimeskipCommands::Check { id } => {
            require_trusted(config)?;
            let workspace = Workspace::open(config.workspace_dir(), config.trusted(), &[])
                .map_err(|error| error.to_string())?;
            let summary = skip
                .check(id, &workspace, config)
                .map_err(|error| error.to_string())?;
            print_summary(cli, &summary);
            // Mirror `phlow check`: 0 only when verification held. An
            // unjudged transaction is not a pass.
            Ok(if summary.judgment == Judgment::Passed {
                0
            } else {
                EXIT_COMMAND_FAILED
            })
        }
        TimeskipCommands::Keep { id } => {
            require_trusted(config)?;
            let summary = skip.keep(id).map_err(|error| error.to_string())?;
            print_summary(cli, &summary);
            Ok(0)
        }
        TimeskipCommands::Restore { id } => {
            require_trusted(config)?;
            let summary = skip.restore(id).map_err(|error| error.to_string())?;
            print_summary(cli, &summary);
            Ok(0)
        }
        TimeskipCommands::Gc => {
            require_trusted(config)?;
            let report = skip.gc(now_unix_ms()?).map_err(|error| error.to_string())?;
            print_gc(cli, &report);
            Ok(0)
        }
    }
}

/// Write operations are refused without the operator's `--trusted`,
/// the same gate phlow puts on workspace writes and check execution.
fn require_trusted(config: &FlowConfig) -> Result<(), String> {
    if config.trusted() {
        Ok(())
    } else {
        Err("timeskip writes require --trusted".to_string())
    }
}

/// Current wall-clock time in Unix milliseconds, for gc.
fn now_unix_ms() -> Result<u64, String> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_string())?;
    u64::try_from(duration.as_millis()).map_err(|_| "timestamp out of range".to_string())
}

/// The judgment as a stable wire string.
fn judgment_str(judgment: Judgment) -> &'static str {
    match judgment {
        Judgment::Passed => "passed",
        Judgment::Failed => "failed",
        Judgment::Unjudged => "unjudged",
        Judgment::NotRun => "not_run",
    }
}

/// One summary as a JSON object (stable field names, per CLI doctrine).
fn summary_json(summary: &TxSummary) -> Value {
    json!({
        "id": summary.id,
        "state": summary.state.as_str(),
        "actor": summary.actor,
        "created_unix_ms": summary.created_unix_ms,
        "closed_unix_ms": summary.closed_unix_ms,
        "files": summary.files,
        "bytes": summary.total_bytes,
        "judgment": judgment_str(summary.judgment),
        "judgment_line": summary.judgment_line(),
    })
}

/// Print one transaction summary, human or `--json`. Both forms carry
/// the judgment line.
fn print_summary(cli: &Cli, summary: &TxSummary) {
    if cli.json {
        println!("{}", python_json_dumps(&summary_json(summary)));
        return;
    }
    println!("transaction {} ({})", summary.id, summary.state.as_str());
    println!("actor: {}", summary.actor);
    println!(
        "files: {} ({} bytes preserved)",
        summary.files, summary.total_bytes
    );
    println!("judgment: {}", summary.judgment_line());
}

/// Print every transaction summary, human or `--json`.
fn print_list(cli: &Cli, skip: &Timeskip) -> Result<i32, String> {
    let summaries = skip.list().map_err(|error| error.to_string())?;
    if cli.json {
        let items: Vec<Value> = summaries.iter().map(summary_json).collect();
        println!("{}", python_json_dumps(&json!({"transactions": items})));
        return Ok(0);
    }
    if summaries.is_empty() {
        println!("no transactions");
        return Ok(0);
    }
    for summary in &summaries {
        println!(
            "{} {} files={} judgment: {}",
            summary.id,
            summary.state.as_str(),
            summary.files,
            summary.judgment_line()
        );
    }
    Ok(0)
}

/// Print a gc report, human or `--json`.
fn print_gc(cli: &Cli, report: &GcReport) {
    if cli.json {
        println!(
            "{}",
            python_json_dumps(&json!({
                "evicted": report.evicted,
                "incomplete_removed": report.incomplete_removed,
                "blobs_swept": report.blobs_swept,
                "bytes_freed": report.bytes_freed,
                "open_untouched": report.open_untouched,
            }))
        );
        return;
    }
    println!(
        "gc: evicted {} closed, removed {} incomplete, swept {} blobs, freed {} bytes; {} open untouched",
        report.evicted.len(),
        report.incomplete_removed,
        report.blobs_swept,
        report.bytes_freed,
        report.open_untouched
    );
}
