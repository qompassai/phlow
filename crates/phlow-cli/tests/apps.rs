//! The MCP Apps protocol proof (SEP-1865) for phlow's board.
//!
//! A scripted client drives the real `phlow` binary (`serve`)
//! over stdio through two sessions against a fixture workspace:
//! - Session A declares `io.modelcontextprotocol/ui` in its
//!   client capabilities: discover must advertise the extension
//!   back, the workflow board must be listable and readable as a
//!   `ui://` resource with the Apps MIME type (rendered live —
//!   a focus published in this session appears in the payload),
//!   and `phlow_status` must carry the `_meta.ui.resourceUri` link.
//! - Session B withholds the extension: `phlow_status` must still
//!   return the complete status as ordinary text, byte-identical
//!   to session A's — the App is an enhancement, never the only
//!   path.
//!
//! Plus adversarial reads: an unknown `ui://` URI is a typed
//! refusal, and a URI-less read is refused at the era guard.
//! (The markup-payload case is a unit test in `phlow-mcp`'s
//! `app` module.)

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use phlow_mcp::app;
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);
const CALLER: &str = "apps-proof";
const TARGET: &str = "crates/phlow-mcp/src/app.rs";

// ---------- fixture workspace ----------

fn fixture_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("phlow-apps-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

// ---------- scripted client ----------

struct Session {
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<String>,
    next_id: i64,
    _child: Child,
}

fn spawn_server(root: &PathBuf) -> Session {
    let mut child = Command::new(env!("CARGO_BIN_EXE_phlow"))
        .arg("serve")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn phlow serve");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Session {
        stdin,
        lines: rx,
        next_id: 0,
        _child: child,
    }
}

fn meta(client_capabilities: Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": CALLER, "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": client_capabilities,
    })
}

impl Session {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let line = self
                .lines
                .recv_timeout(TIMEOUT)
                .unwrap_or_else(|_| panic!("no response to {method} within {TIMEOUT:?}"));
            let frame: Value = serde_json::from_str(&line).expect("response is JSON");
            if frame.get("id").and_then(Value::as_i64) == Some(id) {
                return frame;
            }
        }
    }

    fn discover(&mut self, client_capabilities: Value) -> Value {
        let frame = self.rpc(
            "server/discover",
            json!({"_meta": meta(client_capabilities)}),
        );
        assert!(frame.get("result").is_some(), "discover failed: {frame}");
        frame["result"].clone()
    }

    /// The raw `phlow_status` result text, byte for byte.
    fn call_status_text(&mut self, client_capabilities: &Value) -> String {
        let frame = self.rpc(
            "tools/call",
            json!({
                "name": "phlow_status",
                "arguments": {},
                "_meta": meta(client_capabilities.clone()),
            }),
        );
        let result = frame
            .get("result")
            .unwrap_or_else(|| panic!("no result: {frame}"));
        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "phlow_status errored: {frame}"
        );
        result["content"][0]["text"]
            .as_str()
            .expect("text content")
            .to_owned()
    }
}

// ---------- validation half ----------

#[test]
fn apps_session_negotiates_fetches_and_falls_back() {
    let root = fixture_root("proto");
    let ui_caps = json!({
        "io.modelcontextprotocol/ui": {"mimeTypes": ["text/html;profile=mcp-app"]}
    });

    // Session A — the client declares the Apps extension.
    let mut a = spawn_server(&root);
    let discovered = a.discover(ui_caps.clone());
    let extensions = &discovered["capabilities"]["extensions"];
    assert_eq!(
        extensions["io.modelcontextprotocol/ui"]["mimeTypes"],
        json!(["text/html;profile=mcp-app"]),
        "discover advertises the Apps extension: {discovered}"
    );
    assert!(
        discovered["capabilities"]["resources"].is_object(),
        "resources capability advertised"
    );
    assert!(
        discovered["capabilities"]["tools"].is_object(),
        "tools capability kept"
    );

    // Publish a focus in this session: the board read below must
    // render it, proving the page is live state, not a canned file.
    let frame = a.rpc(
        "tools/call",
        json!({
            "name": "phlow_attention_publish",
            "arguments": {"focus": {
                "agent_id": CALLER, "seq": 1, "snapshot_hash": "proofhash",
                "targets": [TARGET],
            }},
            "_meta": meta(ui_caps.clone()),
        }),
    );
    assert_ne!(
        frame["result"].get("isError").and_then(Value::as_bool),
        Some(true),
        "attention publish errored: {frame}"
    );

    let frame = a.rpc("resources/list", json!({"_meta": meta(ui_caps.clone())}));
    let resources = frame["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert_eq!(resources.len(), 1, "exactly the board resource");
    let resource = &resources[0];
    assert_eq!(resource["uri"], app::BOARD_URI);
    assert_eq!(resource["mimeType"], app::APP_MIME_TYPE);
    assert_eq!(
        resource["_meta"]["ui"]["csp"]["connectDomains"],
        json!([]),
        "resource _meta.ui carries the no-external-origins CSP"
    );
    assert_eq!(resource["_meta"]["ui"]["csp"]["resourceDomains"], json!([]));
    assert_eq!(resource["_meta"]["ui"]["permissions"], json!({}));

    let frame = a.rpc(
        "resources/read",
        json!({"uri": app::BOARD_URI, "_meta": meta(ui_caps.clone())}),
    );
    let contents = frame["result"]["contents"]
        .as_array()
        .expect("contents array");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["mimeType"], app::APP_MIME_TYPE);
    let html = contents[0]["text"].as_str().expect("html text");
    assert!(html.contains(CALLER), "board renders the published agent");
    assert!(html.contains(TARGET), "board renders the focus target");
    assert!(html.contains("id=\"board-data\""), "payload block present");

    let frame = a.rpc("tools/list", json!({"_meta": meta(ui_caps.clone())}));
    let tools = frame["result"]["tools"].as_array().expect("tools array");
    let status_tool = tools
        .iter()
        .find(|t| t["name"] == "phlow_status")
        .expect("phlow_status served");
    assert_eq!(
        status_tool["_meta"]["ui"]["resourceUri"],
        app::BOARD_URI,
        "the backing tool links its App resource"
    );

    let status_a = a.call_status_text(&ui_caps);
    let parsed: Value = serde_json::from_str(&status_a).expect("status text is JSON");
    assert!(parsed.get("workspace").is_some(), "status is complete");
    drop(a);

    // Session B — the client withholds the extension entirely.
    let mut b = spawn_server(&root);
    b.discover(json!({}));
    let status_b = b.call_status_text(&json!({}));
    assert_eq!(
        status_a, status_b,
        "the phlow_status text is byte-identical with and without the extension"
    );
    drop(b);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- adversarial half ----------

#[test]
fn unknown_resource_read_is_a_typed_refusal() {
    let root = fixture_root("refusal");
    let mut s = spawn_server(&root);
    s.discover(json!({}));
    let frame = s.rpc(
        "resources/read",
        json!({"uri": "ui://phlow/nope", "_meta": meta(json!({}))}),
    );
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "invalid params: {frame}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown resource: ui://phlow/nope"),
        "message names the refused URI: {frame}"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_without_uri_is_refused_at_the_guard() {
    let root = fixture_root("guard");
    let mut s = spawn_server(&root);
    s.discover(json!({}));
    let frame = s.rpc("resources/read", json!({"_meta": meta(json!({}))}));
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "guard params error: {frame}");
    assert_eq!(error["message"], "resources/read requires a uri");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
