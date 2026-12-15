# Lane status

The estate's lane liveness surface, built into phlow: crate
`phlow-lanestatus`, CLI `phlow lane-status`, TUI `/lanes`.

## Why

Work here runs as *lanes* — bounded commissions executed by agents
and driver scripts. A lane inside one 90-minute brokered build or
one slow chunked transfer produces no visible activity for its
whole run, so a watchdog reading the agent runtime's last-activity
timestamp cannot tell a working lane from a dead one; the only
recourse was poking the lane and waiting. Lane status replaces the
guess: the lane (or a wrapper around it) reports a small record as
it works, and readers classify from evidence.

## The record

One JSON file per lane, `<lane-id>.json`, in the status store.
Fields (all text length-capped, validated on write and on read):

| Field | Meaning |
|---|---|
| `schema` | Record schema version (currently 1) |
| `lane_id` | Lane identifier; also the file stem. `[A-Za-z0-9._-]`, never leading `.`, never `..` |
| `commission` | The brief/commission the lane serves, one line |
| `phase` | `queued` · `running` · `waiting` · `blocked` · `done` · `failed` |
| `step` | Current step in the lane's own words, one line |
| `pid` | Pid doing the work, when the lane has one |
| `started_unix_ms` | First report time; preserved across re-reports |
| `heartbeat_unix_ms` | Last report/beat time — the primary liveness signal |
| `last_progress_unix_ms` | When the progress counters last moved |
| `progress.bytes_done` / `bytes_total` | Transfer/download/fold counters |
| `progress.items_done` / `items_total` | Discrete-work counters |
| `progress.broker_job_id` / `broker_state` | Heavy-broker job and its state, in the broker's own words |
| `outcome` | `{kind: completed\|failed, summary}` — present exactly on terminal phases |

Writes are atomic (temp file + fsync + rename). Reads are bounded:
at most 512 lane files, each at most 64 KiB; a file that fails to
parse or validate is shown on the board as `unknown` with the
reason, never dropped and never trusted.

## The store directory

Resolved once, in this order:

1. `$PHLOW_LANE_STATUS_DIR`
2. `$XDG_STATE_HOME/phlow/lanes`
3. `$HOME/.local/state/phlow/lanes`

`phlow lane-status dir` prints the resolved path. Lane state is
runtime state, so it follows the XDG state convention — never a
config directory, never `/opt`.

## Emitting

From bash (the primo lane-driver surface):

```sh
phlow --trusted lane-status report --lane my-lane \
  --commission "the brief name" --phase running \
  --step "building the widget" --pid "$child_pid"
phlow --trusted lane-status beat --lane my-lane --bytes-done 1234
phlow --trusted lane-status report --lane my-lane \
  --phase done --summary "gates 12/12 green"
```

`report` restates a lane at a phase boundary; flags omitted keep
the stored values. `beat` refreshes the heartbeat (and optionally
step/progress) and refuses a lane with no record or a terminal
record. Writes require `--trusted`, matching phlow's read-only
default. From Rust, the same operations are
`phlow_lanestatus::StatusStore::report` / `::beat`.

Wrapper scripts that emit without the wrapped work's cooperation
live in `scripts/lane-status/` (brokered jobs, chunked transfers).

## Reading: the board

```sh
phlow lane-status board          # one line per lane
phlow --json lane-status board   # the board as one JSON line
```

The TUI's `/lanes` command shows the same board. Every row carries
the classifier's verdict and, for stalled/unknown rows, the first
evidence line.

## The classifier (observe mode)

`phlow lane-status classify` sorts every lane:

- **working** — heartbeat fresh (≤ 120 s), or pid alive (per
  `/proc`), or progress moved within 15 minutes;
- **stalled** — none of the three signals held;
- **terminal** — the lane reported `done`/`failed`;
- **unknown** — no usable record (no file, or a corrupt one).

Every verdict carries its evidence (the ages, pid, and counter
values it was computed from). Classify appends one JSON line per
lane to `classifier-observations.jsonl` in the store directory
(rotated once at 8 MiB) — and does nothing else. It sends no pings,
steers nothing, kills nothing. This is observe mode per the
estate's D-718 rule: promotion to a live watchdog is the Owner's
later call, on the observation log's evidence.

## Follow-ons (named, not in this change)

- A status-contract block in the lane-brief template (every brief
  names its lane id and status obligations) plus a `brief_check`
  gate for it — lands once this schema is final.
- An MCP `flow_lane_status` read tool: adding a tool is a wire
  delta requiring the `server.json` / agent-card re-cut and the
  manifest-agreement gate, so it ships as its own change. The CLI
  board returns the identical JSON shape in the meantime.
- The primo-side application of `scripts/lane-status/` to
  `run_brokered.sh` and the transfer drivers (see that directory's
  README).
