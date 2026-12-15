//! Frozen, operator-selected MCP registrations. Parsing never spawns a process.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::{ConfigError, invalid_value, unknown_option};
use crate::model::ModelRole;
use toml::Value;
use toml::map::Map;

const SERVERS_MAX: usize = 8;
const TOOLS_PER_SERVER_MAX: usize = 32;
const EXPOSED_TOOLS_MAX: usize = 64;
const ARGV_ITEMS_MAX: usize = 128;
const ARG_BYTES_MAX: usize = 4096;
const ARGV_BYTES_MAX: usize = 32 * 1024;
const ENV_ENTRIES_MAX: usize = 16;
const ENV_BYTES_MAX: usize = 16 * 1024;

/// Immutable registrations, validated even when disabled. Reload only for a new run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpConfig {
    servers: BTreeMap<String, McpServerConfig>,
}

impl McpConfig {
    /// Deterministically ordered registrations; disabled entries confer no spawn authority.
    pub fn servers(&self) -> &BTreeMap<String, McpServerConfig> {
        &self.servers
    }
}

/// A validated registration; execution still requires runtime trust and admission.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerConfig {
    enabled: bool,
    argv: Vec<String>,
    cwd: PathBuf,
    workspace: PathBuf,
    roles: Vec<ModelRole>,
    timeout_ms: u64,
    env: BTreeMap<String, String>,
    tools: BTreeMap<String, McpToolPolicy>,
}

impl McpServerConfig {
    /// Defaults to false. Disabled entries must never spawn.
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Fixed argv; absolute executable, no shell or expansion.
    pub fn argv(&self) -> &[String] {
        &self.argv
    }
    /// Canonical directory equal to the resolved run root in P1.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
    /// Sole canonical workspace, equal to the resolved run root in P1.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
    /// Explicit roles; an empty slice exposes no tools.
    pub fn roles(&self) -> &[ModelRole] {
        &self.roles
    }
    /// Absolute request timeout, 100 through 120000 milliseconds.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }
    /// Explicit environment, never authorization to inherit the host environment.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }
    /// Restrictions on discovery, never synthetic tools.
    pub fn tools(&self) -> &BTreeMap<String, McpToolPolicy> {
        &self.tools
    }
}

/// P1 read-only policy. Discovery and annotation checks remain mandatory.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolPolicy {
    bind_workspace: String,
    path_arg: Option<String>,
    fixed_args: Map<String, Value>,
}

impl McpToolPolicy {
    /// Reviewed access class. P1 rejects every class other than read.
    pub fn access(&self) -> &'static str {
        "read"
    }
    /// Argument supplied only by the host.
    pub fn bind_workspace(&self) -> &str {
        &self.bind_workspace
    }
    /// Optional path argument requiring containment validation at dispatch.
    pub fn path_arg(&self) -> Option<&str> {
        self.path_arg.as_deref()
    }
    /// JSON-compatible operator arguments; never model-overridable.
    pub fn fixed_args(&self) -> &Map<String, Value> {
        &self.fixed_args
    }
}

pub(crate) fn parse(
    raw: Option<&Value>,
    root: &Path,
    explicit: bool,
) -> Result<McpConfig, ConfigError> {
    let Some(raw) = raw else {
        return Ok(McpConfig::default());
    };
    let mcp = table(raw)?;
    keys(mcp, &["servers"])?;
    let Some(servers) = mcp.get("servers") else {
        return Ok(McpConfig::default());
    };
    let servers = table(servers)?;
    if servers.len() > SERVERS_MAX {
        return Err(bad("at most 8 servers"));
    }
    let mut parsed = BTreeMap::new();
    let mut exposed = 0;
    for (name, value) in servers {
        if !identifier(name, 16, false) {
            return Err(bad("invalid server name"));
        }
        let server = parse_server(table(value)?, root)?;
        if server.enabled {
            if !explicit {
                return Err(bad("enabled servers require explicit --config"));
            }
            exposed += server.tools.len();
            if exposed > EXPOSED_TOOLS_MAX {
                return Err(bad("at most 64 exposed tools"));
            }
        }
        parsed.insert(name.clone(), server);
    }
    Ok(McpConfig { servers: parsed })
}

