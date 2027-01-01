# Live census — phlow, 2026-12-19 (GQ-05 refresh)

All facts read firsthand in the refresh act via read-only
`primo-ssh` commands (cat / ls / rg / git plumbing / sha256sum /
one short-lived stdio probe). No service was started; the probe
was a single `phlow serve` invocation fed one frame on stdin,
closed immediately after the reply.

## Artefacts read

- primo `/opt/phlow/specs/agent-card.json` — generated
  2026-12-19, gunsmith 0.13.0, `sourceCommit: e3e3e6b`;
  version `0.1.3`; tools (8): `phlow_attention_alignment`,
  `phlow_attention_decide`, `phlow_attention_focus`,
  `phlow_attention_lease`, `phlow_attention_publish`,
  `phlow_check`, `phlow_run`, `phlow_status`; invocation
  `/opt/phlow/bin/phlow serve`, stdio, era `2026-07-28`.
- primo `/opt/phlow/specs/server.json` — same generation stamp;
  `name: ai.qompass/phlow`, version `0.1.3`, package
  `phlow-mcp 0.1.3`.
- primo `/opt/phlow/bin/phlow` — sha256
  `3bd5840ffcacc49da2c43867a54d16458ebe8dfffa20fb878d66a38a27d93538`,
  dated 2026-12-19 17:21; `--version` → `Phlow 1.0.0` (flag
  confirmed from the tree's `docs/book/src/cli.md` before use).
- Live probe: modern-era `tools/list` (per-request `_meta`
  stamped inside `params`, per the Diver client shape) returned
  exactly the card's eight `phlow_*` tools, all four annotations
  per tool, and `_meta` serverInfo `{"name": "phlow",
  "version": "0.1.3"}`. Card and binary agree — no premise stop.
- primo mirror `~/.GH/Qompass/phlow`: `main` =
  `origin/main` = `e3e3e6bd3874127e00519d38a517407721ee60d2`
  ("Remove the legacy Python tree; phlow is Rust-only"),
  preceded by `3d96a3bd` ("Rename MCP tool wire names
  flow_* -> phlow_*"). The working checkout sat on branch
  `pax/proof-bound-grants-20261208` @ `1679d5e`, clean — main
  was read via `git show` / `git ls-tree`, not the checkout.
- On main: workspace `Cargo.toml` lists 41 members;
  `crates/phlow-mcp/Cargo.toml` version `0.1.3`;
  `protocol.rs`: `SERVER_NAME = "phlow"`,
  `SERVER_VERSION = env!("CARGO_PKG_VERSION")`, and the
  `INSTRUCTIONS` string says "(phlow-mcp 0.2.0)" — the recorded
  0.2.0 bump main does not hold in the crate. Stated, not
  resolved.
- On main: exactly 14 `.py` files (`git ls-tree -r main`),
  matching the removal commit's kept list: 8 under
  `crates/randori/tools/`, 4 under `tools/fleet-checks/`,
  `tools/corpus-rung3/run_corpus.py`,
  `crates/phlow-gui/serving/print_result.py` — stdlib-only
  helper tooling; no Python executed by any test.
- Gate numbers of record (from the `e3e3e6bd` commit message,
  brokered run `phlow-pyremoval-gates-20261219`): phlow-mcp
  220/0, phlow-cli 64/0, phlow-agent 134/0, phlow-checks 88/0.
- Hatch sandbox clone `~/workspace/repos/phlow` HEAD
  `670dd5d` (2026-10-13) — stale, unchanged.
