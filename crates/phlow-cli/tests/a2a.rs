//! The A2A face's gate semantics, end to end over real loopback
//! HTTP: a submitted task waits in the input-required state at the
//! operator-approval gate and does not run; approval releases the
//! stored original task text into the workflow; denial fails the
//! task with the typed refusal; a task with no text part is refused
//! before registration. The workflow runner is a stub — the gate is
//! what is under test here; the live control with the real runtime
//! is recorded in the lane record.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phlow_a2a::client::{A2aClient, ClientConfig};
use phlow_a2a::server::{A2aServer, ServerConfig};
use phlow_a2a::types::{Message, Role, Task, TaskState};
use phlow_cli::a2a::{ApprovalLedger, WorkflowExecutor, WorkflowRunner, build_card};
use serde_json::{Value, json};

/// A workflow runner that records its invocations and answers a
/// canned report.
struct StubRunner {
    calls: Arc<Mutex<Vec<String>>>,
}

impl WorkflowRunner for StubRunner {
    fn run_workflow(&mut self, task: &str) -> Value {
        self.calls.lock().unwrap().push(task.to_string());
        json!({"status": "ok", "task": task})
    }
}

/// A running face plus its operator ledger and the stub's call log.
struct Face {
    handle: phlow_a2a::server::ServerHandle,
    client: A2aClient,
    ledger: Arc<ApprovalLedger>,
    calls: Arc<Mutex<Vec<String>>>,
}

fn start_face() -> Face {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner: Arc<Mutex<dyn WorkflowRunner>> = Arc::new(Mutex::new(StubRunner {
        calls: calls.clone(),
    }));
    let (tx, _rx) = mpsc::channel();
    let ledger = Arc::new(ApprovalLedger::new(tx));
    let executor = Arc::new(WorkflowExecutor::new(runner, ledger.clone()));
    let config = ServerConfig {
        bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ..ServerConfig::default()
    };
    let handle = A2aServer::start(config, build_card(), executor).unwrap();
    let client = A2aClient::new(
        &handle.url(),
        ClientConfig {
            timeout: Duration::from_secs(10),
            ..ClientConfig::default()
        },
    )
    .unwrap();
    Face {
        handle,
        client,
        ledger,
        calls,
    }
}

/// A follow-up message to an existing task.
fn continuation(task_id: &str, text: &str) -> Message {
    let mut message = Message::text(&format!("cont-{task_id}"), text);
    message.task_id = Some(task_id.to_string());
    message
}

/// The task's status message text, when it carries one.
fn status_text(task: &Task) -> String {
    task.status
        .message
        .as_ref()
        .map(|message| message.text_contents().join(" "))
        .unwrap_or_default()
}

#[test]
fn approval_gate_holds_releases_and_refuses() {
    let face = start_face();

    // Arm 2 (the wait): a fresh task pauses at the gate and the
    // workflow does not run.
    let task = face
        .client
        .send_message(&Message::text("m-1", "fix the thing"))
        .unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired);
    assert!(status_text(&task).contains("operator-approval gate"));
    assert!(face.calls.lock().unwrap().is_empty());
    let fetched = face.client.get_task(&task.id, None).unwrap();
    assert_eq!(fetched.status.state, TaskState::InputRequired);

    // A follow-up while still unapproved re-pauses; nothing runs.
    let again = face
        .client
        .send_message(&continuation(&task.id, "go on then"))
        .unwrap();
    assert_eq!(again.status.state, TaskState::InputRequired);
    assert!(face.calls.lock().unwrap().is_empty());

    // Arm 1 (approve): the stored original text runs; the report is
    // the task's artifact.
    face.ledger.decide(&task.id, true).unwrap();
    let done = face
        .client
        .send_message(&continuation(&task.id, "approved, proceed"))
        .unwrap();
    assert_eq!(done.status.state, TaskState::Completed);
    assert_eq!(
        face.calls.lock().unwrap().as_slice(),
        ["fix the thing".to_string()]
    );
    assert_eq!(done.artifacts.len(), 1);
    let artifact = &done.artifacts[0];
    assert_eq!(artifact.name.as_deref(), Some("workflow-report"));
    assert_eq!(
        artifact.parts[0].data,
        Some(json!({"status": "ok", "task": "fix the thing"}))
    );

    // Arm 3 (deny): the task fails with the typed refusal and the
    // workflow never runs for it.
    let second = face
        .client
        .send_message(&Message::text("m-2", "a second job"))
        .unwrap();
    assert_eq!(second.status.state, TaskState::InputRequired);
    face.ledger.decide(&second.id, false).unwrap();
    let denied = face
        .client
        .send_message(&continuation(&second.id, "proceed anyway"))
        .unwrap();
    assert_eq!(denied.status.state, TaskState::Failed);
    assert!(status_text(&denied).contains("operator approval denied"));
    assert_eq!(face.calls.lock().unwrap().len(), 1);

    // Malformed: a data-only message is refused before
    // registration; the task fails with the no-text refusal.
    let malformed = Message {
        message_id: "m-3".to_string(),
        role: Role::User,
        parts: vec![phlow_a2a::types::Part::data(json!({"not": "text"}))],
        context_id: None,
        task_id: None,
        reference_task_ids: Vec::new(),
        extensions: Vec::new(),
        metadata: None,
    };
    let refused = face.client.send_message(&malformed).unwrap();
    assert_eq!(refused.status.state, TaskState::Failed);
    assert!(status_text(&refused).contains("no text part"));
    assert_eq!(face.calls.lock().unwrap().len(), 1);

    face.handle.stop();
}