fn parse_server(raw: &Map<String, Value>, root: &Path) -> Result<McpServerConfig, ConfigError> {
    keys(
        raw,
        &[
            "enabled",
            "argv",
            "cwd",
            "workspace",
            "roles",
            "timeout_ms",
            "env",
            "tools",
        ],
    )?;
    let enabled = match raw.get("enabled") {
        None => false,
        Some(Value::Boolean(value)) => *value,
        Some(_) => return Err(bad("enabled must be boolean")),
    };
    let timeout_ms = match raw.get("timeout_ms") {
        None => 30000,
        Some(Value::Integer(value)) if (100..=120000).contains(value) => {
            u64::try_from(*value).map_err(|_| bad("invalid timeout"))?
        }
        Some(_) => return Err(bad("timeout_ms must be 100..120000")),
    };
    Ok(McpServerConfig {
        enabled,
        argv: parse_argv(raw.get("argv"))?,
        cwd: resolve_root(raw.get("cwd"), root)?,
        workspace: resolve_root(raw.get("workspace"), root)?,
        roles: parse_roles(raw.get("roles"))?,
        timeout_ms,
        env: parse_env(raw.get("env"))?,
        tools: parse_tools(raw.get("tools"))?,
    })
}

fn parse_argv(raw: Option<&Value>) -> Result<Vec<String>, ConfigError> {
    let Some(Value::Array(items)) = raw else {
        return Err(bad("argv must be an array"));
    };
    if items.is_empty() || items.len() > ARGV_ITEMS_MAX {
        return Err(bad("argv needs 1..128 items"));
    }
    let mut bytes = 0;
    let mut argv = Vec::with_capacity(items.len());
    for item in items {
        let value = string(item, ARG_BYTES_MAX)?;
        bytes += value.len();
        if bytes > ARGV_BYTES_MAX {
            return Err(bad("argv exceeds 32 KiB"));
        }
        argv.push(value.to_owned());
    }
    if !Path::new(&argv[0]).is_absolute() {
        return Err(bad("executable must be absolute"));
    }
    Ok(argv)
}

fn resolve_root(raw: Option<&Value>, root: &Path) -> Result<PathBuf, ConfigError> {
    let path = match raw {
        None => ".",
        Some(value) => string(value, ARG_BYTES_MAX)?,
    };
    let canonical = root
        .join(path)
        .canonicalize()
        .map_err(|_| bad("MCP directory must exist"))?;
    if canonical != root || !canonical.is_dir() {
        return Err(bad("P1 cwd and workspace must equal the run root"));
    }
    Ok(canonical)
}

fn parse_roles(raw: Option<&Value>) -> Result<Vec<ModelRole>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = raw else {
        return Err(bad("roles must be an array"));
    };
    if items.len() > 3 {
        return Err(bad("at most three distinct roles"));
    }
    let mut roles = Vec::with_capacity(items.len());
    for item in items {
        let role = match item.as_str() {
            Some("planner") => ModelRole::Planner,
            Some("coder") => ModelRole::Coder,
            Some("reviewer") => ModelRole::Reviewer,
            _ => return Err(bad("unknown role")),
        };
        if roles.contains(&role) {
            return Err(bad("duplicate role"));
        }
        roles.push(role);
    }
    Ok(roles)
}

fn parse_env(raw: Option<&Value>) -> Result<BTreeMap<String, String>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    let raw = table(raw)?;
    if raw.len() > ENV_ENTRIES_MAX {
        return Err(bad("at most 16 environment entries"));
    }
    let mut bytes = 0;
    let mut env = BTreeMap::new();
    for (key, value) in raw {
        if key.is_empty()
            || key.len() > 64
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || key.as_bytes()[0].is_ascii_digit()
        {
            return Err(bad("invalid environment key"));
        }
        reject_sensitive_env_key(key)?;
        let value = match value.as_str() {
            Some(value) if value.len() <= ARG_BYTES_MAX && !value.contains('\0') => value,
            _ => {
                return Err(bad(
                    "environment value must be a NUL-free string <=4096 bytes",
                ));
            }
        };
        bytes += key.len() + value.len();
        if bytes > ENV_BYTES_MAX {
            return Err(bad("environment exceeds 16 KiB"));
        }
        env.insert(key.clone(), value.to_owned());
    }
    Ok(env)
}

