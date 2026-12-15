//! The MCP tool host (P1b): owns the operator-registered
//! external servers for one run and exposes their admitted
//! tools to the runtime under policy.
//!
//! Registration comes from the operator's [`McpConfig`]
//! (phlow-config). A server session is lazy: the client connects
//! and its catalog is admitted (see [`crate::client_admission`])
//! the first time a role that may use the server asks for its
//! schemas. Admission is all-or-nothing per server — a server
//! whose catalog fails a check contributes no tools and its
//! failure is remembered, never retried silently.
//!
//! The model never sees host-bound arguments: the workspace
//! binding and the operator's fixed args are stripped from the
//! exposed schema and bound by [`wire_arguments`] at dispatch.
//! A model that supplies them anyway is refused before the wire.
//! Results reach the model only through the bounded projection
//! in [`crate::client_projection`].
//!
//! Name discipline is fail-closed: a tool name already claimed
//! by an earlier-registered server fails the later server's
//! admission whole, and the runtime additionally never lets a
//! host tool shadow one of its builtin tools.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use phlow_config::{McpConfig, McpServerConfig, ModelRole};
use phlow_workspace::Workspace;
use serde_json::{Map, Value, json};

use crate::client::{ClientError, McpClient, McpServerConfig as ClientServerConfig};
use crate::client_admission::{AdmittedTool, AdmissionError, admit, wire_arguments};
use crate::client_policy::ReadScope;
use crate::client_projection::{ProjectedResult, ProjectionError, error_views, project};

/// Why a host operation failed.
#[derive(Debug)]
pub enum HostError {
    /// A server registration is unusable (empty argv, or its
    /// catalog claims a name another server already exposed).
    Registration(String),
    /// The client session failed.
    Client(ClientError),
    /// Catalog admission failed closed.
    Admission(AdmissionError),
    /// Argument wiring refused the call.
    Arguments(AdmissionError),
    /// The result was refused by projection, or the tool failed.
    Projection(ProjectionError),
    /// No registered server exposes this tool name.
    UnknownTool(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::Registration(why) => write!(f, "MCP registration refused: {why}"),
            HostError::Client(error) => write!(f, "MCP client failed: {error}"),
            HostError::Admission(error) => write!(f, "MCP admission failed: {error}"),
            HostError::Arguments(error) => write!(f, "MCP arguments refused: {error}"),
            HostError::Projection(error) => write!(f, "MCP result refused: {error}"),
            HostError::UnknownTool(name) => write!(f, "no MCP server exposes tool '{name}'"),
        }
    }
}

impl std::error::Error for HostError {}

/// One registered server's session state.
struct ServerSession {
    /// The registration's name (its key in [`McpConfig`]).
    name: String,
    /// The operator registration this session serves.
    registration: McpServerConfig,
    /// The read scope the host selected for this server.
    scope: ReadScope,
    /// The live client, connected on first use.
    client: Option<McpClient>,
    /// The admitted catalog, once admission has run.
    admitted: Option<BTreeMap<String, AdmittedTool>>,
    /// A remembered admission/connection failure: the server
    /// contributes no tools and is not retried silently.
    failed: Option<String>,
    /// Projection generation: bumps when the client reconnects.
    generation: u8,
    /// Projection call counter.
    call_id: u16,
}

/// Owns every registered server session for one run.
pub struct McpToolHost {
    servers: Vec<ServerSession>,
    /// Tool name → index into `servers`, filled at admission.
    exposed: BTreeMap<String, usize>,
}

impl McpToolHost {
    /// Build a host from the operator's MCP configuration.
    /// Disabled servers are skipped. `scope_for` selects each
    /// server's read scope — the host's identity judgement,
    /// never the server's own claim (D-1430).
    pub fn from_config(
        config: &McpConfig,
        scope_for: &dyn Fn(&McpServerConfig) -> ReadScope,
    ) -> McpToolHost {
        let servers = config
            .servers()
            .iter()
            .filter(|(_, registration)| registration.enabled())
            .map(|(name, registration)| ServerSession {
                name: name.clone(),
                scope: scope_for(registration),
                registration: registration.clone(),
                client: None,
                admitted: None,
                failed: None,
                generation: 0,
                call_id: 0,
            })
            .collect();
        McpToolHost {
            servers,
            exposed: BTreeMap::new(),
        }
    }

