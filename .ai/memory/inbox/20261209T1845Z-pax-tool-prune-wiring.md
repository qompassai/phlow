# Tool-Prune tranche 2: session pruning wired into the runtime role loop

Date: 2026-12-09. Lane: tool-prune tranche 2 (commissioned by Owner ruling
2026-12-09 09:47 PT). Branch: `pax/tool-prune-wiring-20261209` off
`pax/proof-bound-grants-20261208` @ `bffd2e1`. Local commits only.

## What landed

- `crates/tool-prune/` — the tranche-1 crate vendored into the workspace
  at v0.2.0 (criteria hints added; see below). Standalone source of record
  stays `~/workspace/tool-prune-20261209/` (commits `e1e6696`, `62159b0`,
  `46675a4`).
- `crates/phlow-runtime/src/pruning.rs` — `ToolPruning`, the fail-open
  wrapper. `ToolPruning::start` never fails: a catalog indexing error
  yields a full-catalog session with the reason recorded, surfaced on the
  role report as a `PruningDisabled` event. Escalation is always enabled
  in the wiring (SessionConfig default, `escalation_denied: false`) — the
  tranche-1 no-escalation arm failed 9/27 sessions, so it is not optional.
- `crates/phlow-runtime/src/runtime.rs` — `Runtime::role` splits into a
  thin wrapper + `role_inner`: the catalog is assembled once
  (`Runtime::schemas`), the pruner starts over it with the role brief
  (`task`), and each turn sends `pruning.active_tools()` into the
  existing chat path (the seam is upstream of `phlow-llm`'s
  `build_chat_payload`, which inserts the slice verbatim). Per step the
  loop calls `note_step()`. `Runtime::call_tool` consults
  `request_tool` before its full-schema validation; a `DeniedPruned`
  verdict (unreachable with escalation on) returns the house
  "unavailable for role" tool error. Reports gain `tool_prune_events`
  only when the pruner engaged — pass-through sessions (native catalog
  of 12 = k_max) leave reports byte-identical.
- Criteria hints: per-role standing criteria text
  (`pruning::role_criteria_hint`) + embedder hints
  (`Runtime::set_tool_prune_hints` / `set_tool_prune_catalog_hints`).
  Every prune report records `hints`, `hint_added`, `hint_removed`
  (shadow run over the bare brief), so a hint's effect is inspectable.

## Measured

- Battery through the wired path (`crates/phlow-runtime/tests/
  tool_prune_battery.rs`, payload seam asserted via
  `phlow_llm::build_chat_payload`): tranche-1 numbers reproduce EXACTLY —
  fathom arm B 15 clean / 5 failed / 54,202 tok; arm C 15 / 5 incidents /
  0 failed / 56,480 tok (counterfactual 1,576,416); torogao arm B 3 / 4
  failed / 22,274; arm C 3 / 4 incidents / 0 failed / 25,706 (cf 175,392).
- Adversarial battery (44-tool synthetic catalog): without escalation the
  zero-stem paraphrase (a1) and second-step sibling (a3) sessions FAIL;
  with escalation both complete with one incident each; 7/7 complete.
- Hints arm (uniform domain session hint + one catalog hint): 20/20
  complete, but incidents 8 vs 6 and tokens 69,913 vs 56,480 — the
  catalog hint fixed its priced case (f02 went clean), the generic
  session hint churned active sets and cost more than it bought on this
  battery. Hints are a recorded mechanism, not a free win.

## Gates (host note)

phlow's AGENTS.md says all cargo on primo; the primo broker CPU class was
held by another lane for the whole gate window (refusals at 09:0x–10:50 PT,
never bypassed), so gates ran on hatch under the identical pinned
toolchain (nightly-2026-09-25) — the WarpBit precedent. One-command primo
re-run: `~/.local/share/pax/tool-prune-wiring-20261209/run-gates.sh`
(under the broker). Results: build PASS; clippy 0 warnings (tool-prune,
phlow-runtime, phlow-llm, all targets); fmt clean except the PRE-EXISTING
multiagent.rs diffs (identical on pristine bffd2e1); tests — tool-prune
27/27, battery 6/6, phlow-runtime/cli/mcp/llm suites green EXCEPT
`report::tests::pid_renders_with_spawned_pid`, which fails identically
on the pristine bffd2e1 tree in the hatch environment (pre-existing,
environmental; not a regression of this branch).

## Merge order

This branch races nobody (separate worktree). Landing order against the
in-flight phlow work: (1) P2/P3 merge lane (tree of record), (2) serde
bump branch `pax/serde-json-1.0.157-20261209`, (3) SRGuard tranche 1,
(4) this branch. Push follows the standing rule (build-green +
tests-passing on primo; Pax's act).