// Content review remains an operator obligation: no name heuristic can prove a
// value is nonsecret. These known credential/injection channels are always denied.
fn reject_sensitive_env_key(key: &str) -> Result<(), ConfigError> {
    let upper = key.to_ascii_uppercase();
    let forbidden = [
        "SSH_AUTH_SOCK",
        "SSH_AGENT_PID",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONSTARTUP",
        "NODE_OPTIONS",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "BASH_ENV",
        "ENV",
    ];
    if forbidden.contains(&upper.as_str())
        || ["LD_", "DYLD_", "AWS_"]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        || ["TOKEN", "PASSWORD", "SECRET", "CREDENTIAL", "API_KEY"]
            .iter()
            .any(|part| upper.contains(part))
    {
        return Err(bad(
            "credential, proxy and injection environment keys are prohibited",
        ));
    }
    Ok(())
}

fn parse_tools(raw: Option<&Value>) -> Result<BTreeMap<String, McpToolPolicy>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    let raw = table(raw)?;
    if raw.len() > TOOLS_PER_SERVER_MAX {
        return Err(bad("at most 32 tools per server"));
    }
    let mut tools = BTreeMap::new();
    for (name, value) in raw {
        if !identifier(name, 32, true) {
            return Err(bad("invalid raw tool name"));
        }
        let policy = table(value)?;
        keys(
            policy,
            &["access", "bind_workspace", "path_arg", "fixed_args"],
        )?;
        if policy.get("access").and_then(Value::as_str) != Some("read") {
            return Err(bad("P1 access must be read"));
        }
        let bind_workspace = argument_name(policy.get("bind_workspace"))?;
        let path_arg = policy
            .get("path_arg")
            .map(|v| argument_name(Some(v)))
            .transpose()?;
        let fixed_args = match policy.get("fixed_args") {
            None => Map::new(),
            Some(value) => {
                validate_json(value)?;
                table(value)?.clone()
            }
        };
        if fixed_args.contains_key(&bind_workspace)
            || path_arg
                .as_ref()
                .is_some_and(|path| path == &bind_workspace || fixed_args.contains_key(path))
        {
            return Err(bad("bound, path and fixed arguments must be disjoint"));
        }
        tools.insert(
            name.clone(),
            McpToolPolicy {
                bind_workspace,
                path_arg,
                fixed_args,
            },
        );
    }
    Ok(tools)
}

fn validate_json(raw: &Value) -> Result<(), ConfigError> {
    const NODES_MAX: usize = 1024;
    const DEPTH_MAX: usize = 16;
    const BYTES_MAX: usize = 16 * 1024;
    let mut pending = vec![(raw, 0)];
    let mut nodes = 0;
    let mut bytes = 0;
    while let Some((value, depth)) = pending.pop() {
        nodes += 1;
        if nodes > NODES_MAX || depth > DEPTH_MAX {
            return Err(bad("fixed_args complexity limit"));
        }
        bytes += match value {
            Value::String(text) if !text.contains('\0') => text.len(),
            Value::Integer(_) | Value::Boolean(_) => 8,
            Value::Float(value) if value.is_finite() => 8,
            Value::Array(items) => {
                if pending.len() + items.len() > NODES_MAX {
                    return Err(bad("fixed_args node limit"));
                }
                pending.extend(items.iter().map(|value| (value, depth + 1)));
                items.len()
            }
            Value::Table(items) => {
                if pending.len() + items.len() > NODES_MAX {
                    return Err(bad("fixed_args node limit"));
                }
                pending.extend(items.values().map(|value| (value, depth + 1)));
                items.keys().map(|key| key.len()).sum()
            }
            _ => return Err(bad("fixed_args must be finite JSON-compatible values")),
        };
        if bytes > BYTES_MAX {
            return Err(bad("fixed_args byte limit"));
        }
    }
    Ok(())
}

fn argument_name(value: Option<&Value>) -> Result<String, ConfigError> {
    let Some(value) = value else {
        return Err(bad("workspace binding is required"));
    };
    let value = string(value, 64)?;
    if !identifier(value, 64, true) {
        return Err(bad("invalid argument name"));
    }
    Ok(value.to_owned())
}

fn identifier(text: &str, max: usize, uppercase: bool) -> bool {
    let first = text.as_bytes().first().copied();
    !text.is_empty()
        && text.len() <= max
        && first.is_some_and(|c| c.is_ascii_lowercase() || (uppercase && c.is_ascii_uppercase()))
        && text.bytes().all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || c == b'_'
                || (uppercase && c.is_ascii_uppercase())
        })
}

