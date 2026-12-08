//! The PTY session face (adoption P1, Owner ruling 2026-12-07):
//! the `pty_*` tools over the `phlow-pty` mechanism, with
//! `pty_spawn` authorised by phlowgard's `decide()`.
//!
//! The mechanism crate knows no caller and no gate; this module
//! is the tool layer that owns both:
//!
//! * **Spawn gating.** Every `pty_spawn` is proposed to
//!   `decide()` over the caller's own spawn trajectory, with the
//!   spawn arguments as the decided payload, *before* the
//!   mechanism runs. A block is a protocol refusal naming the
//!   gate's reasons (the trajectory gate's `block_message`
//!   spelling); a gate error is likewise a refusal. A refused
//!   spawn creates nothing — no session, no process. The gate is
//!   not optional at this face: with no [`PtyService`] configured
//!   the server refuses every `pty_*` call (see
//!   [`McpServer`](crate::McpServer)), and this module is only
//!   reachable behind a loaded policy whose contract for
//!   `pty_spawn` was validated at load.
//! * **Ownership.** A session belongs to the caller identity
//!   (the `_meta` clientInfo name, the same identity the
//!   attention tools bind to) whose gated spawn created it.
//!   `pty_write` / `pty_read` / `pty_kill` from any other caller
//!   refuse with the mechanism's own `PTY-SESSION-NOT-FOUND` —
//!   a foreign session and an unknown id are deliberately
//!   indistinguishable — and `pty_list` shows only the caller's
//!   own sessions. No identity, no service: every `pty_*` call
//!   from an unidentified caller refuses.
//! * **Recording.** A successful spawn records its result in
//!   the caller's spawn trajectory, exactly as the trajectory
//!   gate records an executed call, so effect-shaped contracts
//!   (a spawn cap, a spawn-requires-effect rule) govern later
//!   spawns over the accumulated history. Failed spawns record
//!   nothing.
//!
//! Wire-shape delta from the intake crate's standalone schemas,
//! forced by this face's schema dialect ([`crate::schema`]):
//! the dialect enumerates every object schema's properties, so
//! a free-form `env` map is inexpressible; `env` travels as an
//! array of `{key, value}` objects. The mechanism is unchanged.

use std::collections::HashMap;
use std::sync::Arc;

use phlow_phlowgard::{Decision, Policy, ProposedAction, Trajectory};
use phlow_pty::{Manager, SessionInfo, SpawnRequest, Status};
use serde_json::{Map, Value, json};

use crate::trajectory::block_message;

/// Most per-caller spawn trajectories one service holds at
/// once — the trajectory gate's bound, restated for this face.
pub const PTY_TRAJECTORIES_MAX: usize = 64;

/// How one `pty_*` call ended, before the server wraps it in
/// its `CallOutcome`: a payload, a tool-level error (the result
/// carries `{status: "error", error}`), or a protocol refusal
/// (the call never executed — the shape a `decide()` block
/// takes at every phlow face).
pub enum PtyOutcome {
    /// The tool executed; the payload carries `"status": "ok"`.
    Ok(Value),
    /// The tool refused at the mechanism or ownership layer;
    /// the message carries the named refusal code.
    ToolError(String),
    /// The call never executed (no identity, gate block, gate
    /// failure, malformed arguments).
    Refuse(String),
}

/// The spawn gate: one phlowgard [`Policy`] and the live
/// per-caller trajectories evaluated against it. Only
/// `pty_spawn` is ever proposed here; the other four tools are
/// ownership-checked, not gated.
pub struct PtySpawnGate {
    policy: Arc<Policy>,
    sessions: HashMap<String, Trajectory>,
}

impl PtySpawnGate {
    /// A gate over an already-loaded policy.
    pub fn new(policy: Policy) -> PtySpawnGate {
        PtySpawnGate {
            policy: Arc::new(policy),
            sessions: HashMap::new(),
        }
    }

