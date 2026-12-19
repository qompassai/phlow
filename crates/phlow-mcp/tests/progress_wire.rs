//! Wire proofs for the task-progress convention
//! (`ai.qompass/task-progress` rev `"1"`, `crate::progress`),
//! driven as raw JSON-RPC frames over an in-process duplex
//! against the real [`PhlowHandler`] — the tasks_wire rig, with
//! notification frames captured instead of skipped.
//!
//! Proven here:
//! * `server/discover` advertises the extension beside Tasks,
//!   with the revision and the design's bound values;
//! * a negotiating client's run carries progress on both
//!   channels: live, in the `_meta` of `notifications/tasks`,
//!   and as the floor, in the `_meta` of `tasks/get` — while
//!   the terminal `result` itself carries no progress data;
//! * a client that negotiates Tasks alone, and a client that
//!   declares the extension at a revision this server does not
//!   know, observe byte-identical plain SEP-2663: no progress
//!   payload anywhere, no notifications at all;
//! * a held (`input_required`) task's tail is empty (the
//!   design's §6: the run has not started), and fills once the
//!   operator releases it.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use phlow_mcp::progress::EXTENSION_ID;
use phlow_mcp::{McpRuntime, McpServer, PhlowHandler, RuntimeError};
use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

/// A runtime whose `run` blocks until the test releases the
/// gate, so `working` is observable; the run's report echoes
/// the task text (the tasks_wire rig's runtime).
struct GatedRuntime {
    gate: Option<mpsc::Receiver<()>>,
}

impl McpRuntime for GatedRuntime {
    fn run(&mut self, task: &str) -> Result<Value, RuntimeError> {
        if let Some(gate) = &self.gate {
            let _ = gate.recv();
        }
        Ok(json!({"status": "ok", "task": task}))
    }

    fn status(&mut self) -> Result<Value, RuntimeError> {
        Ok(json!({"status": "ok"}))
    }

    fn check(&mut self, _name: Option<&str>) -> Result<Value, RuntimeError> {
        Ok(json!({"status": "ok", "checks": []}))
    }

    fn close(&mut self) {}
}

/// The scripted client: raw frames, per-request `_meta` in the
/// modern shape, responses matched by id. Every frame read is
/// kept as raw text (so absence proofs can scan all of them),
/// and notification frames are buffered for inspection.
struct Wire {
    writer: WriteHalf<DuplexStream>,
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    next_id: u64,
    capabilities: Value,
    frames: Vec<String>,
    notifications: Vec<Value>,
}

