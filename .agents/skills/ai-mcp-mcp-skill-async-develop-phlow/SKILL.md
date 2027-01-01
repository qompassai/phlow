---
name: ai-mcp-mcp-skill-async-develop-phlow
description: 'Work on phlow, the Owner''s agent runtime (Rust workspace only; the legacy Python tree was removed 2026-12-19): bounded planner→coder→reviewer workflows with a shared safe runtime for CLI, TUI, MCP, and the A2A face, plus operator-approved checks. Use when editing phlow crates or its MCP surface (the eight phlow_* tools), or when debugging the phlow↔rose MCP/editor link.'
allowed-tools: Read Grep Glob Bash Write Edit
compatibility: Requires the primo mirror of qompassai/phlow and the Rust toolchain; the legacy Python tree is gone and is not a reference.
metadata:
  content_label: sfw
---

# flow (phlow)

## What it is

Local, bounded planner → coder → reviewer agent workflows with real file tools
and a host-enforced verification gate. CLI, terminal UI, and MCP server share
one safe runtime. Ollama is the default backend. POSIX file I/O with
containment; read-only defaults; explicit operator-reviewed TOML config with
fixed approved check argv.

## Repo location

**Refreshed 2026-12-19 (GQ-05) from live artefacts** — primo mirror refs,
the /opt card pair regenerated 2026-12-19, and a live `tools/list` probe
of the installed binary (see `references/live-census-20261219.md`).

- **Mirror of record:** primo `~/.GH/Qompass/phlow`. **`main` @
  `e3e3e6bd3874127e00519d38a517407721ee60d2`** (2026-12-19) is the source
  of truth — it equals `origin/main`. Caution: the primo working
  checkout may sit on a lane branch (observed 2026-12-19:
  `pax/proof-bound-grants-20261208` @ `1679d5e`, clean tree, Python tree
  still present in that checkout). Read `main` via git plumbing
  (`git show main:<path>`, `git ls-tree main`) or check the branch
  before trusting the working tree.
- **Sandbox clone:** `~/workspace/repos/phlow` (HEAD `670dd5d`,
  2026-10-13, months behind primo main; refresh and re-verify before
  trusting it — and never treat it as evidence about the current tree).

## Before editing

Read the repo's `AGENTS.md` and the applicable `SKILLS.md` procedure. They are
authoritative. Hard invariants:

- Never restore the legacy unrestricted shell, raw writes, executable plugins,
  or model-selected command execution. The shared safe runtime stays
  authoritative for CLI, TUI, and MCP.
- Preserve read-only defaults, explicit operator configuration, exact approved
  check argv, containment, no-follow/descriptor-relative file operations,
  atomic writes, root-freshness checks, and size caps. `--trusted` is not
  permission to invent commands.
- Preserve loopback defaults, explicit remote opt-in, no silent cloud
  fallback. Never log secrets. Never pull an Ollama model or hit a paid API
  to test offline code.
- Do not require Rose or Diver for unrelated Flow development.

## Architecture notes

**Phlow is a Rust workspace only.** On `main` @ `e3e3e6bd` the workspace
carries **41 members** (39 crates under `crates/` plus `kernels/mojo` and
`workers/phlow-mojo-worker`) — `phlow-cli`, `phlow-runtime`, `phlow-mcp`,
`phlow-llm`, `phlow-tui`, `phlow-trainlab`, `phlow-autoresearch`, among
others. Crate-level work is the default surface for new phlow work.