    /// Load a gate from policy TOML text, validating that the
    /// policy declares a contract for `pty_spawn`. A malformed
    /// policy or a missing contract is an error: `decide()`
    /// fails closed on an undeclared tool, so a gap would
    /// refuse every spawn at dispatch — the operator hears
    /// about it here, at load, instead.
    pub fn from_toml(text: &str) -> Result<PtySpawnGate, String> {
        let policy = Policy::from_toml(text).map_err(|err| err.to_string())?;
        let uncovered = policy.validate_coverage(&["pty_spawn".to_string()]);
        if !uncovered.is_empty() {
            return Err(format!(
                "policy declares no contract for: {}",
                uncovered.join(", ")
            ));
        }
        Ok(PtySpawnGate::new(policy))
    }

    /// Propose one spawn to the caller's trajectory. The
    /// trajectory records the proposal and the verdict itself;
    /// on `Allow` the caller executes the spawn and reports it
    /// through [`PtySpawnGate::record_spawn`]. An error is a
    /// gate failure (a full log) and fails closed.
    fn propose(&mut self, caller: &str, args: &Value) -> Result<Decision, String> {
        if !self.sessions.contains_key(caller) {
            if self.sessions.len() >= PTY_TRAJECTORIES_MAX {
                return Err(format!(
                    "phlowgard: pty spawn trajectory bound reached ({PTY_TRAJECTORIES_MAX}); \
                     refusing a new spawn trajectory"
                ));
            }
            self.sessions.insert(
                caller.to_string(),
                Trajectory::new(Arc::clone(&self.policy)),
            );
        }
        let action = ProposedAction::ToolCall {
            tool: "pty_spawn".to_string(),
            args: args.clone(),
        };
        self.sessions
            .get_mut(caller)
            .expect("trajectory just inserted")
            .propose(&action)
            .map_err(|err| format!("phlowgard: {err}"))
    }

    /// Record a successfully executed spawn's result — the
    /// contract's effects enter the caller's trajectory, so
    /// later spawns are decided over them.
    fn record_spawn(&mut self, caller: &str, digest: &str) -> Result<(), String> {
        let Some(session) = self.sessions.get_mut(caller) else {
            return Err("phlowgard: no spawn trajectory for a completed spawn".to_string());
        };
        session
            .record_tool_result("pty_spawn", digest)
            .map_err(|err| format!("phlowgard: {err}"))
    }
}

/// The PTY service behind the `pty_*` tools: the mechanism's
/// session table, the spawn gate, and the ownership map.
pub struct PtyService {
    manager: Manager,
    gate: PtySpawnGate,
    owners: HashMap<String, String>,
}

impl PtyService {
    /// A service over a loaded spawn gate.
    pub fn new(gate: PtySpawnGate) -> PtyService {
        PtyService {
            manager: Manager::new(),
            gate,
            owners: HashMap::new(),
        }
    }

    /// Build a service from policy TOML text (the operator's
    /// `PHLOW_PTY_POLICY` file body).
    pub fn from_toml(text: &str) -> Result<PtyService, String> {
        Ok(PtyService::new(PtySpawnGate::from_toml(text)?))
    }

    /// How many sessions the table currently tracks (any owner).
    pub fn session_count(&self) -> usize {
        self.manager.list().len()
    }

    /// Dispatch one validated `pty_*` call. `args` passed the
    /// catalog's strict schema; the explicit shape checks here
    /// are defense in depth, in the dispatch core's idiom.
    pub fn call(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        caller: Option<&str>,
    ) -> PtyOutcome {
        let Some(caller) = caller else {
            return PtyOutcome::Refuse("pty tools require an identified client".to_string());
        };
        match name {
            "pty_spawn" => self.spawn(caller, args),
            "pty_write" => self.write(caller, args),
            "pty_read" => self.read(caller, args),
            "pty_list" => self.list(caller),
            "pty_kill" => self.kill(caller, args),
            _ => PtyOutcome::Refuse(format!("unknown pty tool: {name}")),
        }
    }

