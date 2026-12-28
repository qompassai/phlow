// Copyright (c) maddada
// Ghostex concept adapted from maddada/Ghostex @ c91146607205ac49303d1bcfe2fd6f9a86741500
// Re-implemented for phlow in Tiger Style Rust; not a verbatim port.

//! `phlow`: the command-line surface of the safe agent runtime, ported
//! from `flow/main.py`.
//!
//! Exit codes mirror the Python exactly: 0 success, 1 the command ran but
//! the report status is not `ok`, 2 usage/config error, 130 interrupted
//! (SIGTERM). Reports print as one ASCII-escaped JSON line, byte-compatible
//! with Python's `json.dumps(result, ensure_ascii=True)`.
//!
//! Machine-output contract (CLI UX doctrine adapted from Ghostex's
//! `skills/ghostex-cli`, attribution above): `--json` asserts that every
//! byte on stdout is valid JSON — report commands always emit one JSON
//! line, and commands that cannot honor machine output refuse the flag.
//! Field names and entity ids are stable across runs; help text is
//! static, compile-time literals (never interpolated from untrusted
//! data), so no raw control bytes reach the terminal.
//!
//! The `phlow` binary (`src/bin/phlow.rs`) is a thin shim over [`run`];
//! clap renders the help's Usage line from the actual `argv[0]`.

#![forbid(unsafe_code)]

pub mod a2a;
mod cli;
mod graph_cli;
mod lanestatus;
mod signal;
mod timeskip;
mod wiring;

use std::io::{self, IsTerminal as _};
use std::time::Duration;

use clap::{CommandFactory as _, Parser};
use phlow_config::{FlowConfig, LoadOptions, load_config};
use phlow_editor::{TIMEOUT_MAX, TIMEOUT_MIN};
use phlow_mcp::McpServer;
use phlow_runtime::Runtime;
use phlow_runtime::transport::{MsgpackTransport, ReqwestTransport};
use phlow_tools::python_json_dumps;
use phlow_tui::FlowApp;
use serde_json::Value;

use cli::{Cli, Commands};
use signal::{EXIT_COMMAND_FAILED, EXIT_USAGE};
use wiring::CliRuntime;

/// Version string. The legacy Python tree printed `Flow {flow.__version__}`;
/// the Rust product is `Phlow {VERSION}`. The differential test that pinned
/// the two together was removed with the Python tree on 2026-12-19
/// (docs/decisions.md); the banner is now pinned directly by the
/// `version_banner_is_pinned` unit test.
pub const VERSION: &str = "1.0.0";

/// Run the CLI to completion and return the process exit code.
///
/// Owns every resource; returning runs all destructors. The only
/// `process::exit` inside is the SIGTERM watcher thread, which mirrors
/// Python abandoning in-flight work on KeyboardInterrupt.
pub fn run() -> i32 {
    // Install first, like Python installing its SIGTERM handler before
    // parsing: from here on, SIGTERM means exit 130 with the message.
    if let Err(error) = signal::install_sigterm_watcher() {
        eprintln!("Phlow: {error}");
        return EXIT_USAGE;
    }
    reject_bare_double_dash();
    // clap prints usage to stderr and exits 2 on bad argv, like argparse.
    let cli = Cli::parse();
    if cli.version {
        // argparse's version action fires during parsing, winning over any
        // subcommand on the same command line.
        if cli.json {
            // --json asserts the machine-output contract: the version is
            // a JSON object, not the human string.
            println!(
                "{}",
                python_json_dumps(&serde_json::json!({"version": VERSION}))
            );
        } else {
            println!("Phlow {VERSION}");
        }
        return 0;
    }
    match dispatch(&cli) {
        Ok(code) => code,
        // Mirrors `except (ConfigError, OSError, ValueError)`: the typed
        // message, prefixed, to stderr, exit 2.
        Err(error) => {
            eprintln!("Phlow: {error}");
            EXIT_USAGE
        }
    }
}

