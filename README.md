# Phlow

Local, bounded planner → coder → reviewer workflows, with real file tools and a
host-enforced verification gate. Ollama is the default backend. CLI, terminal UI
and the MCP server share **one safe runtime**; none uses the old unrestricted shell
or auto-loaded plugin path.
<a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg" alt="License: Apache 2.0"></a>
<a href="https://registry.modelcontextprotocol.io/v0/servers/ai.qompass%2Fphlow/versions"><img src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fregistry.modelcontextprotocol.io%2Fv0%2Fservers%2Fai.qompass%252Fphlow%2Fversions&query=%24.servers%5B0%5D.server.version&label=MCP%20Registry" alt="MCP Registry"></a>

Phlow is a Rust workspace (the crates live under `crates/`). It can work alone or
bidirectionally with [Rose](https://github.com/qompassai/rose.nvim):
Rose calls Phlow over MCP stdio; Phlow calls Rose's native editor tools over a private
Neovim socket.

## Get started

Requirements: the pinned Rust toolchain (`rust-toolchain.toml`; the flake
provides it), and Ollama with an installed tool-capable model for runs that
call a model. POSIX is required for Phlow's secure local file I/O;
the primary targets are Linux and macOS.

From this checkout:

```sh
cargo build --release -p phlow-cli   # produces target/release/phlow
# or, hermetically: nix build .#phlow

# In a separate terminal, if not already running:
ollama serve
ollama pull qwen2.5-coder:7b

# No model request or command execution; this also works without Ollama running:
phlow status --workspace /absolute/path/to/project
```

### Approve checks, then run

Create an **operator-reviewed** TOML file, for example `phlow-operator.toml`.
Workspace values must be at the root, **before any TOML table header**.

```toml
workspace_dir = "/absolute/path/to/project"

[ollama]
base_url = "http://127.0.0.1:11434"
model = "qwen2.5-coder:7b"
timeout = 120 # seconds

[models]
planner = "qwen2.5-coder:7b"
coder = "qwen2.5-coder:7b"
reviewer = "qwen2.5-coder:7b"

[agent]
max_iterations = 6      # model turns per role invocation
max_cycles = 2          # coder → verification → reviewer cycles
max_tool_calls = 64     # total across the entire run
max_context_chars = 100000

[checks.tests]
cmd = ["cargo", "test"]
timeout = 60000         # milliseconds, as in Rose
required = true
kind = "test"
filetypes = ["rust"]

[checks.lint]
cmd = ["cargo", "clippy"]
timeout = 30000
required = true
kind = "lint"
filetypes = ["rust"]
```

Those executables must exist **in the target project's environment**; Phlow does
not install project dependencies or select commands for you. For this Phlow checkout,
the included `config.toml` supplies its own test and lint checks.

```sh
phlow check --config /absolute/path/to/phlow-operator.toml --trusted
phlow run --config /absolute/path/to/phlow-operator.toml --trusted \
  "Fix the failing parser tests and explain the changes"
phlow status --workspace /absolute/path/to/project
phlow tui --config /absolute/path/to/phlow-operator.toml --trusted
```

`run`, `check`, and `status` print one JSON object. Exit codes: `0` for an `ok`
result, `1` for failed/unverified results, `2` for configuration/usage errors, and
`130` for an interrupted session. Common flags work before or after the command.
`--workspace` overrides configuration **before** runtime/tool construction;
`--model` overrides every role. `phlow tui` starts the interactive terminal
frontend, which shares the same runtime, budgets and verification gate.

## What “verified” means

A run is `verified: true` only when:

1. The planner/coder complete within their budgets.
2. At least one required named check runs, and **every required check passes**.
3. Every source file changed through Phlow has successful relevant static analysis.
4. A separate read-only reviewer returns a structured approval.
5. Edited files have not changed during verification/review and attached editor
   buffers are not dirty.

Static evidence is an explicitly configured required check with
`kind = "lint"`, `"typecheck"`, or `"diagnostics"` and matching `filetypes`, or a
completed native Rose linter returning `status="ok", verified=true`.
`kind="test"`, `"build"`, and `"check"` do not by themselves establish static
language coverage. Use language names (`"python"`), extensions (`".py"`), or an
explicit `"*"` only when a check really covers every language you edit.
Unknown source extensions can use their extension or suffix as the coverage key.
Documentation/data extensions such as `.md`, `.json`, and `.toml` still require
the named gate but do not require a source-language linter.

All required checks run: `filetypes` describes coverage, never silently skips a
required command. Optional checks are reported but cannot replace a required gate.
Checks are language-agnostic exact argv: Rust, Go, TypeScript, C, Nix, or another
language can use the same mechanism. There are no inferred `npx` downloads or
automatic package-manager installs.

Missing executables/checks, timeout, invalid reviewer output, absent static
coverage and exhausted budgets are **not success**. Failed checks and review
issues feed the next bounded repair cycle. Reports retain `checks`,
`verification.coverage`, `verification_history`, changed files, role/model/turn
counts and tool-call IDs/errors. Empty cached LSP diagnostics are only a snapshot,
not verification; a missing LSP remains explicitly `unavailable` even when a
real linter independently verifies its configured scope. Actual diagnostic
errors or stale results veto native coverage.

This is evidence within configured checks' scope, not a proof that all behavior,
all languages, or an entire application are correct.

## Trust and security

- Default mode is **read-only**. `--trusted` allows project edits and explicitly
  configured named checks. It does not approve new model-selected commands.
- `--config FILE` explicitly approves loading that operator file.
  Workspace `config.toml`/`.flow.toml` are never auto-loaded, even with `--trusted`.
  Only the user configuration under `$XDG_CONFIG_HOME` (`phlow/config.toml`;
  the legacy `flow/config.toml` location is deprecated) is loaded
  automatically.
- No model-controlled shell, Python/Bash code execution, executable arguments,
  cwd, environment overrides, deletion tool, plugins, Lua, or Ex commands.
  A named check may invoke an interpreter, but its **entire argv** is fixed by
  operator configuration and snapshotted before the run.
- File tools require relative paths. Parent traversal, absolute/Windows-style
  paths, `.git`, symlinks, multiply-linked files and outside-root paths are
  rejected. Writes are atomic, size-limited, descriptor-relative and no-follow.
  Root replacement is detected as stale. Operator configuration cannot be edited
  through the model file tools.
- File reads/writes are limited to 256 KiB. Listings are capped and exclude
  generated directories. Tool output and model response sizes are bounded.
- The default Ollama URL is loopback. HTTP redirects and environment proxies are
  disabled. Non-loopback endpoints require explicit `ollama.allow_remote=true`;
  no cloud fallback, API key lookup or automatic external search exists.
- Trusted project **tests/builds/linters execute code** and can access the OS,
  network and files as your user. Named commands can run project configuration,
  plugins or hooks. This is **not an OS sandbox**: review the project and the
  exact check command, use a container/VM for untrusted projects, and do not run
  Phlow with elevated privileges. Concurrent hostile same-user processes are
  outside the security guarantee.

Bundled prompts/profiles are vendored inside the Rust crates (for example
`crates/phlow-runtime/skills/`) and read as compiled-in resources, never
implicitly from a project's `skills/` directory.

## Rose integration

Configure Rose's native entrypoint with the same absolute workspace and trust:

```lua
require('rose').setup({
  workspace = '/absolute/path/to/project',
  trusted = true,
  ollama = { base_url = 'http://127.0.0.1:11434', model = 'qwen2.5-coder:7b' },
  flow = {
    cmd = { '/opt/phlow/bin/phlow', 'serve',
            '--config', '/absolute/path/to/phlow-operator.toml' },
    bridge = true,
    timeout = 300000, -- milliseconds; budget for the complete bounded run
  },
})
```

Rose appends the workspace/trust flags and starts/passes a private socket for the
reverse bridge. Manual invocation has the same interface:

```sh
phlow serve --workspace /absolute/root --trusted \
  --config /absolute/operator.toml --nvim /private/directory/nvim.sock \
  --editor-timeout 120
```

The socket must be explicitly supplied and same-user/private: on POSIX use a
`0700` parent directory or a socket inaccessible to group/others. TCP is rejected.
**A Neovim socket grants arbitrary code execution to other same-user clients**;
keep it private. Phlow itself only sends the fixed expressions
`return require('rose.tools').schemas()` and
`return require('rose.tools').call(...)`, with names/args as parameters.

Editor schemas are discovered dynamically and filtered to `editor_context`,
`editor_diagnostics`, `editor_symbols`, `editor_references`, `editor_lint`,
`editor_check`, `editor_scip`, and `editor_debug`. Debug launch/probes remain
manual: the agent sees only `editor_debug` status. Planner/reviewer receive
read-only tools, not checks/lint or writes.

For buffer safety the reverse bridge also allowlists fixed `file_read` and
`file_write` calls. Phlow validates its paths, trust, role, size and protected
configuration first, verifies Rose's resolved workspace matches, then uses
Rose's buffer-aware I/O. Unsaved/read-only buffers are not overwritten; loaded
buffers are synchronized with disk writes. An unavailable/mismatched bridge does
**not** fall back to unsafe disk writes. Named checks refuse unsaved buffers.
Rose's editor-context freshness API v1 is required: Phlow checks the global dirty
buffer list and compares loaded/observed workspace snapshots across checks and
review, including noncurrent buffers. Missing freshness fields fail closed.

The editor client is implemented natively in the `phlow-editor` crate
(msgpack over the Neovim socket). Editor request timeout defaults to 120
seconds and is configurable from 0.1–660 seconds. Model and check timeouts
have separate units.
SCIP support is decoded JSON supplied by Rose, not raw protobuf decoding.
No reverse `phlow_run` calls are exposed.

### MCP wire contract

One UTF-8 JSON-RPC 2.0 object per newline over stdio; not Content-Length
framing. The server is modern-era only (fleet standardization D-113):
protocol `2026-07-28`. There is no `initialize` handshake — every request
carries `_meta` with `io.modelcontextprotocol/protocolVersion`,
`io.modelcontextprotocol/clientInfo`, and
`io.modelcontextprotocol/clientCapabilities`, and is served statelessly.
Legacy-era frames are refused fail-closed.

| Tool | Arguments | Purpose |
|---|---|---|
| `phlow_run` | `{"task":"..."}` | Bounded local planner/coder/reviewer run with real verification |
| `phlow_status` | `{}` | Local health, configured models/checks, editor capabilities |
| `phlow_check` | `{}` or `{"name":"configured-name"}` | Run operator-configured named checks; never arbitrary argv |
| `phlow_attention_publish` | `{"focus":{...}}` | Publish your attention focus to the coordination board |
| `phlow_attention_focus` | `{"agent_id":"..."}` | Read a partner agent's currently advertised focus |
| `phlow_attention_alignment` | `{"agent_id":"..."}` | Alignment between your published focus and a partner's |
| `phlow_attention_decide` | `{"agent_id":"..."}` | Coordination decision against a partner's focus |
| `phlow_attention_lease` | `{"repo":"...", "ttl_seconds":N}` | Mint a bloch attention lease for your own caller identity |

Tool responses contain `content=[{type:"text",text:"<JSON report>"}]`,
`structuredContent=report`, and `isError` for non-ok outcomes. Stdout is
**protocol only**; stderr is for diagnostics.

The server is deliberately sequential to fit on device. It does not process
`notifications/cancelled` cooperatively during a running request. To cancel,
terminate the Phlow session (RoseStop): SIGTERM/KeyboardInterrupt unwind active
check process-group cleanup and close the editor client; reconnect afterward.
Already saved edits are not rolled back. EOF closes an idle session; a busy
request finishes within its bounds unless the supervisor terminates it.
This stdio transport needs a client supervisor, not stdout redirected to a
systemd journal as a pretend network daemon.

## Development and verification

Phlow is Rust-only. The legacy Python implementation (the `flow/` package,
the root Python `tests/`, `runtime.py`, `pyproject.toml`) was removed on
2026-12-19; see `docs/decisions.md`. Python remains only as stdlib-only
helper scripts serving the Rust workspace (`tools/fleet-checks/`,
`tools/corpus-rung3/`, the randori crate's `tools/`, and
`crates/phlow-gui/serving/`).

```sh
cargo build --workspace
cargo test -p phlow-mcp     # the MCP surface gate
cargo test --workspace      # full suite; some suites are host-dependent
cargo clippy --workspace --all-targets
cargo fmt --check
```

Tests are Rust unit and integration tests under `crates/*/tests/`, using
deterministic fake backends and a local fake HTTP Ollama endpoint; real
headless Neovim coverage reports skips if no executable is available.
No live Ollama inference/GPU quality test is claimed. A real model may choose poor
edits or exhaust its budget; inspect the resulting report and diff.

The flake builds the workspace and provides the dev shell:
`nix build .#phlow`, `nix develop`. See `docs/FLAKE.md`.

## License

This project is licensed under the [Apache License, Version 2.0](./LICENSE).
