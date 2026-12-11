# Task-progress convention built (local branch)

Date: 2026-12-10. Branch: `pax/task-progress-20261210` (local only,
not pushed, not merged — landing is a separate act; the fleet sweep
owns phlow's queue: serde → SRGuard T1 → tool-prune → SRGuard
forward, this branch lands after/through it). Base: `0f4c83c`
(Tasks landing + cure).

Implements `ai.qompass/task-progress` rev `"1"` per the sealed
design (`~/workspace/mcp-extensions-audit-20261209/PROGRESS-CONVENTION.md`),
riding the SEP-2663 Tasks surface:

- `crates/phlow-mcp/src/progress.rs`: the convention module —
  advertisement (revision + the §5 bound values), per-request
  negotiation, the bounded retention ring (4 KiB/event with note
  truncation, 4/s + burst-16 token bucket, 128 events / 256 KiB
  retained, the §5 drop/coalesce policy in order, every drop
  counted in `droppedEvents`), floor payload and live delta
  composition (64 KiB/notification cap, kinds filter).
- `tasks.rs`: the ring hangs off the task record (store
  constants untouched); emit is working-only, so a held task's
  tail is empty (§6); cancel keeps the tail; progress is never
  liveness (the working deadline is untouched).
- `handler.rs`: advertised beside Tasks in `get_info` on both
  arms, lock-free as the Tasks cure requires (constants + the
  cached bool only). Negotiated sessions get
  `notifications/tasks` whose `_meta` carries the delta,
  coalesced to the client's `minIntervalMs` over a 250 ms
  server floor, terminal transitions always flushing;
  negotiated `tasks/get` carries the full tail in the result
  `_meta`. Non-negotiating clients are byte-identical to plain
  SEP-2663. The worker emits one `phase{name:"run"}` event at
  dispatch — finer phases await a runtime progress hook (new
  phase names are not new kinds; no revision bump needed).
- `tests/progress_wire.rs`: five wire proofs (advertisement,
  live + floor on a negotiated run, tasks-only absence,
  unknown-revision absence, held-task empty tail then fill).

Gates (brokered, primo): fmt on touched files clean (crate-wide
drift remains only the pre-existing hybrid pair), clippy
`-D warnings` clean, phlow-mcp suites all green (lib 85 incl.
12 new progress unit tests + 3 store tests; progress_wire 5/5),
full workspace battery failing set identical to the 100-name
baseline. One merge-interaction found and cured on the way:
gauntlet task_65's estimation-vocabulary scan tripped on the
word "estimated" in a progress.rs doc comment — reworded
("the result is exact."), task_65 re-proven 4/4, battery set
back to exactly the baseline. First battery attempt also died
on estate-wide disk exhaustion (linker bus errors, / at 100%)
— environmental, reproduced as such, rerun green after space
recovered.

Build record: `~/workspace/mcp-extensions-audit-20261209/PROGRESS-BUILD-RECORD.md`.
