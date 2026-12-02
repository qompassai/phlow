//! The A2A server face: `phlow a2a-serve`.
//!
//! Plain words: this module wires `phlow-a2a`'s loopback HTTP
//! server into the shipped binary. The executor semantics are the
//! Owner's ruling of 2026-12-02: an inbound A2A task runs the
//! bounded planner → coder → reviewer workflow on the same shared
//! safe runtime the CLI, TUI, and MCP surfaces use — there is no
//! second execution path — and operator-approved checks are the
//! gate.
//!
//! The mapping (A2A → workflow):
//! - The task message's text parts, joined with single spaces, are
//!   the workflow task text — the same string `phlow run` takes.
//! - The workflow's JSON report (planner, coder, host
//!   verification, reviewer) is the task's single artifact,
//!   `workflow-report`, carried as a data part.
//! - Executor errors fail the task with the reason as its status
//!   message; nothing is ever half-run.
//!
//! The operator-approval gate: checks and writes inside a workflow
//! are operator-approved exactly as on every other surface — the
//! operator-reviewed TOML config names them, their binaries are
//! pinned by path and SHA-256, and `--trusted` arms them; an A2A
//! task cannot widen any of that. On top of that, because the A2A
//! caller is not the operator, a task does not start at all until
//! the operator approves it at this process's terminal: the
//! executor registers the task with the [`ApprovalLedger`] and
//! pauses it in the A2A `input-required` state
//! (`TASK_STATE_INPUT_REQUIRED`) — the operator-approval wait —
//! with a status message naming the gate. The operator decides at
//! the serving terminal (`approve <task-id>` / `deny <task-id>`);
//! a follow-up message to an approved task starts the run with the
//! stored original task text, a denied task fails with a typed
//! refusal, and an unapproved task simply stays in the wait.
//! Approval can never arrive over the A2A surface itself, and a
//! decision, once made, is final.
//!
//! Posture of the shipped face (this rung):
//! - Loopback only: the bind is `127.0.0.1:<port>` and no bearer
//!   tokens are configured; the crate refuses non-loopback binds
//!   without tokens, so this face cannot bind externally.
//! - No flowguard policy is configured (the operator config has no
//!   flowguard policy source), so trajectories are off and gated
//!   outbound sends refuse by name — fail-closed; this executor
//!   makes no outbound sends in any case.
//! - The runtime's joint-attention board is shared with the
//!   server, the same board `serve` shares with the MCP server.
//! - Closing stdin does not stop the face; `quit` on the console
//!   or SIGTERM does.

use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phlow_a2a::PROTOCOL_VERSION;
use phlow_a2a::server::{A2aServer, AgentExecutor, ExecCx, ServerConfig};
use phlow_a2a::types::{
    AgentCapabilities, AgentCard, AgentInterface, AgentProvider, AgentSkill, Artifact, Message,
    Part,
};
use serde_json::Value;

use crate::wiring::ProductionRuntime;

/// The ledger's capacity: the task store's own bound
/// (`phlow-a2a`'s `TASKS_MAX`), restated here because the store
/// does not export it.
const LEDGER_MAX: usize = 1024;

/// The served card's version: the card of record's version
/// (`server.json`, `.well-known/agent-card.json`).
const CARD_VERSION: &str = "0.1.2";

/// Typed refusal: the task message carried no text to run.
const NO_TASK_TEXT: &str = "task message carries no text part: an A2A task \
    for phlow is task text for the bounded workflow; nothing was \
    registered and nothing ran";

/// Typed refusal: the operator denied the task at the terminal.
const APPROVAL_DENIED: &str = "operator approval denied: the operator \
    refused this task at the a2a-serve terminal; the workflow was not run";

/// The A2A face's port configuration, from `PHLOW_A2A_PORT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct A2aConfig {
    /// The loopback port to bind.
    pub port: u16,
}

impl A2aConfig {
    /// Read the configuration from the environment. Unset or empty
    /// means the face is off; a malformed value is an error, never
    /// a silent default (mirrors the lumen face's port gate).
    pub fn from_env() -> Result<Option<A2aConfig>, String> {
        let raw = std::env::var("PHLOW_A2A_PORT").ok();
        parse_port(raw.as_deref()).map(|port| port.map(|port| A2aConfig { port }))
    }
}