impl Wire {
    fn meta(&self) -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "progress-wire-probe", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": self.capabilities,
        })
    }

    /// Read one frame, recording it; notifications are
    /// buffered, anything else is returned.
    async fn read_frame(&mut self, timeout: Duration) -> Option<Value> {
        let line = tokio::time::timeout(timeout, self.lines.next_line())
            .await
            .ok()?
            .expect("read line")?;
        self.frames.push(line.clone());
        let value: Value = serde_json::from_str(&line).expect("frame is JSON");
        if value.get("method").and_then(Value::as_str) == Some("notifications/tasks") {
            self.notifications.push(value);
            return None;
        }
        Some(value)
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut params = params;
        params
            .as_object_mut()
            .expect("params are an object")
            .insert("_meta".to_owned(), self.meta());
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.writer
            .write_all(frame.to_string().as_bytes())
            .await
            .expect("write frame");
        self.writer.write_all(b"\n").await.expect("write newline");
        self.writer.flush().await.expect("flush");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            // A `None` is a buffered notification (or a one-shot
            // read timeout): keep waiting for the response.
            let Some(value) = self.read_frame(Duration::from_secs(15)).await else {
                assert!(
                    Instant::now() < deadline,
                    "response to {method} within 15s; frames: {:?}",
                    self.frames
                );
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return value;
            }
        }
    }

    /// Wait until a `notifications/tasks` frame has been
    /// buffered (reading more frames as needed).
    async fn wait_for_notification(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(notification) = self.notifications.first() {
                return notification.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no notifications/tasks within 15s; frames: {:?}",
                self.frames
            );
            let _ = self.read_frame(Duration::from_secs(1)).await;
        }
    }

    /// Poll `tasks/get` until the task reaches a terminal
    /// state.
    async fn poll_until_terminal(&mut self, task_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let resp = self.request("tasks/get", json!({"taskId": task_id})).await;
            let status = resp["result"]["status"].as_str().unwrap_or_default();
            if matches!(status, "completed" | "failed" | "cancelled") {
                return resp;
            }
            assert!(
                Instant::now() < deadline,
                "task {task_id} never terminated; last response: {resp}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// The absence proof's scan: no frame this client ever
    /// received names the extension, and it got no task
    /// notifications at all.
    fn assert_no_progress_anywhere(&self) {
        assert!(
            self.notifications.is_empty(),
            "an unnegotiated client must receive no notifications/tasks: {:?}",
            self.notifications
        );
        for frame in &self.frames {
            assert!(
                !frame.contains(EXTENSION_ID),
                "an unnegotiated client must see no progress payload: {frame}"
            );
        }
    }
}

fn progress_capabilities(settings: Value) -> Value {
    json!({"extensions": {
        "io.modelcontextprotocol/tasks": {},
        "ai.qompass/task-progress": {"revision": "1", "settings": settings},
    }})
}

fn tasks_only_capabilities() -> Value {
    json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
}

async fn serve(
    handler: PhlowHandler<GatedRuntime>,
    capabilities: Value,
) -> (Wire, tokio::task::JoinHandle<()>) {
    let (client_side, server_side) = tokio::io::duplex(1024 * 1024);
    let (server_read, server_write) = tokio::io::split(server_side);
    let serve = tokio::spawn(async move {
        let transport = AsyncRwTransport::new_server(server_read, server_write);
        if let Ok(running) = handler.serve(transport).await {
            let _ = running.waiting().await;
        }
    });
    let (read, write) = tokio::io::split(client_side);
    let wire = Wire {
        writer: write,
        lines: BufReader::new(read).lines(),
        next_id: 0,
        capabilities,
        frames: Vec::new(),
        notifications: Vec::new(),
    };
    (wire, serve)
}

fn handler(runtime: GatedRuntime, require_approval: bool) -> PhlowHandler<GatedRuntime> {
    PhlowHandler::with_task_approval(
        std::sync::Arc::new(std::sync::Mutex::new(McpServer::new(runtime))),
        require_approval,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_advertises_progress_beside_tasks() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, false),
        tasks_only_capabilities(),
    )
    .await;
    let resp = wire.request("server/discover", json!({})).await;
    let extensions = &resp["result"]["capabilities"]["extensions"];
    assert!(
        extensions["io.modelcontextprotocol/tasks"].is_object(),
        "discover must advertise the tasks extension: {resp}"
    );
    let progress = &extensions["ai.qompass/task-progress"];
    assert!(progress.is_object(), "progress must be advertised: {resp}");
    assert_eq!(progress["revision"], "1", "{resp}");
    assert_eq!(progress["maxEventBytes"], 4096, "{resp}");
    assert_eq!(progress["maxEventsPerSecond"], 4, "{resp}");
    assert_eq!(progress["retainedEvents"], 128, "{resp}");
    assert_eq!(progress["retainedBytes"], 262144, "{resp}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn negotiated_run_carries_progress_live_and_floor() {
    let (release, gate) = mpsc::channel::<()>();
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: Some(gate) }, false),
        progress_capabilities(json!({"kinds": ["phase"], "minIntervalMs": 0})),
    )
    .await;

    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "build the thing"}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "task", "{resp}");
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();

    // Live channel: the run's phase event arrives in the
    // `_meta` of a `notifications/tasks`.
    let notification = wire.wait_for_notification().await;
    assert_eq!(notification["params"]["taskId"], task_id, "{notification}");
    let live = &notification["params"]["_meta"]["ai.qompass/task-progress"];
    assert!(live.is_object(), "live payload present: {notification}");
    assert_eq!(live["revision"], "1", "{notification}");
    assert_eq!(live["droppedEvents"], 0, "{notification}");
    assert_eq!(live["latestSeq"], 1, "{notification}");
    let events = live["events"].as_array().expect("live events");
    assert_eq!(events.len(), 1, "{notification}");
    assert_eq!(events[0]["kind"], "phase", "{notification}");
    assert_eq!(events[0]["name"], "run", "{notification}");
    assert_eq!(events[0]["seq"], 1, "{notification}");

    release.send(()).expect("release the run");
    let resp = wire.poll_until_terminal(&task_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");

    // Floor channel: the full retained tail rides the
    // `tasks/get` result `_meta`...
    let tail = &resp["result"]["_meta"]["ai.qompass/task-progress"];
    assert!(tail.is_object(), "floor payload present: {resp}");
    assert_eq!(tail["latestSeq"], 1, "{resp}");
    assert_eq!(tail["droppedEvents"], 0, "{resp}");
    let events = tail["events"].as_array().expect("tail events");
    assert_eq!(events.len(), 1, "{resp}");
    assert_eq!(events[0]["kind"], "phase", "{resp}");

    // ...while the terminal result itself carries no progress
    // data (the design's §4).
    assert!(
        resp["result"]["result"]["_meta"]["ai.qompass/task-progress"].is_null(),
        "the result payload must not carry progress: {resp}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_only_client_sees_no_progress_anywhere() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, false),
        tasks_only_capabilities(),
    )
    .await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "plain run"}}),
        )
        .await;
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let resp = wire.poll_until_terminal(&task_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");
    wire.assert_no_progress_anywhere();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_revision_is_not_negotiated() {
    let capabilities = json!({"extensions": {
        "io.modelcontextprotocol/tasks": {},
        "ai.qompass/task-progress": {"revision": "2", "settings": {}},
    }});
    let (mut wire, _serve) = serve(handler(GatedRuntime { gate: None }, false), capabilities).await;
    // Frame 0 is the discover response (the advertisement, shown
    // to every client); the absence proof below starts after it.
    let _ = wire.request("server/discover", json!({})).await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "future run"}}),
        )
        .await;
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let resp = wire.poll_until_terminal(&task_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");
    // The discover frame names the extension (it is the
    // advertisement, shown to every client); everything after
    // it must be plain SEP-2663 for this session.
    let frames_after_discover: Vec<&String> = wire.frames.iter().skip(1).collect();
    assert!(wire.notifications.is_empty(), "{:?}", wire.notifications);
    for frame in frames_after_discover {
        assert!(
            !frame.contains(EXTENSION_ID),
            "a different revision must receive nothing: {frame}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_task_tail_is_empty_until_release() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, true),
        progress_capabilities(json!({})),
    )
    .await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "held run"}}),
        )
        .await;
    assert_eq!(resp["result"]["status"], "input_required", "{resp}");
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();

    // The design's §6: a held task has emitted no run progress.
    let resp = wire.request("tasks/get", json!({"taskId": task_id})).await;
    let tail = &resp["result"]["_meta"]["ai.qompass/task-progress"];
    assert!(tail.is_object(), "floor payload present: {resp}");
    assert_eq!(
        tail["events"].as_array().expect("events").len(),
        0,
        "{resp}"
    );
    assert_eq!(tail["latestSeq"], 0, "{resp}");

    let resp = wire
        .request(
            "tasks/update",
            json!({
                "taskId": task_id,
                "inputResponses": {
                    "operator-approval": {"action": "accept", "content": {"decision": "approve"}}
                },
            }),
        )
        .await;
    assert!(resp.get("error").is_none(), "update must ack: {resp}");
    let resp = wire.poll_until_terminal(&task_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");
    let tail = &resp["result"]["_meta"]["ai.qompass/task-progress"];
    assert_eq!(tail["latestSeq"], 1, "{resp}");
    assert_eq!(tail["events"][0]["kind"], "phase", "{resp}");
}