**The legacy Python tree is gone — removed, not frozen.** Commit
`e3e3e6bd` (2026-12-19, Owner order: "remove the python stuff from phlow
and update the bin to serve the new names") deleted the `flow/` package,
the root Python `tests/`, `runtime.py`, `pyproject.toml`, and
`plugins/example_tool.py`, superseding the 2026-09-28 decision that froze
the Python tree as history. What remains is **14 named stdlib-only `.py`
helper files** serving the Rust workspace (per the removal commit's kept
list, verified against `git ls-tree main`):

- `crates/randori/tools/`: `bench_sampling_torch.py`, `bench_torch.py`,
  `check_sampling.py`, `check_via_ctypes.py`, `control_parity.py`,
  `probe_max.py`, `probe_modular.py`, `probe_reference.py`
- `tools/fleet-checks/`: `shader_gate.py`, `theodolite_zero.py`,
  `toolchain_pin.py`, `tree_freeze.py`
- `tools/corpus-rung3/run_corpus.py`
- `crates/phlow-gui/serving/print_result.py`

No Python is executed by any test. There is no Python style, pytest, or
ruff surface left to preserve.

Integration seams (keep wire formats stable; see also the `rose-nvim`
skill):

- **MCP seam — D-113 governs (fleet ruling, 2026-10-27).** All Rust
  estate MCPs migrate to **rmcp, modern-era ONLY (protocol version
  `2026-07-28`)**; Diver's Lua MCP server is replaced by a Rust rmcp
  sidecar, and the rose/diver Lua clients gain modern-era support
  first. Primo phlow implements exactly that: `crates/phlow-mcp/src/`
  is the async rmcp server/client, modern era only (`guard.rs`:
  "behind the rmcp SDK (the fleet standard, D-113)"), and Diver's
  client already speaks it (`MODERN_PROTOCOL_VERSION = '2026-07-28'`
  in primo Diver `lua/ai/mcp/client.lua`). The removed Python server
  `flow/mcp.py` declared only `2025-11-25 / 2025-06-18 / 2025-03-26`
  — that legacy-era set is **history, not a compatibility target**;
  do not freeze new seam work to it.

## The MCP surface (phlow-mcp, census 2026-12-19)

The wire contract lives in `crates/phlow-mcp/src/protocol.rs` —
every string there is contract; do not rename tools, renumber
codes, or reword messages without a named, itemized delta.

- **Eight tools**, single-sourced in `tool_specs()`: `phlow_run`
  (write-class: destructive, non-idempotent), `phlow_check`
  (operator-configured named checks only — never arbitrary argv;
  non-read-only, non-destructive, idempotent), `phlow_status`
  (read-only), and the attention board: `phlow_attention_publish`
  (additive write, non-idempotent — the board refuses a
  non-advancing `seq`), `phlow_attention_focus`,
  `phlow_attention_alignment`, `phlow_attention_decide` (all
  read-only), and `phlow_attention_lease` (additive write,
  non-idempotent — mints a bloch attention lease for the
  caller's own identity on a repo: reads bloch's current
  fencing generation via `tracker_state` and writes the
  lease into the board export file bloch's serve policy
  reads; expiry hours-bounded, default 4h, max 12h).
  **Rename delta of record:** these names landed 2026-12-19 in
  commit `3d96a3bd` ("Rename MCP tool wire names flow_* -> phlow_*",
  Owner direction) — the tools were `flow_*` before that act, and
  the old `flow_*` names are **not served as aliases**. Every tool
  carries all four MCP annotations from birth and a strict schema
  (`additionalProperties: false`). The full surface was verified
  live 2026-12-19 against the /opt binary: `tools/list` returned
  exactly these eight names with the annotations above.
- **Era:** modern only (`2026-07-28`, D-113). No `initialize`
  handshake; per-request `_meta` (stamped inside `params`) carries
  `io.modelcontextprotocol/protocolVersion` and
  `.../clientCapabilities`. The era guard (`guard.rs`) refuses
  legacy frames fail-closed; golden tests pin the refusal bytes.
- **Identity:** attention tools bind publishes to the
  `.../clientInfo` `_meta` name (anti-spoofing); a request with no
  identity fails closed. Max frame 1 MiB.
- **Server identity:** `serverInfo.name` is `"phlow"` on current
  main (`SERVER_NAME` in `protocol.rs`; verified live 2026-12-19 —
  the `tools/list` reply's `_meta` serverInfo carried
  `{"name": "phlow", "version": "0.1.3"}`). It was `"flow"` in the
  pre-rename era; do not cite the old name. `SERVER_VERSION` is
  single-sourced from the crate version (`env!("CARGO_PKG_VERSION")`).
  Crate, `server.json` (both entries), and the agent card must agree;
  `tests/manifest_agreement.rs` is the gate.
- **Version discrepancy — recorded, not resolved:** the MCP pair
  (crate `phlow-mcp`, `server.json`, agent card) is **0.1.3**, and
  that is the version to cite for the MCP surface. The
  `INSTRUCTIONS` string in `protocol.rs` on main says
  "(phlow-mcp 0.2.0)" — a recorded 0.2.0 bump that main does **not**
  hold in `crates/phlow-mcp/Cargo.toml`. State the discrepancy
  as-is; resolving it is a named landing act, not a drive-by fix.
  The CLI's manual `--version` string `"Phlow 1.0.0"` is a separate,
  deliberate surface (the `VERSION` const in `phlow-cli`, pinned by
  its version test) — do not "fix" it into agreement either.
- **Second face:** the same binary serves A2A
  (`phlow a2a-serve [--a2a-port N]`, `PHLOW_A2A_PORT` env; unset =
  off, malformed = fail-closed) over loopback HTTP, behind the same
  operator-approval gate: an inbound task waits in
  `TASK_STATE_INPUT_REQUIRED` until the operator approves at the
  serving terminal. The agent card describes both faces; there is
  no second execution path.
- **Gate for MCP changes:** `cargo test -p phlow-mcp` on primo,
  plus `cargo check` on dependent crates when pins move. Latest
  recorded gate numbers (brokered run recorded in the `e3e3e6bd`
  removal commit, 2026-12-19): phlow-mcp **220 passed / 0 failed**,
  phlow-cli 64/0, phlow-agent 134/0, phlow-checks 88/0 — the old
  "53 passed" figure from 2026-12-02 is superseded.

## Validation in this environment

Phlow's gates are Rust gates now; the repo's `config.toml` checks name
the Rust workspace gates (e.g. `cargo test --workspace`) since the
Python removal. Those gates run **on primo** (brokered where heavy) —
the hatch sandbox holds only the stale clone above, and a hatch-side
run proves nothing about primo main. There are no Python gates left:
`pytest` / `ruff` / `py_compile` sections of this skill's earlier form
are struck with the tree they described. Report exactly what ran and
what was skipped; never claim the repo's gates passed on lesser
evidence.

## Output contract

Surgical diffs against the clone. Deliver files/diffs; never push to the Owner's
repos without explicit confirmation.
## Available connectors

Use `muse.connector_search` to find the current connector docs before following
recovered instructions.

## Amendment 2026-11-27 — training/eval harness discipline (from Vuk Rosić's freeCodeCamp from-scratch course, studied 2026-10-08; Karpathy autoresearch loop, wired 2026-10)

Folded in by the tutorial synthesis (~/workspace/tutorial-synthesis-20261127/SYNTHESIS.md); phlow's training tooling was built on this pattern in 2026-10 but the discipline was never stated in this skill. (U-DIVER note, 2026-12-01: the discipline's home has since moved Rust-side — primo phlow carries the `phlow-trainlab` / `phlow-autoresearch` crates.)

