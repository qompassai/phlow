# phlow-bridge spike — freemux session-bridge pattern (clean-room)

**Commission:** Owner acceleration order 2026-12-25 19:25 PT, executing
the ADAPT (method only) verdict of the todo grill, GRILL.md entry G1
(hatch `~/workspace/todo-fleet-grill-20261225/GRILL.md`).

**What was taken:** the pattern only — read another coding CLI's
on-disk session file, extract the conversation, redact secrets with a
named pattern set, emit a bounded continuation pack for the receiving
backend. The freemux tool is **not** adopted; no third-party code is a
dependency. Clean-room from the grill entry's characterization.

**What was built:** crate `crates/phlow-bridge` in this workspace
(branch `pax/freemux-spike-20261225`, seat worktree from `main`):

- Bounded parsers for the two backends the estate runs: Claude Code
  JSONL (`~/.claude/projects/**/*.jsonl`) and Codex JSONL
  (`~/.codex/sessions/**/*.jsonl`). Caps: 32 MiB input, 1 MiB line,
  400 turns (counted truncation), 8 000 chars/turn, 24 000 chars/pack.
- Fail-closed format check: zero turns or zero backend marker lines is
  an error (`UnknownFormat`), never a guess. Wrong-backend parses fail.
- Redactor with a named pattern set, applied to every pack field:
  PEM blocks; labelled secrets (`api_key`, `apikey`, `api-key`,
  `password`, `passwd`, `client_secret`, `secret`, `token` followed by
  `=`/`:`); `Bearer` tokens; JWTs; key prefixes (`sk-`, `sk-ant-`,
  `ghp_`, `gho_`, `github_pat_`, `xoxb-`, `hf_`, AWS `AKIA…` shape);
  URL passwords. Replacement is `[REDACTED]`. Shapes not named here
  are not claimed to be caught — the gate measures exactly this set.
- `phlow-bridge pack` CLI (read-only input, atomic pack write) and
  `phlow-bridge-gate`, the spike gate harness.

**The gate (as designed in the grill):** 10 recorded primo session
pairs (4 Claude→Codex, 6 Codex→Claude; manifest in the spike record).
Baseline = today's brief-and-re-read handoff: the receiver re-reads the
whole source session (tokens estimated bytes/4 on both sides). Each
pair is copied, appended with synthetic turns carrying 8 planted
secrets (one per redaction shape, unique per pair), bridged, and
scored. Continuation succeeds iff the pack carries the source cwd and
the last user turn (redacted form) and is smaller than baseline.
**Pass: ≥9/10 continuations AND zero planted secrets surviving
(fail-closed — one leak fails the spike).**

**Gate result:** see the account of record,
hatch `~/workspace/freemux-spike-20261225/ACCOUNT.md`, for the measured
numbers, per-pair outcomes, and the ADOPT-recommendation / NOT ADAPTED
close. This spike lands no behaviour change in phlow's runtime or MCP
surface; a passing gate files a recommendation, and landing the bridge
as a supported surface is a separate act.
