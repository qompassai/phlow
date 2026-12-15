//! Live proof for the P1b tool host against primo's installed
//! theodolite bridge (`/opt/theodolite/bin/theodolite` with the
//! shared bridge.toml). Ignored by default: it needs the real
//! installation. Run explicitly:
//!
//! `cargo test -p phlow-mcp --test host_live_theodolite -- --ignored`
//!
//! The gate it carries: a real external MCP server registers
//! through the operator config, its `session_status` tool is
//! admitted under the reviewed scope (D-1430) and called through
//! policy, and a registration naming `session_restart` fails
//! admission whole — the policy-denied call fails closed.

use std::path::PathBuf;

use phlow_config::{LoadOptions, ModelRole, load_config};
use phlow_mcp::{McpToolHost, ReadScope};
use phlow_workspace::Workspace;
use serde_json::json;

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "phlow-mcp-live-test-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(&dir).unwrap()
}

fn host_with_tools(dir: &std::path::Path, tools: &str) -> (McpToolHost, Workspace) {
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let bridge = home.join(".local/share/theodolite/bridge.toml");
    let text = format!(
        "[mcp.servers.theodolite]\nenabled=true\nargv=['/opt/theodolite/bin/theodolite','--config',{:?}]\nroles=['reviewer']\ntimeout_ms=30000\n{tools}",
        bridge.to_string_lossy(),
    );
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, text).unwrap();
    let config = load_config(&LoadOptions {
        config_path: Some(config_path),
        workspace: Some(dir.to_path_buf()),
        ..LoadOptions::default()
    })
    .expect("live config loads");
    let workspace = Workspace::open(dir, false, &[]).expect("workspace opens");
    (
        McpToolHost::from_config(config.mcp(), &|_| ReadScope::ReviewedTheodolite),
        workspace,
    )
}

#[test]
#[ignore = "requires primo's installed theodolite and shared bridge.toml"]
fn live_theodolite_registers_calls_and_refuses_session_control() {
    let dir = test_dir("call");
    let (mut host, workspace) = host_with_tools(
        &dir,
        "[mcp.servers.theodolite.tools.session_status]\naccess='read'\nbind_workspace='workspace'\nfixed_args={server='bacon-ls'}\n",
    );
    let schemas = host.schemas_for_role(ModelRole::Reviewer);
    assert_eq!(schemas.len(), 1, "{schemas:?}");
    assert_eq!(schemas[0]["function"]["name"], "session_status");
    // The host-bound arguments are not model-visible.
    let parameters = &schemas[0]["function"]["parameters"];
    assert!(parameters["properties"].get("workspace").is_none());
    assert!(parameters["properties"].get("server").is_none());

    let projected = host
        .call("session_status", serde_json::Map::new(), &workspace)
        .expect("session_status call through policy");
    let model = projected.model();
    eprintln!("live session_status model view: {model}");
    assert_eq!(model["server"], "theodolite");
    assert_eq!(model["tool"], "session_status");
    assert_eq!(model["status"], "ok", "{model}");

    // The adversarial leg: naming session_restart in a second
    // registration fails that server's admission whole, and the
    // policy-denied call fails closed.
    let dir = test_dir("denied");
    let (mut host, workspace) = host_with_tools(
        &dir,
        "[mcp.servers.theodolite.tools.session_status]\naccess='read'\nbind_workspace='workspace'\nfixed_args={server='bacon-ls'}\n\
         [mcp.servers.theodolite.tools.session_restart]\naccess='read'\nbind_workspace='workspace'\n",
    );
    assert!(host.schemas_for_role(ModelRole::Reviewer).is_empty());
    assert!(!host.has_tool("session_status"));
    let refused = host.call(
        "session_restart",
        json!({}).as_object().unwrap().clone(),
        &workspace,
    );
    assert!(refused.is_err(), "{refused:?}");
}