- **Seed-frozen splits.** Train / dev / confirmation splits are frozen by seed before any run. The confirmation set is sealed: it is opened once, at the end, to confirm — never to select.
- **Executable rewards.** Rewards and scores come from hidden tests / executable checks, not from a model's or a human's impression of the output.
- **Checkpoint selection on dev only.** Select checkpoints, prompts, and hyperparameters against dev. A result tuned on the confirmation set is not a result.
- **Autoresearch loop shape (Karpathy).** The loop proposes one bounded change at a time, evaluates it against the frozen harness, and keeps or discards by the dev number — the harness is the contract, the loop never edits its own scoring.


## Install of record (/opt) — 2026-12-19

The surface of record is the /opt install on primo:
`/opt/phlow/bin/phlow` (sha256 `3bd5840f…`, binary dated 2026-12-19
17:21), built from qompassai/phlow main `e3e3e6bd`. The MCP face is
`phlow serve`; verified live 2026-12-19 by a modern-era `tools/list`
probe from the /opt path: **8 tools** — `phlow_run`, `phlow_status`,
`phlow_check`, `phlow_attention_alignment`,
`phlow_attention_decide`, `phlow_attention_focus`,
`phlow_attention_publish`, `phlow_attention_lease` — with
serverInfo `phlow` / `0.1.3`. (The 2026-12-16 pin `d1e0e835…` and
the 2026-12-08 pin `7a4dc105…` are superseded.) Companion tools in
`/opt/phlow/tools/`: randori, phlow-trainlab,
phlow-autoresearch, gauntlet (the binaries keep their
produced names; there is no phlow-gauntlet and no
phlow-randori). Config of
record: `/opt/phlow/config/config.toml`. Registry pair:
`/opt/phlow/specs/server.json` +
`/opt/phlow/specs/agent-card.json`, regenerated 2026-12-19
(gunsmith 0.13.0, `sourceCommit: e3e3e6b`) from landed main; the
card's tool list and the binary's live `tools/list` agree exactly.

Version split, recorded not resolved: the MCP pair
(server.json, card) is phlow-mcp **0.1.3**, while the
binary's CLI banner reports "Phlow 1.0.0", and the server's
`INSTRUCTIONS` string mentions a 0.2.0 the crate does not hold
(see the MCP surface section). Cite the server.json version for
the MCP surface. A bare `phlow` invocation starts the interactive
REPL — always name the subcommand (`serve`, `run`, …) in scripts.

## Correction record (Rule 13, 2026-12-19, GQ-05 refresh)