/// Parse a port value: unset/empty → `None` (face off); a value in
/// `1..=65535` → that port; anything else → a named error.
pub fn parse_port(raw: Option<&str>) -> Result<Option<u16>, String> {
    match raw {
        None => Ok(None),
        Some("") => Ok(None),
        Some(text) => text
            .parse::<u16>()
            .ok()
            .filter(|port| *port >= 1)
            .map(Some)
            .ok_or_else(|| "PHLOW_A2A_PORT must be 1..=65535".to_string()),
    }
}

/// Resolve the port to serve on: the `--a2a-port` flag wins over
/// `PHLOW_A2A_PORT`; neither set means the face stays off.
pub fn resolve_port(flag: Option<u16>) -> Result<Option<u16>, String> {
    match flag {
        Some(0) => Err("--a2a-port must be 1..=65535".to_string()),
        Some(port) => Ok(Some(port)),
        None => A2aConfig::from_env().map(|config| config.map(|config| config.port)),
    }
}

/// One task's position at the operator-approval gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalState {
    /// Registered, awaiting the operator's decision.
    Pending,
    /// The operator approved the task at the terminal.
    Approved,
    /// The operator denied the task at the terminal.
    Denied,
}

impl ApprovalState {
    /// The state's console name.
    pub fn name(self) -> &'static str {
        match self {
            ApprovalState::Pending => "pending",
            ApprovalState::Approved => "approved",
            ApprovalState::Denied => "denied",
        }
    }
}

/// A registered task: its original text and its gate state.
struct ApprovalEntry {
    task_text: String,
    state: ApprovalState,
}

/// The operator-approval ledger: every task the executor has seen,
/// keyed by A2A task id, with the operator's decision. Registration
/// announces itself on the notice channel (the console prints it);
/// decisions are made only through [`ApprovalLedger::decide`],
/// which only the serving terminal calls.
pub struct ApprovalLedger {
    entries: Mutex<HashMap<String, ApprovalEntry>>,
    notices: mpsc::Sender<String>,
}