/// A lone `--` with nothing after it: argparse reports
/// `unrecognized arguments: --` (exit 2) because no positional can absorb
/// the separator. clap would otherwise treat it as "no subcommand" and
/// launch the TUI. (`phlow -- status` already exits 2 on both sides via
/// clap's own positional check, so only the bare case needs help.)
fn reject_bare_double_dash() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.len() == 2 && args[1] == "--" {
        Cli::command()
            .error(
                clap::error::ErrorKind::UnknownArgument,
                "unrecognized arguments: --",
            )
            .exit();
    }
}

/// Build the runtime and run the selected command. `Err` is always a
/// startup failure (config, transport, timeout, runtime construction);
/// command-level failures are encoded in the report's `status` field.
/// Reject `--json` for commands that cannot honor machine output.
/// An argv-level contradiction fails before any environment is read:
/// `--json` asserts machine output, and the TUI is interactive-only,
/// so asking for both is a usage error, never a silent human dump.
fn reject_json_for_interactive(cli: &Cli) -> Result<(), String> {
    if !cli.json {
        return Ok(());
    }
    let interactive = match &cli.command {
        Some(Commands::Tui) | None => Some("the tui command"),
        Some(Commands::A2aServe { .. }) => Some("the a2a-serve command"),
        _ => None,
    };
    match interactive {
        Some(what) => Err(format!(
            "--json requires machine output; {what} is interactive-only"
        )),
        None => Ok(()),
    }
}

