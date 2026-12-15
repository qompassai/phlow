//! Production wiring: the shared safe runtime behind both the MCP server
//! and the TUI facade.
//!
//! Phase 5 deliberately left `RuntimeFacade` unimplemented for the real
//! runtime (it exposed no model listing or switching). This module closes
//! that seam: [`CliRuntime`] owns a
//! `Runtime<ReqwestTransport, MsgpackTransport>` and implements
//! [`McpRuntime`](phlow_mcp::McpRuntime) for `serve` and
//! [`RuntimeFacade`](phlow_tui::RuntimeFacade) for the TUI.
//!
//! Facade decisions, each mirroring the Python `FlowApp`:
//! - `schemas()` drives the `coder` role surface — Python's
//!   `Runtime.schemas()` defaults to `role="coder"`.
//! - `select_model(name)` assigns `ollama.model` and resets per-role
//!   overrides, exactly like Python's `/model` handler.

use phlow_agent::solpi::{ContextArithmetic, policy_from_config};
use phlow_config::FlowConfig;
use phlow_lanestatus::{ProcProbe, StatusStore, Thresholds, now_unix_ms, read_board};
use phlow_mcp::{McpRuntime, RuntimeError as McpRuntimeError};
use phlow_runtime::transport::{MsgpackTransport, ReqwestTransport};
use phlow_runtime::{Runtime, RuntimeError};
use phlow_tui::RuntimeFacade;
use serde_json::{Value, json};

/// The concrete production runtime: real Ollama HTTP transport plus the
/// real Neovim msgpack transport.
pub type ProductionRuntime = Runtime<ReqwestTransport, MsgpackTransport>;

/// Newtype so the two foreign traits (`McpRuntime`, `RuntimeFacade`) can
/// both be implemented for the production runtime.
pub struct CliRuntime(pub ProductionRuntime, Option<FlowConfig>);

impl CliRuntime {
    /// Wrap a built runtime.
    pub fn new(runtime: ProductionRuntime) -> CliRuntime {
        CliRuntime(runtime, None)
    }

    /// Capture the operator configuration the runtime was built
    /// from, for the `/context` report. The MCP serve path never
    /// needs it; the TUI surface does.
    pub fn with_config(mut self, config: FlowConfig) -> CliRuntime {
        self.1 = Some(config);
        self
    }

    /// Installed model names from the Ollama backend (`GET /api/tags`).
    pub fn list_models(&mut self) -> Result<Vec<String>, RuntimeError> {
        self.0.list_models()
    }
}

/// The `/context` report: the compaction trigger arithmetic for the
/// operator configuration this surface was built from, plus the
/// serving context window the same configuration names.
///
/// The shared runtime keeps no live conversation ledger, so the
/// fill-dependent figures are honestly `null` here — the configured
/// trigger, headroom, and summary cap are exact, and the rendered
/// lines say which figures are unmeasured. Surfaces with a ledger
/// (the agent layer) compute the same struct with measured values
/// via `ContextArithmetic::for_ledger`.
pub fn context_report(config: &FlowConfig) -> Value {
    match policy_from_config(config.context().compaction()) {
        Ok(policy) => {
            let arithmetic = ContextArithmetic::configured(&policy);
            let lines: Vec<Value> = arithmetic
                .render_lines()
                .into_iter()
                .map(Value::String)
                .collect();
            json!({
                "status": "ok",
                "context": {
                    "compaction": {
                        "enabled": arithmetic.enabled,
                        "window_bytes": arithmetic.window_bytes,
                        "filled_bytes": arithmetic.filled_bytes,
                        "pressure_percent": arithmetic.pressure.map(|p| p * 100.0),
                        "threshold_percent": arithmetic.pressure_threshold * 100.0,
                        "trigger_bytes": arithmetic.trigger_bytes,
                        "distance_bytes": arithmetic.distance_bytes,
                        "headroom_bytes": arithmetic.headroom_bytes,
                        "summary_bytes_max": arithmetic.summary_bytes_max,
                        "min_savings_bytes": arithmetic.min_savings_bytes,
                        "min_candidate_steps": arithmetic.min_candidate_steps,
                    },
                    "tokens": {
                        "model_window_tokens": config.ollama().context_length(),
                        "budget_tokens": arithmetic.budget_tokens,
                        "used_tokens": arithmetic.used_tokens,
                        "used_percent": arithmetic.token_pressure.map(|p| p * 100.0),
                        "remaining_tokens": arithmetic.remaining_tokens,
                    },
                    "lines": lines,
                    "note": "live session fill is not tracked by this surface; the trigger figures are the configured values the engine acts on",
                }
            })
        }
        Err(error) => json!({
            "status": "error",
            "error": format!("compaction policy from config: {error}"),
        }),
    }
}