impl ApprovalLedger {
    /// A ledger whose registrations are announced on `notices`.
    pub fn new(notices: mpsc::Sender<String>) -> ApprovalLedger {
        ApprovalLedger {
            entries: Mutex::new(HashMap::new()),
            notices,
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, ApprovalEntry>>, String> {
        self.entries
            .lock()
            .map_err(|_| "approval ledger lock poisoned".to_string())
    }

    /// Register a task as pending and announce it to the operator.
    /// Registering the same task twice is refused — the stored
    /// task text is the text that will run, and it never changes.
    pub fn register(&self, task_id: &str, task_text: &str) -> Result<(), String> {
        {
            let mut entries = self.lock()?;
            if entries.contains_key(task_id) {
                return Err(format!(
                    "task {task_id} is already registered with the approval ledger"
                ));
            }
            if entries.len() >= LEDGER_MAX {
                return Err("approval ledger is full; refusing a new task".to_string());
            }
            entries.insert(
                task_id.to_string(),
                ApprovalEntry {
                    task_text: task_text.to_string(),
                    state: ApprovalState::Pending,
                },
            );
        }
        let _ = self.notices.send(format!(
            "approval requested: task {task_id} awaits an operator decision — {}",
            summarize(task_text)
        ));
        Ok(())
    }

    /// The task's gate state, when the ledger knows the task.
    pub fn state(&self, task_id: &str) -> Option<ApprovalState> {
        self.lock().ok()?.get(task_id).map(|entry| entry.state)
    }

    /// The task's stored original text, when known.
    pub fn task_text(&self, task_id: &str) -> Option<String> {
        self.lock()
            .ok()?
            .get(task_id)
            .map(|entry| entry.task_text.clone())
    }

    /// Record the operator's decision. Unknown tasks are refused
    /// by name; a decided task cannot be re-decided.
    pub fn decide(&self, task_id: &str, approve: bool) -> Result<ApprovalState, String> {
        let mut entries = self.lock()?;
        let entry = entries
            .get_mut(task_id)
            .ok_or_else(|| format!("no task {task_id} is registered with the approval ledger"))?;
        if entry.state != ApprovalState::Pending {
            return Err(format!(
                "task {task_id} is already {} — operator decisions are final",
                entry.state.name()
            ));
        }
        entry.state = if approve {
            ApprovalState::Approved
        } else {
            ApprovalState::Denied
        };
        Ok(entry.state)
    }

    /// The ids of tasks still awaiting a decision, sorted.
    pub fn pending(&self) -> Vec<String> {
        let Ok(entries) = self.lock() else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .iter()
            .filter(|(_, entry)| entry.state == ApprovalState::Pending)
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }
}

/// A one-line, length-bounded summary of a task for the console.
fn summarize(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    let mut out: String = flat.chars().take(120).collect();
    if flat.chars().count() > 120 {
        out.push('…');
    }
    out
}

/// The workflow-running seam behind the executor: the production
/// implementation is the shared runtime itself; tests substitute a
/// stub so the gate semantics are proven without a model.
pub trait WorkflowRunner: Send {
    /// Run one task through the bounded workflow; the workflow's
    /// JSON report is the return value.
    fn run_workflow(&mut self, task: &str) -> Value;

    /// Polite shutdown hook (the runtime closes its editor bridge
    /// and outcome store); a no-op for stubs.
    fn close(&mut self) {}
}

impl WorkflowRunner for ProductionRuntime {
    fn run_workflow(&mut self, task: &str) -> Value {
        self.run(task)
    }

    fn close(&mut self) {
        ProductionRuntime::close(self);
    }
}

/// The A2A executor: inbound tasks → the operator-approval gate →
/// the bounded workflow, per the module docs.
pub struct WorkflowExecutor {
    runner: Arc<Mutex<dyn WorkflowRunner>>,
    ledger: Arc<ApprovalLedger>,
}

impl WorkflowExecutor {
    /// An executor running workflows on `runner`, gated by
    /// `ledger`.
    pub fn new(
        runner: Arc<Mutex<dyn WorkflowRunner>>,
        ledger: Arc<ApprovalLedger>,
    ) -> WorkflowExecutor {
        WorkflowExecutor { runner, ledger }
    }

    /// Run an approved task's stored text and return its report as
    /// the task's single artifact.
    fn run_approved(&self, task_text: &str) -> Result<Vec<Artifact>, String> {
        let report = {
            let mut runner = self
                .runner
                .lock()
                .map_err(|_| "workflow runner lock poisoned".to_string())?;
            runner.run_workflow(task_text)
        };
        Ok(vec![Artifact {
            artifact_id: String::new(),
            name: Some("workflow-report".to_string()),
            description: Some(
                "The bounded workflow's JSON report: planner, coder, host \
                 verification, reviewer."
                    .to_string(),
            ),
            parts: vec![Part::data(report)],
            extensions: Vec::new(),
            metadata: None,
        }])
    }
}

impl AgentExecutor for WorkflowExecutor {
    fn execute(&self, cx: &mut ExecCx, message: &Message) -> Result<Vec<Artifact>, String> {
        match self.ledger.state(&cx.task_id) {
            Some(ApprovalState::Approved) => {
                let task_text = self
                    .ledger
                    .task_text(&cx.task_id)
                    .ok_or_else(|| format!("approval ledger lost task {}", cx.task_id))?;
                self.run_approved(&task_text)
            }
            Some(ApprovalState::Denied) => Err(APPROVAL_DENIED.to_string()),
            Some(ApprovalState::Pending) => {
                cx.require_input(approval_wait_message(&cx.task_id));
                Ok(Vec::new())
            }
            None => {
                let task_text = message.text_contents().join(" ").trim().to_string();
                if task_text.is_empty() {
                    return Err(NO_TASK_TEXT.to_string());
                }
                self.ledger.register(&cx.task_id, &task_text)?;
                cx.require_input(approval_wait_message(&cx.task_id));
                Ok(Vec::new())
            }
        }
    }
}

/// The status message a task waits under: it names the gate, the
/// waiting state, and the operator's console commands.
fn approval_wait_message(task_id: &str) -> Message {
    Message::agent_text(
        &format!("operator-approval-{task_id}"),
        &format!(
            "operator approval required: task {task_id} is held at the \
             operator-approval gate in the input-required state \
             (TASK_STATE_INPUT_REQUIRED) and its workflow has not run. The \
             operator approves or denies it at the phlow a2a-serve terminal \
             (`approve {task_id}` / `deny {task_id}`); after approval, send a \
             follow-up message to this task to start the run. Unapproved \
             tasks stay queued in this state."
        ),
    )
}

/// The card the shipped face serves. The interface URL carries an
/// ephemeral authority; the server rewrites it to the bound
/// loopback address in the served card.
pub fn build_card() -> AgentCard {
    AgentCard {
        name: "Phlow".to_string(),
        description: "Phlow's bounded agent workflow (planner, coder, \
            reviewer) over one shared safe runtime. An inbound A2A task \
            runs that workflow with operator-approved checks as the gate: \
            the task waits in the input-required state until the operator \
            approves it at the serving terminal, and its result is the \
            workflow's JSON report."
            .to_string(),
        supported_interfaces: vec![AgentInterface {
            url: "http://127.0.0.1:0/".to_string(),
            protocol_binding: "JSONRPC".to_string(),
            protocol_version: PROTOCOL_VERSION.to_string(),
            tenant: None,
        }],
        provider: Some(AgentProvider {
            organization: "Qompass AI".to_string(),
            url: Some("https://qompass.ai".to_string()),
        }),
        version: CARD_VERSION.to_string(),
        documentation_url: Some("https://github.com/qompassai/phlow".to_string()),
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            extensions: Vec::new(),
        },
        security_schemes: BTreeMap::new(),
        security: Vec::new(),
        default_input_modes: vec!["text/plain".to_string()],
        default_output_modes: vec!["application/json".to_string()],
        skills: vec![AgentSkill {
            id: "agent-workflows".to_string(),
            name: "Agent workflows".to_string(),
            description: "Run a bounded planner, coder, reviewer workflow \
                in the operator's workspace. Execution starts only after \
                operator approval at the serving terminal; checks run only \
                as the operator's config approves them."
                .to_string(),
            tags: vec!["agents".to_string(), "workflows".to_string()],
            examples: vec!["Fix the failing test in this workspace".to_string()],
            input_modes: Vec::new(),
            output_modes: Vec::new(),
        }],
        icon_url: None,
        signatures: Vec::new(),
    }
}

/// Serve the A2A face until the operator quits (console `quit`) or
/// the process is terminated. Exit code 0 on a clean serve
/// (including the face-off case); a startup failure is an `Err`
/// naming the cause.
pub fn serve_a2a(runtime: ProductionRuntime, flag_port: Option<u16>) -> Result<i32, String> {
    let Some(port) = resolve_port(flag_port)? else {
        eprintln!(
            "Phlow: the A2A face is off: pass --a2a-port or set PHLOW_A2A_PORT for a2a-serve"
        );
        return Ok(0);
    };
    let board = runtime.attention_board();
    let runner: Arc<Mutex<dyn WorkflowRunner>> = Arc::new(Mutex::new(runtime));
    let (notice_tx, notice_rx) = mpsc::channel::<String>();
    let ledger = Arc::new(ApprovalLedger::new(notice_tx));
    let executor = Arc::new(WorkflowExecutor::new(runner.clone(), ledger.clone()));
    let config = ServerConfig {
        bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        agent_id: "phlow".to_string(),
        board,
        // A blocking SendMessage must be able to observe a whole
        // bounded run; the workflow's own config bounds are the cap.
        request_timeout: Duration::from_secs(3600),
        ..ServerConfig::default()
    };
    let handle = A2aServer::start(config, build_card(), executor)
        .map_err(|err| format!("A2A face failed to start: {err}"))?;
    eprintln!(
        "Phlow: A2A face serving at {} (loopback only)",
        handle.url()
    );
    eprintln!(
        "Phlow: A2A tasks wait for operator approval here: \
         pending | approve <task-id> | deny <task-id> | quit"
    );
    std::thread::spawn(move || {
        while let Ok(line) = notice_rx.recv() {
            eprintln!("Phlow a2a: {line}");
        }
    });
    let (quit_tx, quit_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || run_console(ledger, quit_tx));
    let _ = quit_rx.recv();
    handle.stop();
    if let Ok(mut runner) = runner.lock() {
        runner.close();
    }
    Ok(0)
}

/// The operator console: one command per line on stdin. Closing
/// stdin parks the console — the face keeps serving until `quit`
/// or SIGTERM.
fn run_console(ledger: Arc<ApprovalLedger>, quit: mpsc::Sender<()>) {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        match lines.next() {
            Some(Ok(line)) => {
                let mut words = line.split_whitespace();
                match (words.next(), words.next(), words.next()) {
                    (Some("approve"), Some(id), None) => report_decision(&ledger, id, true),
                    (Some("deny"), Some(id), None) => report_decision(&ledger, id, false),
                    (Some("pending"), None, None) => {
                        let pending = ledger.pending();
                        if pending.is_empty() {
                            eprintln!("Phlow a2a: no tasks await an operator decision");
                        } else {
                            for id in pending {
                                eprintln!("Phlow a2a: pending: {id}");
                            }
                        }
                    }
                    (Some("quit"), None, None) => {
                        let _ = quit.send(());
                        return;
                    }
                    (None, None, None) => {}
                    _ => {
                        eprintln!(
                            "Phlow a2a: commands: pending | approve <task-id> | \
                             deny <task-id> | quit"
                        );
                    }
                }
            }
            Some(Err(_)) | None => loop {
                std::thread::park();
            },
        }
    }
}

