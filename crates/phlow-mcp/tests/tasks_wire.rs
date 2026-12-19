//! Wire proofs for the MCP Tasks extension (SEP-2663), driven
//! as raw JSON-RPC frames over an in-process duplex against the
//! real [`PhlowHandler`] — the same handler `serve_stdio` serves,
//! minus the era guard (whose treatment of `tasks/*` frames is
//! the guard's own unit-test surface: they forward verbatim).
//!
//! Proven here:
//! * `server/discover` advertises the extension;
//! * a Tasks-negotiating client's `phlow_run` becomes a task
//!   (`resultType: "task"`), polls `working`, and lands
//!   `completed` carrying the run's real result;
//! * with the operator-approval hold armed, a task is created
//!   `input_required`, is denied into `failed` with the typed
//!   refusal, and — on a second task — approved through
//!   `tasks/update` into `completed`;
//! * a held task cancels through `tasks/cancel`;
//! * a client that does not negotiate the extension keeps the
//!   synchronous behaviour exactly, and non-task-capable tools
//!   stay synchronous even for negotiating clients;
//! * an unknown task id is a `-32602` refusal.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use phlow_mcp::{McpRuntime, McpServer, PhlowHandler, RuntimeError};
use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

/// A runtime whose `run` blocks until the test releases the
/// gate, so `working` is observable; the run's report echoes the
/// task text so the completed payload can be tied to the call.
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
/// modern shape, responses matched by id (notifications and any
/// other frames are skipped).
struct Wire {
    writer: WriteHalf<DuplexStream>,
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    next_id: u64,
    capabilities: Value,
}

impl Wire {
    fn meta(&self) -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "tasks-wire-probe", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": self.capabilities,
        })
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
        loop {
            let line = tokio::time::timeout(Duration::from_secs(15), self.lines.next_line())
                .await
                .expect("response within 15s")
                .expect("read line")
                .expect("the server closed the stream");
            let value: Value = serde_json::from_str(&line).expect("response frame is JSON");
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return value;
            }
        }
    }

    /// Poll `tasks/get` until the task reaches a terminal state.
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
}

fn tasks_capabilities() -> Value {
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
async fn discover_advertises_the_tasks_extension() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, false),
        tasks_capabilities(),
    )
    .await;
    let resp = wire.request("server/discover", json!({})).await;
    let extensions = &resp["result"]["capabilities"]["extensions"];
    assert!(
        extensions["io.modelcontextprotocol/tasks"].is_object(),
        "discover must advertise the tasks extension: {resp}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_lifecycle_end_to_end() {
    let (release, gate) = mpsc::channel::<()>();
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: Some(gate) }, false),
        tasks_capabilities(),
    )
    .await;

    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "build the thing"}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "task", "{resp}");
    assert_eq!(resp["result"]["status"], "working", "{resp}");
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();

    // The gate is shut: the task is durably `working`.
    let resp = wire.request("tasks/get", json!({"taskId": task_id})).await;
    assert_eq!(resp["result"]["status"], "working", "{resp}");

    release.send(()).expect("release the run");
    let resp = wire.poll_until_terminal(&task_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");
    let result = &resp["result"]["result"];
    assert_eq!(result["isError"], false, "{resp}");
    assert_eq!(result["structuredContent"]["status"], "ok", "{resp}");
    assert_eq!(
        result["structuredContent"]["task"], "build the thing",
        "{resp}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_hold_denies_and_approves_through_tasks_update() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, true),
        tasks_capabilities(),
    )
    .await;

    // Denied: the task is created held, and the denial fails it
    // with the typed refusal; the workflow never runs.
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "denied run"}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "task", "{resp}");
    assert_eq!(resp["result"]["status"], "input_required", "{resp}");
    let denied_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();

    let resp = wire
        .request("tasks/get", json!({"taskId": denied_id}))
        .await;
    assert_eq!(resp["result"]["status"], "input_required", "{resp}");
    let input_requests = &resp["result"]["inputRequests"];
    assert!(
        input_requests["operator-approval"].is_object(),
        "the approval elicitation must be surfaced: {resp}"
    );

    let resp = wire
        .request(
            "tasks/update",
            json!({
                "taskId": denied_id,
                "inputResponses": {
                    "operator-approval": {"action": "accept", "content": {"decision": "deny"}}
                },
            }),
        )
        .await;
    assert!(resp.get("error").is_none(), "update must ack: {resp}");
    let resp = wire
        .request("tasks/get", json!({"taskId": denied_id}))
        .await;
    assert_eq!(resp["result"]["status"], "failed", "{resp}");
    let message = resp["result"]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("operator approval denied"),
        "the denial must be the typed refusal: {resp}"
    );

    // Approved: the held call is released and runs to completion.
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "approved run"}}),
        )
        .await;
    let approved_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let resp = wire
        .request(
            "tasks/update",
            json!({
                "taskId": approved_id,
                "inputResponses": {
                    "operator-approval": {"action": "accept", "content": {"decision": "approve"}}
                },
            }),
        )
        .await;
    assert!(resp.get("error").is_none(), "update must ack: {resp}");
    let resp = wire.poll_until_terminal(&approved_id).await;
    assert_eq!(resp["result"]["status"], "completed", "{resp}");
    assert_eq!(
        resp["result"]["result"]["structuredContent"]["task"], "approved run",
        "{resp}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_held_task_and_unknown_task_refusal() {
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, true),
        tasks_capabilities(),
    )
    .await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "never runs"}}),
        )
        .await;
    let task_id = resp["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let resp = wire
        .request("tasks/cancel", json!({"taskId": task_id}))
        .await;
    assert!(resp.get("error").is_none(), "cancel must ack: {resp}");
    let resp = wire.request("tasks/get", json!({"taskId": task_id})).await;
    assert_eq!(resp["result"]["status"], "cancelled", "{resp}");

    let resp = wire
        .request("tasks/get", json!({"taskId": "task-999-999"}))
        .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
}