fn dispatch(cli: &Cli) -> Result<i32, String> {
    reject_json_for_interactive(cli)?;
    // Order mirrors Python's main(): load_config first, then the
    // --editor-timeout range check, so a bad config wins over a bad
    // timeout like Python's.
    let config = load_config(&LoadOptions {
        config_path: cli.config.clone(),
        workspace: cli.workspace.clone(),
        trusted: cli.trusted,
        model: cli.model.clone(),
    })
    .map_err(|error| error.to_string())?;

    if let Some(seconds) = cli.editor_timeout {
        // `contains` is false for NaN, so NaN/inf/out-of-range all land
        // here, exactly like Python's `not MIN <= v <= MAX`.
        if !(TIMEOUT_MIN.as_secs_f64()..=TIMEOUT_MAX.as_secs_f64()).contains(&seconds) {
            return Err(format!(
                "--editor-timeout must be between {} and {} seconds",
                TIMEOUT_MIN.as_secs_f64(),
                TIMEOUT_MAX.as_secs_f64(),
            ));
        }
    }

    // Time-Skip transactions are served entirely from the config and
    // the workspace store: no model, editor, or runtime is built for
    // them, so a by-hand `phlow timeskip ...` works with Ollama down.
    if let Some(Commands::Timeskip { action }) = &cli.command {
        return timeskip::run_timeskip(cli, &config, action);
    }

    // Lane status is served from the status store alone: no model,
    // editor, or runtime is built for it, so `phlow lane-status ...`
    // works — and stays callable from lane driver scripts — with
    // Ollama down.
    if let Some(Commands::LaneStatus { action }) = &cli.command {
        return lanestatus::run_lane_status(cli, &config, action);
    }

    // Stored-graph publish/check is served from the graph store
    // alone: no model, editor, or runtime is built for it.
    if let Some(Commands::Graph { action }) = &cli.command {
        return graph_cli::run_graph_command(action);
    }

    // A graph run loads and admits its bundle before any runtime is
    // built: a tampered or stale bundle is refused here, naming the
    // cause, and never reaches the planner with a runtime behind it.
    let graph_run = match &cli.command {
        Some(Commands::Run {
            graph: Some(path),
            admit_stale,
            ..
        }) => Some(graph_cli::load_and_admit(path, *admit_stale)?),
        _ => None,
    };

    // Captured before `config` moves into the runtime; the TUI banner needs
    // both. `to_string_lossy` is display-only (the banner), never a path
    // used for filesystem access.
    let workspace_root = config.workspace_dir().to_string_lossy().into_owned();
    let trusted = config.trusted();
    // Captured before `config` moves into the runtime: the TUI's
    // /context report computes its arithmetic from the operator
    // configuration itself.
    let tui_config = config.clone();
    // Captured before `config` moves into the runtime: the P1b
    // tool host is built from the operator's MCP registrations.
    let mcp_config = config.mcp().clone();
    // PH-1: the outcome store lives beside the operator config (the
    // feedback store's home). Captured before `config` moves into the
    // runtime. With no config file there is no phlow home to record
    // into, so recording stays off — a deliberate, documented absence.
    let outcome_db_path = config
        .config_path()
        .and_then(|path| path.parent().map(|dir| dir.join("feedback.db")));

    let llm_transport = ReqwestTransport::new().map_err(|error| error.to_string())?;
    // Python builds no editor transport without --nvim; the msgpack worker
    // dials lazily, so with no socket it idles untouched until exit.
    let socket_path = cli.nvim.clone().unwrap_or_default();
    let editor_transport = MsgpackTransport::new(&socket_path);
    let mut runtime = Runtime::new(config, llm_transport, editor_transport, cli.nvim.clone())
        .map_err(|error| error.to_string())?;
    if let Some(seconds) = cli.editor_timeout {
        // Guarded by the range check above: finite and within 0.1..=660.0,
        // so `from_secs_f64` cannot panic.
        debug_assert!(seconds.is_finite());
        let timeout = Duration::from_secs_f64(seconds);
        runtime
            .set_editor_timeout(timeout)
            .map_err(|error| error.to_string())?;
    }
    // PH-1: every production run through this runtime — CLI, TUI, and
    // the MCP server all dispatch here — appends exactly one outcome
    // row when it finishes.
    if let Some(db_path) = outcome_db_path {
        runtime.set_outcome_db(db_path);
    }
    // The joint-attention gate over one process-wide board. `serve`
    // hands the same board to the MCP server, so foci published through
    // the `phlow_attention_*` tools and the dispatch gate share one
    // coordination state. The gate is consulted only when the operator
    // config enables `[attention]`.
    runtime.set_attention_gate(phlow_runtime::attention::AttentionGate::with_fresh_board(
        "phlow",
    ));
    // P1b: register the operator's external MCP servers with the
    // runtime. The host connects lazily per server, admits each
    // discovered catalog under policy, and exposes only admitted
    // tools to the roles each registration names. With no enabled
    // registration nothing is installed and behaviour is unchanged.
    if mcp_config.servers().values().any(|server| server.enabled()) {
        runtime.set_mcp_tool_host(phlow_mcp::McpToolHost::from_config(
            &mcp_config,
            &mcp_read_scope,
        ));
    }

    match &cli.command {
        Some(Commands::Serve) => serve(runtime),
        Some(Commands::A2aServe { a2a_port }) => a2a::serve_a2a(runtime, *a2a_port),
        Some(Commands::Run { task, .. }) => {
            if let Some(graph) = &graph_run {
                let rendered = graph_cli::render_task(graph, task)?;
                let mut result = runtime.run(&rendered);
                if let Some(object) = result.as_object_mut() {
                    object.insert(
                        "graph".to_owned(),
                        graph_cli::graph_report_fields(
                            &graph.admission,
                            graph.loaded.published().plan().len(),
                        ),
                    );
                }
                finish_report(runtime, &result)
            } else {
                let result = runtime.run(&task.join(" "));
                finish_report(runtime, &result)
            }
        }
        Some(Commands::Check { .. }) => {
            let name = cli.command.as_ref().and_then(Commands::check_name);
            let result = runtime.check(name);
            finish_report(runtime, &result)
        }
        Some(Commands::Status) => {
            let result = runtime.status();
            finish_report(runtime, &result)
        }
        // No subcommand drops into the TUI, like Python's `else` branch.
        Some(Commands::Tui) | None => tui(runtime, workspace_root, trusted, tui_config),
        // Intercepted before the runtime is built (see above), so this
        // arm is unreachable by construction; it exists so the match
        // stays exhaustive without a wildcard.
        Some(Commands::Timeskip { .. }) => {
            Err("timeskip reached runtime dispatch; intercept is broken".to_string())
        }
        Some(Commands::LaneStatus { .. }) => {
            Err("lane-status reached runtime dispatch; intercept is broken".to_string())
        }
        Some(Commands::Graph { .. }) => {
            Err("graph reached runtime dispatch; intercept is broken".to_string())
        }
    }
}