    /// Names of the enabled registered servers, in config order.
    pub fn server_names(&self) -> Vec<&str> {
        self.servers.iter().map(|session| session.name.as_str()).collect()
    }

    /// Whether any admitted server exposes `name`. Meaningful
    /// after [`Self::schemas_for_role`] has run for some role:
    /// catalogs load lazily, on first schema request.
    pub fn has_tool(&self, name: &str) -> bool {
        self.exposed.contains_key(name)
    }

    /// Function schemas for every admitted tool `role` may use,
    /// in the runtime's `{"type":"function","function":{…}}`
    /// shape. Host-bound arguments are stripped: the model can
    /// neither see nor supply them.
    pub fn schemas_for_role(&mut self, role: ModelRole) -> Vec<Value> {
        let mut schemas = Vec::new();
        for index in 0..self.servers.len() {
            if !self.servers[index].registration.roles().contains(&role) {
                continue;
            }
            if self.ensure_admitted(index).is_err() {
                continue;
            }
            let session = &self.servers[index];
            let Some(admitted) = &session.admitted else {
                continue;
            };
            for (name, tool) in admitted {
                schemas.push(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": tool.description,
                        "parameters": model_parameters(&session.registration, name, &tool.schema),
                    },
                }));
            }
        }
        schemas
    }

    /// Call one exposed tool through policy: wire the host-bound
    /// arguments, call the server, project the result.
    ///
    /// # Errors
    ///
    /// Returns [`HostError`] for an unknown tool, a wiring
    /// refusal (including a model attempt to supply a host-bound
    /// argument), a client failure, or a projection refusal.
    pub fn call(
        &mut self,
        name: &str,
        args: Map<String, Value>,
        workspace: &Workspace,
    ) -> Result<ProjectedResult, HostError> {
        let Some(&index) = self.exposed.get(name) else {
            return Err(HostError::UnknownTool(name.to_owned()));
        };
        let session = &mut self.servers[index];
        let admitted = session
            .admitted
            .as_ref()
            .ok_or_else(|| HostError::UnknownTool(name.to_owned()))?;
        let tool = admitted
            .get(name)
            .ok_or_else(|| HostError::UnknownTool(name.to_owned()))?;
        let wired = wire_arguments(
            &session.registration,
            name,
            args,
            workspace,
            &tool.schema,
        )
        .map_err(HostError::Arguments)?;
        let timeout = Duration::from_millis(session.registration.timeout_ms());
        session.call_id = session.call_id.wrapping_add(1);
        let call_id = session.call_id;
        let generation = session.generation;
        let server_name = session.name.clone();
        let client = session
            .client
            .as_mut()
            .ok_or_else(|| HostError::Registration(format!("server '{server_name}' not connected")))?;
        let (result, received) = match client.call_tool_raw(name, wired, timeout) {
            Ok(pair) => pair,
            Err(error) => {
                // The session may be dead; drop it so the next
                // schema request reconnects under a new generation.
                session.client = None;
                session.admitted = None;
                session.generation = session.generation.wrapping_add(1);
                return Err(HostError::Client(error));
            }
        };
        match project(&server_name, name, result, call_id, generation, received) {
            Ok(projected) => Ok(projected),
            Err(ProjectionError::ToolError) => {
                Ok(error_views(&server_name, "mcp_tool_error", false))
            }
            Err(error) => Err(HostError::Projection(error)),
        }
    }

    /// Connect one server (if needed) and admit its catalog.
    /// Idempotent; a remembered failure is returned as-is.
    fn ensure_admitted(&mut self, index: usize) -> Result<(), HostError> {
        if self.servers[index].admitted.is_some() {
            return Ok(());
        }
        if let Some(why) = &self.servers[index].failed {
            return Err(HostError::Registration(why.clone()));
        }
        let registration = self.servers[index].registration.clone();
        let name = self.servers[index].name.clone();
        let client_config = client_config(&name, &registration).map_err(|error| {
            self.remember_failure(index, &error);
            error
        })?;
        let mut client = McpClient::connect(&client_config, "phlow").map_err(|error| {
            let error = HostError::Client(error);
            self.remember_failure(index, &error);
            error
        })?;
        let catalog = client.list_tool_catalog().map_err(|error| {
            let error = HostError::Client(error);
            self.remember_failure(index, &error);
            error
        })?;
        let admitted = admit(&registration, self.servers[index].scope, &catalog).map_err(|error| {
            let error = HostError::Admission(error);
            self.remember_failure(index, &error);
            error
        })?;
        // Fail closed on a name another server already exposed.
        for name in admitted.keys() {
            if let Some(&owner) = self.exposed.get(name)
                && owner != index
            {
                let error = HostError::Registration(format!(
                    "tool '{name}' is exposed by two registered servers"
                ));
                self.remember_failure(index, &error);
                return Err(error);
            }
        }
        for name in admitted.keys() {
            self.exposed.insert(name.clone(), index);
        }
        let session = &mut self.servers[index];
        session.client = Some(client);
        session.admitted = Some(admitted);
        Ok(())
    }

    fn remember_failure(&mut self, index: usize, error: &HostError) {
        self.servers[index].failed = Some(error.to_string());
    }
}