/// The Owner's trial-and-compare discipline (2026-12-09 21:07
/// PT): the same workload driven both ways — synchronous
/// `tools/call` and the Tasks surface — with the outcomes
/// compared on correctness, round-trips, and failure modes. The
/// comparison is recorded in the lane's completion record; this
/// test is its executable half.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn comparison_sync_vs_task_same_workload() {
    // Synchronous leg: one request, the complete result.
    let (mut sync_wire, _serve) =
        serve(handler(GatedRuntime { gate: None }, false), json!({})).await;
    let sync_resp = sync_wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "compare me"}}),
        )
        .await;
    let sync_requests = sync_wire.next_id;
    assert_eq!(sync_resp["result"]["resultType"], "complete", "{sync_resp}");

    // Task leg: one create plus polls until terminal.
    let (mut task_wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, false),
        tasks_capabilities(),
    )
    .await;
    let created = task_wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "compare me"}}),
        )
        .await;
    assert_eq!(created["result"]["resultType"], "task", "{created}");
    let task_id = created["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let task_resp = task_wire.poll_until_terminal(&task_id).await;
    let task_requests = task_wire.next_id;

    // Correctness: the terminal task payload is the synchronous
    // result, byte-for-byte at the JSON level.
    assert_eq!(task_resp["result"]["status"], "completed", "{task_resp}");
    assert_eq!(
        task_resp["result"]["result"], sync_resp["result"],
        "task and sync results must be identical for the same workload"
    );
    // Round-trips: the task shape costs strictly more requests
    // (create + at least one poll) for the same result — the
    // price of the durable handle, paid only by clients that
    // negotiated the extension.
    assert!(
        task_requests > sync_requests,
        "task leg used {task_requests} requests vs sync {sync_requests}"
    );

    // Failure modes: a schema refusal is identical on both
    // surfaces and creates no task on either.
    for capabilities in [json!({}), tasks_capabilities()] {
        let (mut wire, _serve) =
            serve(handler(GatedRuntime { gate: None }, false), capabilities).await;
        let resp = wire
            .request("tools/call", json!({"name": "phlow_run", "arguments": {}}))
            .await;
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("task"),
            "both surfaces refuse with the schema message: {resp}"
        );
    }
}

/// The approval hold lives only on the task surface: with the
/// hold armed, an unnegotiated client still runs synchronously
/// (today's behaviour exactly — the hold cannot leak into a
/// shape the client never opted into), while a negotiating
/// client's task is held (proven in the approval test above).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn comparison_approval_hold_does_not_leak_into_sync_shape() {
    let (mut wire, _serve) = serve(handler(GatedRuntime { gate: None }, true), json!({})).await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "sync despite the hold"}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "complete", "{resp}");
    assert_eq!(
        resp["result"]["structuredContent"]["status"], "ok",
        "{resp}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unnegotiated_clients_and_short_tools_stay_synchronous() {
    // No extension declared: phlow_run answers synchronously,
    // exactly as before the extension existed.
    let (mut wire, _serve) = serve(handler(GatedRuntime { gate: None }, false), json!({})).await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_run", "arguments": {"task": "sync run"}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "complete", "{resp}");
    assert_eq!(
        resp["result"]["structuredContent"]["status"], "ok",
        "{resp}"
    );
    assert_eq!(
        resp["result"]["structuredContent"]["task"], "sync run",
        "{resp}"
    );

    // A negotiating client calling a non-task-capable tool also
    // answers synchronously: only phlow_run becomes a task.
    let (mut wire, _serve) = serve(
        handler(GatedRuntime { gate: None }, false),
        tasks_capabilities(),
    )
    .await;
    let resp = wire
        .request(
            "tools/call",
            json!({"name": "phlow_status", "arguments": {}}),
        )
        .await;
    assert_eq!(resp["result"]["resultType"], "complete", "{resp}");
    assert_eq!(
        resp["result"]["structuredContent"]["status"], "ok",
        "{resp}"
    );
}