    /// True when `id` names a live session owned by `caller`.
    /// Unknown and foreign ids are the same answer, by design.
    fn owns(&self, caller: &str, id: &str) -> bool {
        self.owners.get(id).is_some_and(|owner| owner == caller)
    }

    fn not_found(id: &str) -> PtyOutcome {
        PtyOutcome::ToolError(format!("PTY-SESSION-NOT-FOUND: no session with id {id}"))
    }

    fn spawn(&mut self, caller: &str, args: &Map<String, Value>) -> PtyOutcome {
        let request = match spawn_request(args) {
            Ok(request) => request,
            Err(reason) => return PtyOutcome::Refuse(reason),
        };
        let digest = match self.gate.propose(caller, &Value::Object(args.clone())) {
            Ok(Decision::Allow(info)) => info.digest,
            Ok(Decision::Block(info)) => {
                return PtyOutcome::Refuse(block_message(&info));
            }
            Err(reason) => return PtyOutcome::Refuse(reason),
        };
        match self.manager.spawn(&request) {
            Ok(info) => {
                self.owners.insert(info.id.clone(), caller.to_string());
                if let Err(reason) = self.gate.record_spawn(caller, &digest) {
                    // The spawn executed; its result could not
                    // be recorded (the trajectory filled at the
                    // boundary), so every later spawn proposal
                    // fails closed. Surface it on stderr, where
                    // this crate's diagnostics live, rather than
                    // rewriting a completed spawn into a refusal.
                    eprintln!("phlow-mcp: {reason}");
                }
                PtyOutcome::Ok(json!({"status": "ok", "session": session_value(&info)}))
            }
            Err(refusal) => PtyOutcome::ToolError(refusal.to_string()),
        }
    }

    fn write(&mut self, caller: &str, args: &Map<String, Value>) -> PtyOutcome {
        let Some(id) = args.get("id").and_then(|id| id.as_str()) else {
            return PtyOutcome::Refuse("pty_write: id must be a string".to_string());
        };
        let Some(data) = args.get("data").and_then(|data| data.as_str()) else {
            return PtyOutcome::Refuse("pty_write: data must be a string".to_string());
        };
        if !self.owns(caller, id) {
            return Self::not_found(id);
        }
        match self.manager.write(id, data) {
            Ok(()) => PtyOutcome::Ok(json!({"status": "ok", "id": id, "written": data.len()})),
            Err(refusal) => PtyOutcome::ToolError(refusal.to_string()),
        }
    }

    fn read(&mut self, caller: &str, args: &Map<String, Value>) -> PtyOutcome {
        let Some(id) = args.get("id").and_then(|id| id.as_str()) else {
            return PtyOutcome::Refuse("pty_read: id must be a string".to_string());
        };
        if !self.owns(caller, id) {
            return Self::not_found(id);
        }
        let offset = match optional_usize(args, "offset") {
            Ok(offset) => offset,
            Err(reason) => return PtyOutcome::Refuse(reason),
        };
        let limit = match optional_usize(args, "limit") {
            Ok(limit) => limit,
            Err(reason) => return PtyOutcome::Refuse(reason),
        };
        let pattern = args.get("pattern").and_then(|pattern| pattern.as_str());
        let ignore_case = args
            .get("ignore_case")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(false);
        match self.manager.read(id, offset, limit, pattern, ignore_case) {
            Ok(result) => PtyOutcome::Ok(json!({
                "status": "ok",
                "id": id,
                "lines": result.lines,
                "total_lines": result.total_lines,
                "offset": result.offset,
                "has_more": result.has_more,
            })),
            Err(refusal) => PtyOutcome::ToolError(refusal.to_string()),
        }
    }

    fn list(&mut self, caller: &str) -> PtyOutcome {
        let sessions: Vec<Value> = self
            .manager
            .list()
            .iter()
            .filter(|info| self.owns(caller, &info.id))
            .map(session_value)
            .collect();
        PtyOutcome::Ok(json!({"status": "ok", "sessions": sessions}))
    }