/// The `/lanes` report: the lane status board from the default
/// store, classified with the production `/proc` probe. A store that
/// cannot be resolved or read is an error report, never an empty
/// board — a reader must be able to tell "no lanes" from "cannot
/// see".
pub fn lanes_report() -> Value {
    let store = match StatusStore::at_default() {
        Ok(store) => store,
        Err(error) => return json!({"status": "error", "error": error}),
    };
    match read_board(&store, &ProcProbe, now_unix_ms(), Thresholds::default()) {
        Ok(board) => board.to_json(),
        Err(error) => json!({"status": "error", "error": error}),
    }
}

impl McpRuntime for CliRuntime {
    // `run`/`status`/`check` never fail as Rust operations — the runtime
    // encodes failure in the report Value, exactly like Python — but the
    // trait demands a fallible error type, so map the runtime error into
    // the MCP error string.
    fn run(&mut self, task: &str) -> Result<Value, McpRuntimeError> {
        Ok(self.0.run(task))
    }

    fn status(&mut self) -> Result<Value, McpRuntimeError> {
        Ok(self.0.status())
    }

    fn check(&mut self, name: Option<&str>) -> Result<Value, McpRuntimeError> {
        Ok(self.0.check(name))
    }

    fn close(&mut self) {
        self.0.close();
    }
}

impl RuntimeFacade for CliRuntime {
    fn status(&mut self) -> Value {
        self.0.status()
    }

    fn lanes(&mut self) -> Value {
        lanes_report()
    }

    fn context(&mut self) -> Value {
        match &self.1 {
            Some(config) => context_report(config),
            None => {
                json!({"status": "unavailable", "error": "no operator config captured for this surface"})
            }
        }
    }

    fn check(&mut self, name: Option<&str>) -> Value {
        self.0.check(name)
    }

    fn schemas(&mut self) -> Vec<Value> {
        // Python's `Runtime.schemas()` defaults to the coder role.
        self.0.schemas("coder")
    }

    fn run(&mut self, task: &str) -> Value {
        self.0.run(task)
    }

    fn select_model(&mut self, model: &str) {
        // The TUI rejects empty names before calling, so failure here is
        // unexpected; report it loudly rather than dropping the error.
        if let Err(error) = self.0.select_model(model) {
            eprintln!("Phlow: cannot switch model: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::context_report;
    use phlow_config::{LoadOptions, load_config};

    #[test]
    fn context_report_shows_the_default_trigger() {
        // An empty operator config: the report must show the
        // engine's default trigger arithmetic — disabled, firing at
        // 196608 of 262144 bytes — with the live figures honestly
        // null, and a positive model window from the same config.
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "phlow-cli-context-test-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("test temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, "").expect("write test config");
        let config = load_config(&LoadOptions {
            config_path: Some(path),
            workspace: Some(dir.clone()),
            ..LoadOptions::default()
        })
        .expect("test config must load");
        let report = context_report(&config);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(report["status"], "ok");
        let compaction = &report["context"]["compaction"];
        assert_eq!(compaction["enabled"], false);
        assert_eq!(compaction["trigger_bytes"], 196_608);
        assert_eq!(compaction["headroom_bytes"], 65_536);
        assert_eq!(compaction["summary_bytes_max"], 65_536);
        assert_eq!(compaction["filled_bytes"], serde_json::Value::Null);
        assert_eq!(compaction["distance_bytes"], serde_json::Value::Null);
        let window = report["context"]["tokens"]["model_window_tokens"]
            .as_u64()
            .expect("model window is a count");
        assert!(window > 0, "model window must be positive");
    }

    // The rest of the wiring is exercised by the integration tests
    // (tests/cli.rs) against the real runtime. Unit-testing the trait
    // impls here would only re-test trait signatures.
}