fn string(value: &Value, max: usize) -> Result<&str, ConfigError> {
    match value.as_str() {
        Some(text) if !text.is_empty() && text.len() <= max && !text.contains('\0') => Ok(text),
        _ => Err(bad("expected bounded nonempty NUL-free string")),
    }
}

fn table(value: &Value) -> Result<&Map<String, Value>, ConfigError> {
    value.as_table().ok_or_else(|| bad("expected table"))
}

fn keys(raw: &Map<String, Value>, known: &[&str]) -> Result<(), ConfigError> {
    for key in raw.keys() {
        if !known.contains(&key.as_str()) {
            return Err(unknown_option("mcp", key));
        }
    }
    Ok(())
}

fn bad(reason: &str) -> ConfigError {
    invalid_value("mcp", reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Result<McpConfig, ConfigError> {
        let raw: Value = text.parse().unwrap();
        parse(
            Some(&raw),
            &std::env::current_dir().unwrap().canonicalize().unwrap(),
            true,
        )
    }

    const BASIC: &str = "[servers.theodolite]\nargv=['/bin/false']\n";
    const WORKED: &str = r#"
[servers.theodolite]
enabled = true
argv = ["/home/phaedrus/.local/bin/theodolite", "--config", "/home/phaedrus/.local/share/theodolite/bridge.toml"]
cwd = "."
workspace = "."
roles = ["planner", "coder", "reviewer"]
timeout_ms = 30000
env = { LANG = "C.UTF-8" }
[servers.theodolite.tools.diagnostics]
access = "read"
bind_workspace = "workspace"
path_arg = "path"
fixed_args = { server = "bacon-ls" }
[servers.theodolite.tools.session_status]
access = "read"
bind_workspace = "workspace"
fixed_args = { server = "bacon-ls" }
"#;

    #[test]
    fn v1_worked_registration_is_deterministically_bound() {
        let cfg = config(WORKED).unwrap();
        let server = &cfg.servers()["theodolite"];
        assert!(server.enabled());
        assert_eq!(server.roles().len(), 3);
        assert_eq!(server.timeout_ms(), 30000);
        assert_eq!(server.cwd(), server.workspace());
        assert_eq!(server.env()["LANG"], "C.UTF-8");
        assert_eq!(server.tools()["diagnostics"].path_arg(), Some("path"));
        assert_eq!(server.tools()["session_status"].access(), "read");
    }

    #[test]
    fn defaults_disable_without_spawning() {
        let cfg = config(BASIC).unwrap();
        let server = &cfg.servers()["theodolite"];
        assert!(!server.enabled());
        assert!(server.roles().is_empty());
        assert!(server.tools().is_empty());
        assert_eq!(server.timeout_ms(), 30000);
        // /bin/false would fail if config loading executed the command.
    }

    #[test]
    fn absent_and_empty_mcp_preserve_empty_catalog() {
        assert_eq!(
            parse(None, Path::new("/"), false).unwrap(),
            McpConfig::default()
        );
        assert_eq!(config("").unwrap(), McpConfig::default());
        assert!(config("[servers]").unwrap().servers().is_empty());
    }

    #[test]
    fn timeouts_accept_both_boundaries() {
        for timeout in [100, 120000] {
            assert_eq!(
                config(&format!("{BASIC}timeout_ms={timeout}\n"))
                    .unwrap()
                    .servers()["theodolite"]
                    .timeout_ms(),
                timeout
            );
        }
    }

    #[test]
    fn argv_accepts_item_and_byte_boundaries() {
        let args = std::iter::once("'/bin/false'".to_owned())
            .chain((0..127).map(|_| "'x'".to_owned()))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            config(&format!("[servers.a]\nargv=[{args}]"))
                .unwrap()
                .servers()["a"]
                .argv()
                .len(),
            128
        );
        let long = "x".repeat(4096);
        assert!(config(&format!("[servers.a]\nargv=['/bin/false','{long}']")).is_ok());
    }

    #[test]
    fn environment_accepts_empty_and_utf8_values() {
        let cfg = config(&format!("{BASIC}env={{LANG='λ',LC_ALL=''}}")).unwrap();
        assert_eq!(cfg.servers()["theodolite"].env()["LANG"], "λ");
    }

    #[test]
    fn disabled_registration_needs_no_explicit_config() {
        let raw: Value = BASIC.parse().unwrap();
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert!(parse(Some(&raw), &root, false).is_ok());
    }

    #[test]
    fn frozen_snapshot_does_not_change_with_source() {
        let mut raw: Value = WORKED.parse().unwrap();
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        let cfg = parse(Some(&raw), &root, true).unwrap();
        raw["servers"]["theodolite"]["enabled"] = Value::Boolean(false);
        assert!(cfg.servers()["theodolite"].enabled());
    }

    #[test]
    fn disabled_entries_still_reject_bad_argv_and_timeout() {
        for suffix in ["timeout_ms=99", "timeout_ms=120001", "timeout_ms=true"] {
            assert!(config(&format!("{BASIC}{suffix}")).is_err());
        }
        for argv in ["[]", "['relative']", "['/bin/false','']", "[42]"] {
            assert!(config(&format!("[servers.a]\nargv={argv}")).is_err());
        }
    }

    #[test]
    fn unknown_keys_and_non_tables_fail_at_every_level() {
        for text in [
            "oops=1",
            "servers=1",
            "[servers.a]\nargv=['/bin/false']\noops=1",
            "[servers.a]\nargv=['/bin/false']\n[servers.a.tools.x]\naccess='read'\nbind_workspace='workspace'\noops=1",
        ] {
            assert!(config(text).is_err(), "{text}");
        }
    }

    #[test]
    fn names_roles_and_write_access_are_refused() {
        for name in ["A", "a-b", "abcdefghijklmnopq", "_a"] {
            assert!(config(&format!("[servers.{name}]\nargv=['/bin/false']")).is_err());
        }
        for roles in ["['coder','coder']", "['unknown']", "true"] {
            assert!(config(&format!("{BASIC}roles={roles}")).is_err());
        }
        assert!(config(&WORKED.replace("access = \"read\"", "access = \"write\"")).is_err());
    }

    #[test]
    fn escape_missing_directory_and_workspace_override_fail() {
        for suffix in ["cwd='..'", "workspace='/nonexistent-phlow-mcp'", "cwd='~'"] {
            assert!(config(&format!("{BASIC}{suffix}")).is_err());
        }
    }

    #[test]
    fn aggregate_server_tool_and_argv_limits_fail() {
        let servers = (0..9)
            .map(|i| format!("[servers.a{i}]\nargv=['/bin/false']\n"))
            .collect::<String>();
        assert!(config(&servers).is_err());
        let tools = (0..33)
            .map(|i| {
                format!(
                    "[servers.theodolite.tools.t{i}]\naccess='read'\nbind_workspace='workspace'\n"
                )
            })
            .collect::<String>();
        assert!(config(&format!("{BASIC}{tools}")).is_err());
        let args = (0..9)
            .map(|_| format!("'{}'", "x".repeat(4096)))
            .collect::<Vec<_>>()
            .join(",");
        assert!(config(&format!("[servers.a]\nargv=['/bin/false',{args}]")).is_err());
    }

    #[test]
    fn environment_and_fixed_argument_bounds_fail_closed() {
        assert!(config(&format!("{BASIC}env={{BAD_KEY=42}}")).is_err());
        for key in [
            "LD_PRELOAD",
            "PYTHONPATH",
            "SSH_AUTH_SOCK",
            "HTTP_PROXY",
            "API_TOKEN",
        ] {
            assert!(config(&format!("{BASIC}env={{{key}='canary'}}")).is_err());
        }
        let env = (0..17)
            .map(|i| format!("V{i}='x'"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(config(&format!("{BASIC}env={{{env}}}")).is_err());
        let base = format!(
            "{BASIC}[servers.theodolite.tools.x]\naccess='read'\nbind_workspace='workspace'\n"
        );
        for suffix in [
            "fixed_args={workspace='override'}",
            "path_arg='workspace'",
            "fixed_args={time=1979-05-27}",
        ] {
            assert!(config(&format!("{base}{suffix}")).is_err());
        }
    }

    #[test]
    fn enabled_registration_rejects_automatic_config() {
        let raw: Value = WORKED.parse().unwrap();
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert!(parse(Some(&raw), &root, false).is_err());
    }

    #[test]
    fn duplicate_toml_keys_fail_before_validation() {
        assert!(
            format!("{BASIC}argv=['/bin/true']")
                .parse::<Value>()
                .is_err()
        );
    }
}
