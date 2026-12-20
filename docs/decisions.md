# Decisions

Dated, append-only records of product-level decisions. Newest last.

## 2026-09-28 — flow → Phlow product rename

The product is now **Phlow**. The Rust port (binary, user-visible
strings, docs, packaging, metadata) was renamed `flow` → `phlow`. The
`flow` compatibility binary alias was removed: the only binary is
`phlow`, and `--version` prints `Phlow 0.2.0`.

These names deliberately **stay** as `flow`:

- **MCP tool names `flow_run`, `flow_check`, `flow_status`.** They are a
  wire contract: renaming them breaks every connected client (rose.nvim
  and any other MCP caller). The names are protocol, not branding.
- **The legacy Python `flow/` package.** It is the historical
  implementation. Its module name, entry point (`flow`), config paths,
  and docs are frozen as history; the Rust port does not touch them.
- **`phlow-editor` `contract.rs` doc comments naming
  `Flow._editor_context`.** They name the Python class, which is
  unchanged — renaming the reference would lie about what it mirrors.

The two `system_prompt.md` copies
(`crates/phlow-runtime/skills/system_prompt.md` and
`flow/skills/system_prompt.md`) were both updated to "You are Phlow"
and must remain byte-identical (pinned by
`vendored_prompt_is_byte_identical_to_flow_skills`).

## 2026-09-28 — Config paths follow the Phlow rename (with legacy fallback)

The operator config locations were the last product-facing `flow` names the
rename did not cover. The default auto-load path is now
`$XDG_CONFIG_HOME/phlow/config.toml`, and the preferred workspace-local
project-config name is `.phlow.toml` (warned-on when not explicitly
selected, and always write-protected).

To avoid stranding existing operators, the legacy locations keep working as
a migration fallback: `$XDG_CONFIG_HOME/flow/config.toml` is used when the
`phlow/` file does not exist, and `.flow.toml` is still warned-on and
protected. Selecting the legacy XDG path emits a deprecation warning naming
both locations. When both locations exist, the `phlow/` one wins. This keeps
the rename promise ("everywhere product-facing") without a flag day.

## 2026-12-19 — Tool wire names renamed `flow_*` -> `phlow_*`

Owner direction (2026-12-19): "ensure phlow's tools are all phlow
unless they are idiomatic rust that requires flow_run." The
standing note that the `flow_*` wire names were kept is superseded.

Evidence on `flow_run` (the singled-out case): the name is a plain
string constant (`TASK_CAPABLE_TOOL` in phlow-mcp's tasks module);
dispatch is string matching in the server; no trait, public Rust
API convention, serde contract, or external consumer binds the
literal name. The same held for all eight tools (`flow_run`,
`flow_status`, `flow_check`, `flow_attention_alignment`,
`flow_attention_decide`, `flow_attention_focus`,
`flow_attention_publish`, `flow_attention_lease`), so all eight
renamed, together with the runtime-internal `flow_check` tool in
phlow-runtime and both `system_prompt.md` copies (which must stay
byte-identical). No aliases are served for the old names: every
live consumer is in-estate (the Diver editor config's phlow
client) and was updated in the same act; the changelog and the
server instructions carry the compatibility note.

Not renamed, deliberately:

- **The legacy Python tree** (`flow/mcp.py`, `flow/runtime.py`,
  the root `tests/`): frozen as history by the 2026-09-28
  decision; it is not a live surface.
- **Historical records**: `.ai/memory/**`, the gauntlet task
  docs, `docs/LANE_STATUS.md`, earlier entries in this file and
  in CHANGELOG.md keep the names as written at the time.
- **`flow_rnu`** in the trajectory battery: a deliberate
  corruption string used to prove refusal of unknown tool names;
  it is not a tool name.

One artefact could not rename: the Python prototype's ES256-signed
passport token pinned as a fixture in phlow-mcp's passport battery
(its payload scopes `flow_check`/`flow_status`). A signed payload
cannot be edited, and the issuer is the frozen Python prototype,
so the token keeps the old names permanently. The battery's
dispatch case (v09) now pins the rename boundary instead: a
passport scoped to a retired name is refused for the renamed
tool, failing closed; v08 still verifies the token's signature
and claims as the cross-implementation control.

## 2026-12-19 — Legacy Python tree removed

Owner order (2026-12-19): "remove the python stuff from phlow and
update the bin to serve the new names." The 2026-09-28 decision
freezing the legacy Python tree as history is superseded.

Removed: the `flow/` package, the root Python `tests/`,
`runtime.py`, `pyproject.toml`, and `plugins/example_tool.py`.
Updated in the same act: the flake (the `flowPkg` Python package
and the prototype's `pythonEnv` are gone; the devShell keeps a
bare python3.12 for the stdlib-only helper scripts under `tools/`
and `crates/phlow-gui/serving/`), the repo's own `config.toml`
checks (now the Rust workspace's cargo gates), `AGENTS.md`,
`SKILLS.md`, and `README.md`.

What the removal did NOT touch:

- The passport battery's prototype-minted ES256 token: it is an
  embedded string constant in
  `crates/phlow-mcp/tests/passport_battery.rs`, not a file in the
  Python tree, and no Python is executed by the battery. v08
  (signature/claims verification) and v09 (fail-closed refusal of
  the retired `flow_check` scope for `phlow_check`) survive
  unchanged as Rust tests.
- The differential unit test in phlow-cli that imported `flow` to
  cross-check the CLI banner: replaced by a direct pin of the
  banner (`version_banner_is_pinned`). The banner itself
  (`Phlow 1.0.0`) is unchanged.
- Python-shaped tooling that is not the prototype: the randori
  crate's `tools/*.py`, `tools/fleet-checks/*.py` (live test
  infrastructure for phlow-checks), `tools/corpus-rung3/`, and
  `crates/phlow-gui/serving/print_result.py` — all stdlib-only
  scripts serving the Rust workspace.
- Historical records keep the Python tree's names as written.
- The two drift-pin tests that held phlow-runtime's vendored system
  prompt byte-identical to `flow/skills/system_prompt.md` (a
  compile-time `include_str!` in `prompt.rs` and a filesystem read in
  `tests/runtime.rs`) were retired with their subject: the vendored
  copy at `crates/phlow-runtime/skills/system_prompt.md` is now the
  sole source, pinned directly by length and SHA-256 in `prompt.rs`.