/// Map a report's `status` field to an exit code:
/// 0 when `status == "ok"`, 1 otherwise. Mirrors Python's
/// `return 0 if result.get("status") == "ok" else 1`.
/// Select one registration's read scope (D-1430). The reviewed
/// theodolite scope is granted only when the registration's
/// executable is, by canonical path identity, the installed
/// theodolite bridge — never by server name or self-description.
/// Every other registration gets the annotations scope, where
/// each tool must carry explicit read-only annotations.
fn mcp_read_scope(server: &phlow_config::McpServerConfig) -> phlow_mcp::ReadScope {
    let installed = std::path::Path::new("/opt/theodolite/bin/theodolite");
    let identity = server.argv().first().is_some_and(|argv0| {
        let registered = std::fs::canonicalize(argv0);
        let installed = std::fs::canonicalize(installed);
        matches!((registered, installed), (Ok(a), Ok(b)) if a == b)
    });
    if identity {
        phlow_mcp::ReadScope::ReviewedTheodolite
    } else {
        phlow_mcp::ReadScope::Annotations
    }
}

fn report_exit_code(result: &Value) -> i32 {
    match result.get("status") {
        Some(Value::String(status)) if status == "ok" => 0,
        _ => EXIT_COMMAND_FAILED,
    }
}

/// Print one ASCII-escaped JSON report line and map its `status` to an exit
/// code, mirroring `print(json.dumps(...)); return 0 if ... == "ok" else 1`.
/// The runtime is closed before returning, like the `with runtime:` block.
fn finish_report(mut runtime: wiring::ProductionRuntime, result: &Value) -> Result<i32, String> {
    println!("{}", python_json_dumps(result));
    let code = report_exit_code(result);
    runtime.close();
    Ok(code)
}

