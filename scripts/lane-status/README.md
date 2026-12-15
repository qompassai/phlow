# Lane-status heartbeat scripts

Wrapper integration points for the lane status store
(`phlow lane-status`, crate `phlow-lanestatus`, doc
`docs/LANE_STATUS.md`). Both scripts emit status without any
cooperation from the work they wrap: a lane driver only has to run
its command under the wrapper, or run the watcher beside its
transfer.

| Script | Wraps | Emits |
|---|---|---|
| `broker-heartbeat.sh` | one command (typically a brokered build/test job) | `report` at start (pid = the child), `beat` every `LANE_BEAT_S` with the broker state, terminal `report` with the exit code |
| `transfer-heartbeat.sh` | nothing — runs beside a transfer | `beat` every `LANE_BEAT_S` with the watched directory's byte count as `bytes_done` |

Contract notes:

- `PHLOW_BIN` selects the phlow binary. It must be a build carrying
  the `lane-status` subcommand; the `/opt/phlow` install of record
  predates it until the landing's reinstall step (D-1543), so primo
  drivers set `PHLOW_BIN` to the newer build until then.
- Status writes are best-effort in both scripts: a failed report or
  beat never fails the wrapped work. The store is a liveness
  surface, not a gate.
- The store directory is resolved by phlow itself
  (`PHLOW_LANE_STATUS_DIR`, else `$XDG_STATE_HOME/phlow/lanes`,
  else `$HOME/.local/state/phlow/lanes`); the scripts do not pass it.

## Primo-side application (follow-on, not done by these scripts)

`run_brokered.sh` (the primo heavy broker's retry driver) is
standing infrastructure outside this repository; these scripts do
not patch it. The application step, when the Owner schedules it:

1. Brokered job scripts run their payload under
   `broker-heartbeat.sh` with `LANE_ID` and `BROKER_JOB_ID` set.
2. `run_brokered.sh` writes its per-attempt state (waiting /
   admitted / running) to a per-job state file and exports its path
   as `BROKER_STATE_FILE`, so beats carry the queue position the
   board shows.
3. Chunked-transfer drivers start `transfer-heartbeat.sh` with
   `WATCH_DIR` at their staging directory and `TOTAL_BYTES` set,
   and touch the done file (or let `WATCH_PID` end the watcher)
   when the transfer completes.