/// Print the outcome of one console decision.
fn report_decision(ledger: &ApprovalLedger, task_id: &str, approve: bool) {
    match ledger.decide(task_id, approve) {
        Ok(state) => eprintln!("Phlow a2a: task {task_id} {}", state.name()),
        Err(err) => eprintln!("Phlow a2a: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_parsing_is_fail_closed_by_name() {
        assert_eq!(parse_port(None).unwrap(), None);
        assert_eq!(parse_port(Some("")).unwrap(), None);
        assert_eq!(parse_port(Some("8080")).unwrap(), Some(8080));
        for bad in ["0", "65536", "abc", "-1", "8 0"] {
            let err = parse_port(Some(bad)).unwrap_err();
            assert!(err.contains("PHLOW_A2A_PORT"), "{bad}: {err}");
        }
    }

    #[test]
    fn flag_port_zero_is_refused_by_name() {
        assert_eq!(resolve_port(Some(8080)).unwrap(), Some(8080));
        let err = resolve_port(Some(0)).unwrap_err();
        assert!(err.contains("--a2a-port"), "{err}");
    }

    #[test]
    fn ledger_decisions_are_final_and_named() {
        let (tx, _rx) = mpsc::channel();
        let ledger = ApprovalLedger::new(tx);
        assert_eq!(ledger.state("t-1"), None);
        assert!(ledger.decide("t-1", true).is_err());
        ledger.register("t-1", "fix the thing").unwrap();
        assert_eq!(ledger.state("t-1"), Some(ApprovalState::Pending));
        assert_eq!(ledger.pending(), vec!["t-1".to_string()]);
        assert!(ledger.register("t-1", "other text").is_err());
        assert_eq!(ledger.task_text("t-1").as_deref(), Some("fix the thing"));
        assert_eq!(ledger.decide("t-1", true).unwrap(), ApprovalState::Approved);
        assert!(ledger.pending().is_empty());
        let err = ledger.decide("t-1", false).unwrap_err();
        assert!(err.contains("already approved"), "{err}");
    }

    #[test]
    fn served_card_declares_one_skill_and_the_gate() {
        let card = build_card();
        assert_eq!(card.name, "Phlow");
        assert_eq!(card.version, CARD_VERSION);
        assert_eq!(card.supported_interfaces.len(), 1);
        let iface = &card.supported_interfaces[0];
        assert_eq!(iface.protocol_binding, "JSONRPC");
        assert_eq!(iface.protocol_version, PROTOCOL_VERSION);
        assert!(card.capabilities.streaming);
        assert!(!card.capabilities.push_notifications);
        assert_eq!(card.skills.len(), 1);
        assert_eq!(card.skills[0].id, "agent-workflows");
        assert!(card.description.contains("operator"));
    }
}
