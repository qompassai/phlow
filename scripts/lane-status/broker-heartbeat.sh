#!/usr/bin/env bash
# broker-heartbeat.sh — run a command under lane-status heartbeats.
#
# The wrapper integration point for heavy/brokered lane work: the
# command needs no lane-status cooperation of its own. This script
# reports the lane as running (with the child's pid), beats every
# LANE_BEAT_S seconds (copying the broker state from
# BROKER_STATE_FILE when one is given), and reports the terminal
# phase with the child's exit code when it ends. The child's exit
# code is this script's exit code.
#
# Required env:
#   LANE_ID            the lane's status id
# Optional env:
#   COMMISSION         commission line for the first report
#                      (default: "lane work")
#   BROKER_JOB_ID      heavy-broker job id, recorded as progress
#   BROKER_STATE_FILE  file whose first line is the broker's current
#                      state for the job (waiting|admitted|running),
#                      copied into each beat
#   LANE_BEAT_S        heartbeat interval in seconds (default 60)
#   PHLOW_BIN          phlow binary (default: phlow; must be a build
#                      carrying `lane-status` — see README.md)
#
# Status writes are best-effort: a failed report or beat never
# fails the wrapped command. The store is a liveness surface, not
# a gate.
set -u

LANE_ID=${LANE_ID:?LANE_ID is required}
COMMISSION=${COMMISSION:-lane work}
PHLOW_BIN=${PHLOW_BIN:-phlow}
BEAT_S=${LANE_BEAT_S:-60}
BROKER_JOB_ID=${BROKER_JOB_ID:-}
BROKER_STATE_FILE=${BROKER_STATE_FILE:-}

if [ "$#" -eq 0 ]; then
  echo "usage: LANE_ID=<id> broker-heartbeat.sh <command> [args...]" >&2
  exit 2
fi

broker_state() {
  if [ -n "$BROKER_STATE_FILE" ] && [ -r "$BROKER_STATE_FILE" ]; then
    head -n 1 "$BROKER_STATE_FILE" | tr -d '\r\n'
  fi
}

"$@" &
child=$!

report_args=(--lane "$LANE_ID" --commission "$COMMISSION"
  --phase running --step "started" --pid "$child")
if [ -n "$BROKER_JOB_ID" ]; then
  report_args+=(--broker-job "$BROKER_JOB_ID")
fi
state=$(broker_state)
if [ -n "$state" ]; then
  report_args+=(--broker-state "$state")
fi
"$PHLOW_BIN" --trusted lane-status report "${report_args[@]}" >/dev/null 2>&1 || true

while kill -0 "$child" 2>/dev/null; do
  sleep "$BEAT_S"
  kill -0 "$child" 2>/dev/null || break
  beat_args=(--lane "$LANE_ID")
  if [ -n "$BROKER_JOB_ID" ]; then
    beat_args+=(--broker-job "$BROKER_JOB_ID")
  fi
  state=$(broker_state)
  if [ -n "$state" ]; then
    beat_args+=(--broker-state "$state")
  fi
  "$PHLOW_BIN" --trusted lane-status beat "${beat_args[@]}" >/dev/null 2>&1 || true
done

wait "$child"
rc=$?
if [ "$rc" -eq 0 ]; then
  phase=done
else
  phase=failed
fi
"$PHLOW_BIN" --trusted lane-status report --lane "$LANE_ID" \
  --phase "$phase" --summary "exit code $rc" >/dev/null 2>&1 || true
exit "$rc"
