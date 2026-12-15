//! P1b wiring proof: the real [`Runtime`] exposes an external
//! MCP server's admitted tools to the configured role only, and
//! a call through `Runtime::call_tool` crosses the host's
//! policy boundary (host-bound arguments wired by the host,
//! model attempts to supply them refused, wrong role refused).
//!
//! The external server is a scripted python3 fake speaking the
//! modern MCP era, the same pattern as phlow-mcp's client tests.

use std::path::PathBuf;
use std::time::Duration;

use phlow_config::{FlowConfig, LoadOptions, load_config};
use phlow_editor::{EditorTransport, SCHEMAS_LUA, TransportError};
use phlow_llm::{LlmError, LlmTransport};
use phlow_mcp::{McpToolHost, ReadScope};
use phlow_runtime::Runtime;
use serde_json::{Map, Value, json};

fn testdir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "phlow-mcp-wiring-test-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("testdir");
    std::fs::canonicalize(&dir).expect("canonical testdir")
}

struct TextLlm;

impl LlmTransport for TextLlm {
    fn post_chat(
        &mut self,
        _base_url: &str,
        _payload: &Map<String, Value>,
        _timeout: Duration,
    ) -> Result<Value, LlmError> {
        Ok(json!({"choices": [{"message": {"role": "assistant", "content": "Done."}}]}))
    }

    fn get_tags(&mut self, _base_url: &str, _timeout: Duration) -> Result<Value, LlmError> {
        Ok(json!({"models": []}))
    }

    fn close(&mut self) {}
}

struct FakeEditor;

impl EditorTransport for FakeEditor {
    fn exec(
        &mut self,
        expression: &str,
        _args: &[Value],
        _timeout: Duration,
    ) -> Result<Value, TransportError> {
        if expression == SCHEMAS_LUA {
            Ok(json!([]))
        } else {
            Err(TransportError::Failed("unexpected expression".to_owned()))
        }
    }

    fn close(&mut self) {}
}

const FAKE_SERVER: &str = r#"
import json, sys
TOOLS = [
  {"name": "echo_read", "description": "echo the wired arguments",
   "inputSchema": {"type": "object",
     "properties": {"workspace": {"type": "string"},
                    "path": {"type": "string"},
                    "mode": {"type": "string", "enum": ["brief", "full"]}},
     "required": ["workspace", "path"], "additionalProperties": False},
   "annotations": {"readOnlyHint": True, "destructiveHint": False,
                   "idempotentHint": True, "openWorldHint": False}},
]
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req.get("method")
    if method == "server/discover":
        result = {"resultType": "complete",
                  "supportedVersions": ["2026-07-28"],
                  "capabilities": {"tools": {}},
                  "instructions": "fake",
                  "ttlMs": 3600000, "cacheScope": "public",
                  "_meta": {"io.modelcontextprotocol/serverInfo":
                            {"name": "fake", "version": "0"}}}
    elif method == "tools/list":
        result = {"resultType": "complete", "tools": TOOLS}
    elif method == "tools/call":
        args = req["params"].get("arguments") or {}
        result = {"resultType": "complete",
                  "content": [{"type": "text", "text": json.dumps(args)}],
                  "isError": False}
    else:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req["id"],
            "error": {"code": -32601, "message": "Method not found"}}) + "\n")
        sys.stdout.flush()
        continue
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req["id"],
                                 "result": result}) + "\n")
    sys.stdout.flush()
"#;

fn python3() -> String {
    for candidate in ["/usr/bin/python3", "/usr/local/bin/python3", "/bin/python3"] {
        if std::path::Path::new(candidate).exists() {
            return candidate.to_owned();
        }
    }
    panic!("python3 is required for the fake server");
}

fn runtime_with_host(dir: &std::path::Path) -> Runtime<TextLlm, FakeEditor> {
    let script = dir.join("fake_mcp.py");
    std::fs::write(&script, FAKE_SERVER).expect("fake server");
    let text = format!(
        "[mcp.servers.fake]\nenabled=true\nargv=[{:?},{:?}]\nroles=['coder']\ntimeout_ms=30000\n\
         [mcp.servers.fake.tools.echo_read]\naccess='read'\nbind_workspace='workspace'\n\
         path_arg='path'\nfixed_args={{mode='brief'}}\n",
        python3(),
        script.to_string_lossy(),
    );
    std::fs::write(dir.join("config.toml"), text).expect("config.toml");
    let config: FlowConfig = load_config(&LoadOptions {
        config_path: Some(dir.join("config.toml")),
        workspace: Some(dir.to_path_buf()),
        trusted: false,
        model: None,
    })
    .expect("test config loads");
    let host = McpToolHost::from_config(config.mcp(), &|_| ReadScope::Annotations);
    let mut runtime = Runtime::new(config, TextLlm, FakeEditor, None).expect("runtime builds");
    runtime.set_mcp_tool_host(host);
    runtime
}

#[test]
fn runtime_exposes_and_calls_the_admitted_tool_for_its_role_only() {
    let dir = testdir("roles");
    let mut runtime = runtime_with_host(&dir);
    let coder_schemas = runtime.schemas("coder");
    let coder_names: Vec<&str> = coder_schemas
        .iter()
        .filter_map(|schema| schema["function"]["name"].as_str())
        .collect();
    assert!(coder_names.contains(&"echo_read"), "{coder_names:?}");
    let planner_schemas = runtime.schemas("planner");
    let planner_names: Vec<&str> = planner_schemas
        .iter()
        .filter_map(|schema| schema["function"]["name"].as_str())
        .collect();
    assert!(!planner_names.contains(&"echo_read"), "{planner_names:?}");

    // The happy call: the host binds workspace + fixed mode.
    let result = runtime.call_tool("echo_read", &json!({"path": "ok.txt"}), "coder");
    let preview = result["preview"].as_str().expect("projected preview");
    let echoed: Value = serde_json::from_str(preview).expect("echoed arguments");
    assert_eq!(echoed["mode"], "brief");
    assert_eq!(echoed["path"], "ok.txt");
    assert_eq!(echoed["workspace"], dir.to_string_lossy().as_ref());

    // Adversarial legs: a model-supplied host-bound argument is
    // refused, and the wrong role cannot reach the tool at all.
    let refused = runtime.call_tool(
        "echo_read",
        &json!({"path": "ok.txt", "workspace": "/evil"}),
        "coder",
    );
    assert!(
        refused.get("error").is_some() || refused["status"] == "error",
        "{refused}"
    );
    let wrong_role = runtime.call_tool("echo_read", &json!({"path": "ok.txt"}), "planner");
    assert!(
        wrong_role.get("error").is_some() || wrong_role["status"] == "error",
        "{wrong_role}"
    );
}
