# Decisions

Durable decisions with rationale. Newest first.

## Enablement record — fleet repo-enablement sweep (2026-12-22)

- **MCP class: B.** NO-FIT for per-repo serving: consumers read the same disk gunsmith serves; served bytes must digest-match disk bytes (no per-repo fork). Skills reach this repo via gunsmith (SK-0015).
- **Tasks over MCP:** FIT for named long-or-approval-gated tools only; adoption is per-tool behind a recorded comparison (SK-0056) - no tools wired by this sweep.
- **Evaluated skills applicable to this repo** (P-Stack verification of record; verdict slots remain OWNER VERDICT: PENDING programme-wide). Skills are named, never copied — estate skills stay central and are served by gunsmith; `.agents/skills/` ships empty by design:
  - `ai-mcp-mcp-skill-async-apply-tiger-style` (SK-0004, P-Stack 35/0)
  - `ai-mcp-mcp-skill-async-author-server-instructions` (SK-0005, P-Stack 32/1)
  - `ai-mcp-mcp-skill-async-run-lifecycle` (SK-0014, P-Stack 38/0)
  - `ai-mcp-mcp-skill-async-validate-server-contract` (SK-0016, P-Stack 33/0)
  - `agent-cards-author (a2a_agent_cards_author)` (SK-0013, P-Stack 39/0)
  - `ai-mcp-mcp-skill-async-govern-extensions` (SK-0017, P-Stack 33/0)
  - `ai-mcp-mcp-app-async-author-app-surfaces` (SK-0057, P-Stack 39/0)
  - `ai-mcp-mcp-app-async-author-task-surfaces` (SK-0056, P-Stack 37/0)
  - `registry-gunsmith-registry-operate` (SK-0451, P-Stack 38/0)
  - `ai-mcp-mcp-skill-over-mcp-async-operate-bloch` (SK-0034, P-Stack 37/0)
  - `verify-session-evidence (method of record)` (SK-0692, P-Stack n/a)
- **Agent cards:** authored per SK-0013's text (a2a_agent_cards_author, P-Stack 39/0). NOTE: the registry id SK-0001 sometimes cited for the cards skill has NO P-Stack bundle of record; card work cites SK-0013's bundle and is flagged UNEVALUATED-SKILL where SK-0001 is the cited source.
- Enablement sweep 2026-12-22: MCP class B; .agents tree at the wannier cell shape (lane general, roadmap kind=mcp, baseline 0.1.0).
- SCIP: setup already present of record (script/justfile recipe/indexing doc); unchanged.

## Birth shape (from the template, not re-decidable per render)

- **Protocol era:** modern only (2026-07-28), rmcp pinned per the fleet template. An rmcp version move is a fleet event, never a drift.
- **Registry identity:** `io.github.qompassai/phlow`; the agent card's invocation is the /opt path of record (`/opt/phlow/bin/phlow`) — a card that names any other path is the fleet's S1 defect class.
- **Licence:** Apache-2.0, canonical fleet text; appendix holder Qompass AI.
- **Content lane:** `general` (`.agents/lane`). If this repo's content lane is not general, change the label at birth — labels never change at transfer time, and defaults fail closed.

<!-- Folded from .ai/memory/decisions.md at the 2027-01-01 .ai-to-.agents conversion (fleet residue census, Owner ruling 2027-01-01 14:04:40 PT); the text below is preserved verbatim from the .ai file. -->

# Architectural Decisions — phlow

## Rust port on main (2026-09-26/28)

**Decision**: `main` is the Rust port branch. Binary renamed flow→phlow
(`crates/phlow-cli/src/bin/flow.rs` kept as compat alias).

**Context**: Matt ordered the completion program: integrate CLM + tuios
concepts in Tiger Style, iterate until complete.

**Consequence**: Product-wide rename. Python deletion authorized in
principle; staged execution with per-step auth.

## Execution model (2026-09-27)

**Decision**: ALL cargo runs on primo. VM edits in `~/workspace/repos/phlow`,
rsync to primo. Primo's LIVE diver config used as-is for Neovim validation,
never modified.

**Context**: Sandbox lacks the toolchain and Matt's live config.

## Push authorization (2026-09-28, standing)

**Decision**: Async push to qompassai/phlow `main` when exact tree is
build-green + tests-passing on primo.

**Context**: Validated-functional program with strict gates.

**Consequence**: GitHub Git Data API only. Verify fresh-clone buildability
(worktree check) before pushing. `push_phlow_stack.py` needs full 40-char
base SHA. `git bundle create` fails on primo's phlow — read objects via
primo-ssh, drive API from sandbox.

## Defense in depth (2026-09-27)

**Decision**: Mirror Python's `DISPATCH_GATE` 4-action vs `schemas()`
`["status"]` mismatch as defense-in-depth in the Rust port.

**Context**: Caught by probing real Python for contract parity, not
code-reading. Lesson: probe, don't read.