    fn kill(&mut self, caller: &str, args: &Map<String, Value>) -> PtyOutcome {
        let Some(id) = args.get("id").and_then(|id| id.as_str()) else {
            return PtyOutcome::Refuse("pty_kill: id must be a string".to_string());
        };
        if !self.owns(caller, id) {
            return Self::not_found(id);
        }
        let cleanup = args
            .get("cleanup")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(false);
        match self.manager.kill(id, cleanup) {
            Ok(info) => {
                if cleanup {
                    self.owners.remove(id);
                }
                PtyOutcome::Ok(json!({"status": "ok", "session": session_value(&info)}))
            }
            Err(refusal) => PtyOutcome::ToolError(refusal.to_string()),
        }
    }
}

/// One optional non-negative integer argument, in `usize`
/// range. Absent is `None`; present-but-not-a-non-negative-
/// integer is a refusal (the schema's `integer` admits
/// negatives the mechanism cannot use).
fn optional_usize(args: &Map<String, Value>, key: &str) -> Result<Option<usize>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("pty_read: {key} must be a non-negative integer")),
    }
}

/// Build the mechanism's spawn request from validated
/// arguments, refusing shapes the schema cannot express
/// (per-entry types inside `args` / `env`, a zero timeout).
fn spawn_request(args: &Map<String, Value>) -> Result<SpawnRequest, String> {
    let Some(command) = args.get("command").and_then(|command| command.as_str()) else {
        return Err("pty_spawn: command must be a string".to_string());
    };
    let Some(description) = args.get("description").and_then(|text| text.as_str()) else {
        return Err("pty_spawn: description must be a string".to_string());
    };
    let mut argv: Vec<String> = Vec::new();
    if let Some(items) = args.get("args") {
        let Some(items) = items.as_array() else {
            return Err("pty_spawn: args must be an array of strings".to_string());
        };
        for item in items {
            let Some(item) = item.as_str() else {
                return Err("pty_spawn: args must be an array of strings".to_string());
            };
            argv.push(item.to_string());
        }
    }
    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(entries) = args.get("env") {
        let Some(entries) = entries.as_array() else {
            return Err("pty_spawn: env must be an array of {key, value} objects".to_string());
        };
        for entry in entries {
            let (Some(key), Some(value)) = (
                entry.get("key").and_then(|key| key.as_str()),
                entry.get("value").and_then(|value| value.as_str()),
            ) else {
                return Err("pty_spawn: env must be an array of {key, value} objects".to_string());
            };
            env.push((key.to_string(), value.to_string()));
        }
    }
    let timeout_seconds = match args.get("timeout_seconds") {
        None => None,
        Some(value) => match value.as_u64() {
            Some(0) | None => {
                return Err("pty_spawn: timeout_seconds must be a positive integer".to_string());
            }
            Some(seconds) => Some(seconds),
        },
    };
    Ok(SpawnRequest {
        command: command.to_string(),
        args: argv,
        workdir: args
            .get("workdir")
            .and_then(|dir| dir.as_str())
            .map(str::to_string),
        env,
        title: args
            .get("title")
            .and_then(|title| title.as_str())
            .map(str::to_string),
        description: description.to_string(),
        timeout_seconds,
    })
}

/// Render one session as a JSON object (the `pty_*` result
/// shape): the mechanism's `SessionInfo`, field for field.
fn session_value(info: &SessionInfo) -> Value {
    let status = match info.status {
        Status::Running => "running",
        Status::Exited => "exited",
        Status::Killed => "killed",
    };
    json!({
        "id": info.id,
        "title": info.title,
        "description": info.description,
        "command": info.command,
        "args": info.args,
        "workdir": info.workdir,
        "status": status,
        "exit_code": info.exit_code,
        "pid": info.pid,
        "line_count": info.line_count,
        "timed_out": info.timed_out,
    })
}