/// Newline-framed MCP over stdio, modern era only. stdout carries
/// protocol JSON exclusively. `serve_stdio` closes the runtime on
/// every exit path, mirroring Python's `finally`.
fn serve(runtime: wiring::ProductionRuntime) -> Result<i32, String> {
    let board = runtime.attention_board();
    let mut server = McpServer::new(CliRuntime::new(runtime));
    if let Some(board) = board {
        server.set_attention_board(board);
    }
    // SemFW passport gate (hand-offs H1/H2): enabled only when the
    // operator supplies the issuer's *public* key in the
    // environment (base64url X||Y). The issuer's signing key never
    // enters this process; with the variable unset the server
    // behaves exactly as it did before the passport layer existed.
    // A malformed key is a startup error, never a silent disable.
    if let Ok(pubkey) = std::env::var("PHLOW_PASSPORT_ISSUER_PUBKEY") {
        let key = phlow_mcp::verifying_key_from_b64(pubkey.trim())
            .map_err(|reason| format!("PHLOW_PASSPORT_ISSUER_PUBKEY: {reason}"))?;
        server.set_passport_gate(phlow_mcp::PassportGate::new(
            key,
            phlow_mcp::PassportCeiling::default(),
        ));
    }
    // Phlowgard trajectory gate (SemFW follow-on, Owner ruling
    // 2026-12-06, option A): enabled only when the operator names
    // a phlowgard policy file in the environment. The policy is
    // loaded and coverage-validated against the tool catalog at
    // startup; a bad path, a malformed policy, or a coverage gap
    // is a startup error, never a silent disable. With the
    // variable unset the server behaves exactly as it did before
    // the trajectory layer existed.
    if let Ok(path) = std::env::var("PHLOW_PHLOWGARD_POLICY") {
        let text = std::fs::read_to_string(&path)
            .map_err(|err| format!("PHLOW_PHLOWGARD_POLICY ({path}): {err}"))?;
        let gate = phlow_mcp::TrajectoryGate::from_toml(&text)
            .map_err(|reason| format!("PHLOW_PHLOWGARD_POLICY ({path}): {reason}"))?;
        server.set_trajectory_gate(gate);
    }
    // Gate-triple recording (typed-plans corpus growth): enabled
    // only when the operator names a record file in the
    // environment (`PHLOW_TRIPLE_RECORD`); the run id comes from
    // `PHLOW_TRIPLE_RUN_ID` or defaults to `mcp-serve`. An
    // unopenable file is a startup error, never a silent
    // disable — the same posture as the gates above. With the
    // variable unset the server behaves exactly as before.
    if let Some(recorder) = phlow_mcp::TripleRecorder::from_env() {
        let recorder = recorder?;
        let run_id = phlow_mcp::TripleRecorder::run_id_from_env("mcp-serve");
        server.set_triple_recorder(std::sync::Arc::new(recorder), run_id);
    }
    // Phlowgard decision receipts (the ai.qompass/phlowgard-receipt
    // extension, Owner ruling 2026-12-09): enabled only when the
    // operator names a receipt key file in the environment. Unlike
    // the passport layer — which verifies with a public key — this
    // layer *signs*, so the key file holds the signer's seeds and
    // is operator custody. A malformed key file is a startup
    // error, never a silent disable; with the variable unset the
    // extension is not advertised and dispatch is unchanged.
    if let Ok(path) = std::env::var("PHLOW_PHLOWGARD_RECEIPT_KEY_FILE") {
        let issuer = phlow_mcp::ReceiptIssuer::from_key_file(std::path::Path::new(&path))
            .map_err(|reason| format!("PHLOW_PHLOWGARD_RECEIPT_KEY_FILE ({path}): {reason}"))?;
        server.set_receipt_issuer(issuer);
    }
    // MCP Tasks extension (SEP-2663) operator-approval hold:
    // armed only when the operator asks for it in the environment
    // (`PHLOW_TASKS_REQUIRE_APPROVAL=1`/`true`). While armed, a
    // task-mode `phlow_run` is created `input_required` and runs
    // only when the operator approves it through `tasks/update`
    // — the A2A face's posture, carried to the task surface. With
    // the variable unset the hold is disarmed; a malformed value
    // is a startup error, never a silent default.
    let require_task_approval = match std::env::var("PHLOW_TASKS_REQUIRE_APPROVAL") {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => true,
            "0" | "false" | "" => false,
            _ => {
                return Err(format!(
                    "PHLOW_TASKS_REQUIRE_APPROVAL: expected 1/0/true/false, got {raw:?}"
                ));
            }
        },
        Err(_) => false,
    };
    // Bloch lease export (bloch connection audit B2, Owner
    // ruling 2026-12-14): enabled only when the operator names
    // the lease export file in the environment. The board is
    // bloch's lease issuer (its SPEC §9.2): `phlow_attention_lease`
    // mints leases into the export file bloch's serve policy
    // reads via `--leases`. Roots name the repos bloch serves —
    // the same list the bloch serve invocation takes as `--root`.
    // A leases file without roots (or an empty root list) is a
    // startup error, never a silent disable; with the variable
    // unset the server behaves exactly as it did before the
    // export existed.
    if let Ok(leases_file) = std::env::var("PHLOW_BLOCH_LEASES_FILE") {
        let roots_raw = std::env::var("PHLOW_BLOCH_ROOTS").map_err(|_| {
            "PHLOW_BLOCH_LEASES_FILE is set but PHLOW_BLOCH_ROOTS is not:              the export needs the registered bloch repo roots"
                .to_owned()
        })?;
        let roots: Vec<std::path::PathBuf> = roots_raw
            .split(':')
            .filter(|part| !part.trim().is_empty())
            .map(std::path::PathBuf::from)
            .collect();
        if roots.is_empty() {
            return Err(
                "PHLOW_BLOCH_ROOTS names no roots: the lease export cannot resolve repos"
                    .to_owned(),
            );
        }
        let bloch_bin = std::env::var("PHLOW_BLOCH_BIN")
            .unwrap_or_else(|_| "/opt/bloch/bin/bloch".to_owned());
        server.set_lease_export(phlow_mcp::LeaseExport::new(
            std::path::PathBuf::from(bloch_bin),
            std::path::PathBuf::from(leases_file),
            roots,
        ));
    }
    match phlow_mcp::serve_stdio_with_task_approval(server, require_task_approval) {
        Ok(()) => Ok(0),
        Err(error) => Err(error.to_string()),
    }
}