/// Build the client's own server config from a registration.
fn client_config(
    name: &str,
    registration: &McpServerConfig,
) -> Result<ClientServerConfig, HostError> {
    let argv = registration.argv();
    let Some((command, args)) = argv.split_first() else {
        return Err(HostError::Registration(format!(
            "server '{name}' has an empty argv"
        )));
    };
    Ok(ClientServerConfig {
        name: name.to_owned(),
        command: command.clone(),
        args: args.to_vec(),
        env: registration
            .env()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use phlow_config::{LoadOptions, ModelRole, load_config};
    use phlow_workspace::Workspace;
    use serde_json::{Map, Value, json};
    use std::path::{Path, PathBuf};

    /// A scripted fake MCP server (python3) speaking the modern
    /// era, offering one annotated read tool whose schema carries
    /// a host-bound workspace argument, a path argument, and a
    /// fixed argument — plus a session-control tool that policy
    /// must refuse when an operator names it.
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
  {"name": "session_restart", "description": "restart the session",
   "inputSchema": {"type": "object",
     "properties": {"workspace": {"type": "string"}},
     "required": ["workspace"], "additionalProperties": False},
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

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "phlow-mcp-host-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    fn python3() -> String {
        for candidate in ["/usr/bin/python3", "/usr/local/bin/python3", "/bin/python3"] {
            if Path::new(candidate).exists() {
                return candidate.to_owned();
            }
        }
        panic!("python3 is required for the fake server");
    }

    /// Load a config registering the fake server with `tools`
    /// as its [mcp.servers.fake.tools] TOML fragment.
    fn host_for(dir: &Path, tools: &str) -> (McpToolHost, Workspace) {
        let script = dir.join("fake_mcp.py");
        std::fs::write(&script, FAKE_SERVER).unwrap();
        let text = format!(
            "[mcp.servers.fake]\nenabled=true\nargv=[{:?},{:?}]\nroles=['coder']\ntimeout_ms=30000\n{tools}",
            python3(),
            script.to_string_lossy(),
        );
        let config_path = dir.join("config.toml");
        std::fs::write(&config_path, text).unwrap();
        let config = load_config(&LoadOptions {
            config_path: Some(config_path),
            workspace: Some(dir.to_path_buf()),
            ..LoadOptions::default()
        })
        .unwrap();
        let workspace = Workspace::open(dir, false, &[]).unwrap();
        (
            McpToolHost::from_config(config.mcp(), &|_| ReadScope::Annotations),
            workspace,
        )
    }

    const ECHO_POLICY: &str = "[mcp.servers.fake.tools.echo_read]\naccess='read'\nbind_workspace='workspace'\npath_arg='path'\nfixed_args={mode='brief'}\n";

    #[test]
    fn admitted_tool_schema_strips_host_bound_arguments() {
        let dir = test_dir("schemas");
        let (mut host, _workspace) = host_for(&dir, ECHO_POLICY);
        assert!(host.schemas_for_role(ModelRole::Planner).is_empty());
        let schemas = host.schemas_for_role(ModelRole::Coder);
        assert_eq!(schemas.len(), 1);
        let function = &schemas[0]["function"];
        assert_eq!(function["name"], "echo_read");
        let parameters = &function["parameters"];
        assert!(parameters["properties"].get("workspace").is_none());
        assert!(parameters["properties"].get("mode").is_none());
        assert!(parameters["properties"].get("path").is_some());
        assert_eq!(parameters["required"], json!(["path"]));
        assert!(host.has_tool("echo_read"));
        assert!(!host.has_tool("session_restart"));
    }

    #[test]
    fn call_wires_host_arguments_and_projects_the_result() {
        let dir = test_dir("call");
        let (mut host, workspace) = host_for(&dir, ECHO_POLICY);
        host.schemas_for_role(ModelRole::Coder);
        let projected = host
            .call(
                "echo_read",
                json!({"path": "ok.txt"}).as_object().unwrap().clone(),
                &workspace,
            )
            .unwrap();
        let model = projected.model();
        assert_eq!(model["server"], "fake");
        assert_eq!(model["tool"], "echo_read");
        assert_eq!(model["status"], "ok");
        let preview = model["preview"].as_str().unwrap();
        let echoed: Value = serde_json::from_str(preview).unwrap();
        assert_eq!(echoed["mode"], "brief");
        assert_eq!(echoed["path"], "ok.txt");
        assert_eq!(
            echoed["workspace"],
            workspace.root().to_string_lossy().as_ref()
        );
    }

    #[test]
    fn model_supplied_host_arguments_are_refused_before_the_wire() {
        let dir = test_dir("refusals");
        let (mut host, workspace) = host_for(&dir, ECHO_POLICY);
        host.schemas_for_role(ModelRole::Coder);
        for args in [
            json!({"path": "ok.txt", "workspace": "/evil"}),
            json!({"path": "ok.txt", "mode": "full"}),
            json!({"path": "../escape.txt"}),
        ] {
            let refused = host.call(
                "echo_read",
                args.as_object().unwrap().clone(),
                &workspace,
            );
            assert!(matches!(refused, Err(HostError::Arguments(_))), "{args}");
        }
        assert!(matches!(
            host.call("session_restart", Map::new(), &workspace),
            Err(HostError::UnknownTool(_))
        ));
    }

    #[test]
    fn naming_a_session_control_tool_fails_the_servers_admission() {
        let dir = test_dir("denied");
        let tools = format!(
            "{ECHO_POLICY}[mcp.servers.fake.tools.session_restart]\naccess='read'\nbind_workspace='workspace'\n"
        );
        let (mut host, _workspace) = host_for(&dir, &tools);
        assert!(host.schemas_for_role(ModelRole::Coder).is_empty());
        assert!(!host.has_tool("echo_read"));
    }
}

/// The model-facing parameter schema for one admitted tool:
/// the admitted schema minus the host-bound properties (the
/// workspace binding and every fixed arg), in properties and
/// in `required` alike.
fn model_parameters(
    registration: &McpServerConfig,
    name: &str,
    schema: &Value,
) -> Value {
    let Some(policy) = registration.tools().get(name) else {
        return schema.clone();
    };
    let mut bound: BTreeSet<&str> = policy.fixed_args().keys().map(String::as_str).collect();
    bound.insert(policy.bind_workspace());
    let mut parameters = schema.clone();
    if let Some(properties) = parameters
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        for key in &bound {
            properties.remove(*key);
        }
    }
    if let Some(required) = parameters
        .get_mut("required")
        .and_then(Value::as_array_mut)
    {
        required.retain(|key| !key.as_str().is_some_and(|key| bound.contains(key)));
    }
    parameters
}