This skill's earlier form described the legacy Python tree as extant
on primo ("history / legacy half"), prescribed Python validation
(`py_compile` / pytest / ruff), pinned the primo mirror at
`aa1ddac5` (2026-12-02), a 35-member workspace, the /opt binary at
sha `d1e0e835…` built from `fb4afcd`, and `serverInfo.name` as
`"flow"`. Those claims are struck: the Python tree was removed in
`e3e3e6bd`, the tools renamed `flow_*` → `phlow_*` in `3d96a3bd`,
the workspace carries 41 members on main, the installed binary is
sha `3bd5840f…` from `e3e3e6bd`, and the live serverInfo name is
`"phlow"`. The L02 grill's phlow name-direction item was itself
struck as inverted (L02 Rule 13 strike, 2026-12-19 19:24 PT) — the
`phlow_*` names in this skill were correct in direction; what was
stale was everything around them.


## Addendum 2026-12-25 — session-bridge pattern (phlow-bridge, landed)

Landed on phlow `main` @ `45178f4` (2026-12-25, Owner "please proceed"
on the freemux spike's ADOPT recommendation; spike account: hatch
`~/workspace/freemux-spike-20261225/ACCOUNT.md`). The workspace now
carries the crate **`phlow-bridge`** — the clean-room session-bridge
pattern (freemux method only; the freemux tool is not adopted and no
third-party code is a dependency):

- **Continuation packs.** To hand a session from one coding CLI to
  another, do not brief-and-re-read the whole source session. Parse
  the source session file with the bounded parsers (Claude Code JSONL,
  Codex JSONL; caps: 32 MiB input, 1 MiB line, 400 turns counted
  truncation, 8 000 chars/turn, 24 000 chars/pack), redact, and emit a
  bounded continuation pack carrying cwd, the conversation tail, and
  the file paths the user turns mention. Format checks fail closed:
  zero turns or zero backend marker lines is an `UnknownFormat`
  error, never a guess; a wrong-backend parse fails.
- **Redaction rule — a secret is a value, not a context.** The
  redactor's named pattern set (PEM blocks; labelled secrets; Bearer
  tokens; JWTs; `sk-`/`sk-ant-`/`ghp_`/`gho_`/`github_pat_`/`xoxb-`/
  `hf_` prefixes; AWS `AKIA…` shape; URL passwords) is only the first
  pass. It then collects **every value any pattern matched** and
  sweeps all verbatim occurrences of those values from the output
  (the value-correlation sweep). A pattern set that reasons about
  contexts leaks values that move: the spike's first gate run leaked
  40 of 80 planted secrets exactly that way (caught in labelled
  context, planted bare elsewhere); the sweep cured it to 0.
- **Gate numbers (landed tree, brokered on primo, 2026-12-25):**
  bridge gate harness **10/10 continuations, 0 leaks of 80 planted
  secrets** (8 shapes × 10 recorded session pairs, 4 Claude→Codex +
  6 Codex→Claude), median re-read cost **1,059,734 → 3,621** est.
  tokens (bytes/4 both sides; ~293× median), facts lost zero measured
  (cwd, last user turn, and 218/218 user-mentioned file paths
  retained); unit tests **9/9**, clippy 0 warnings, fmt clean.
  Faces: the `phlow-bridge pack` CLI (read-only input, atomic write)
  and the `phlow-bridge-gate` harness.
- **No MCP face yet — by judgment, not omission.** A `phlow_*` pack
  tool would change the single-sourced wire contract in
  `protocol.rs`, the eight-tool census, and the
  server.json/agent-card agreement gate, and would put arbitrary
  session-file reads behind the MCP surface — that is a named design
  decision (a landing act of its own), not a drive-by addition. The
  CLI is the surface of record until that decision is taken.
- **Named residual:** the 38 MB recorded Codex session exceeds the
  CLI's 32 MiB input cap and is refused by `phlow-bridge pack` (the
  gate harness reads pairs directly). Raising or streaming the cap
  is a design point for the MCP-face act, not a silent widening.

## Guardrails

- Preconditions: the mirror's `main` is read via git plumbing or a fresh clone (the checkout may sit on a lane branch); the eight-tool MCP census in this skill is checked live before a surface claim rests on it.
- Forbidden: adding a `phlow_*` pack tool as a drive-by (the MCP face is a named design decision, not an addition); widening an input cap silently; operator-approved checks with argv outside the fixed approved set.
- Stop conditions: server.json / agent-card agreement fails, or a change would alter the single-sourced wire contract in `protocol.rs` — stop and name it as its own landing act.
- Owner-escalation acts: the MCP-face design decision, cap changes, and register-crossing republication stay the Owner's acts.