/// Interactive terminal frontend. The model list is fetched eagerly because
/// the TUI takes it at construction; Python fetches it lazily inside
/// `/models`. A dead Ollama is a warning, not fatal: `/status` and friends
/// stay usable, and `/models` shows an empty list. (Deliberate, documented
/// in the porting notes.)
fn tui(
    runtime: wiring::ProductionRuntime,
    workspace_root: String,
    trusted: bool,
    config: FlowConfig,
) -> Result<i32, String> {
    let mut facade = CliRuntime::new(runtime).with_config(config);
    let models = match facade.list_models() {
        Ok(models) => models,
        Err(error) => {
            eprintln!("Phlow: cannot list Ollama models ({error}); /models will be empty");
            Vec::new()
        }
    };
    let mut app = FlowApp::new(facade, models, workspace_root, trusted);
    // The ratatui frontend needs a real terminal for its banner; with a
    // piped stdout the same line loop runs headless instead. Either way
    // Ctrl-D (EOF) exits 0, like Python's `except EOFError: break`.
    let outcome = if io::stdout().is_terminal() {
        phlow_tui::run(&mut app)
    } else {
        phlow_tui::run_line_mode(&mut app)
    };
    match outcome {
        Ok(()) => Ok(0),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_banner_is_pinned() {
        // The banner was originally cross-checked against the legacy
        // Python package's `flow.__version__`. The Python tree was
        // removed on 2026-12-19 (Owner order; docs/decisions.md), so
        // the banner is pinned directly: changing it is a deliberate,
        // reviewed act, not drift against a second implementation.
        assert_eq!(VERSION, "1.0.0");
        assert_eq!(format!("Phlow {VERSION}"), "Phlow 1.0.0");
    }

    #[test]
    fn editor_timeout_bounds_render_like_python_g_format() {
        // Python: f"{0.1:g}" -> "0.1", f"{660.0:g}" -> "660".
        assert_eq!(TIMEOUT_MIN.as_secs_f64().to_string(), "0.1");
        assert_eq!(TIMEOUT_MAX.as_secs_f64().to_string(), "660");
    }

    #[test]
    fn report_exit_code_mapping() {
        assert_eq!(report_exit_code(&serde_json::json!({"status": "ok"})), 0);
        assert_eq!(
            report_exit_code(&serde_json::json!({"status": "failed"})),
            1
        );
        assert_eq!(report_exit_code(&serde_json::json!({"status": "error"})), 1);
        assert_eq!(report_exit_code(&serde_json::json!({})), 1);
        assert_eq!(report_exit_code(&serde_json::json!({"status": 0})), 1);
        assert_eq!(report_exit_code(&serde_json::json!({"status": "OK"})), 1);
    }

    #[test]
    fn interrupted_exit_code_is_130() {
        // The SIGTERM contract, asserted at the binary level too.
        assert_eq!(super::signal::EXIT_INTERRUPTED, 130);
    }
}
