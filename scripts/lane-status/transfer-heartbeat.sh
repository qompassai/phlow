#!/usr/bin/env bash
# transfer-heartbeat.sh — beat a lane's byte progress while a
# transfer runs elsewhere.
#
# The wrapper integration point for the chunked-transfer route: the
# transfer itself needs no lane-status cooperation. Run this beside
# it; every LANE_BEAT_S seconds it measures the watched directory
# and beats the lane with the current byte count, so the board (and
# the classifier's progress signal) shows the transfer moving
# instead of a black box that reports only at the end.
#
# Required env:
#   LANE_ID       the lane's status id (report it first)
#   WATCH_DIR     directory whose size is the progress counter
# Optional env:
#   TOTAL_BYTES   expected total, recorded as bytes_total
#   DONE_FILE     stop when this file exists
#                 (default: $WATCH_DIR/.transfer-done)
#   WATCH_PID     stop when this pid exits
#   LANE_BEAT_S   heartbeat interval in seconds (default 60)
#   PHLOW_BIN     phlow binary (default: phlow; must be a build
#                 carrying `lane-status` — see README.md)
#
# Beats are best-effort: a failed beat never stops the watcher.
set -u

LANE_ID=${LANE_ID:?LANE_ID is required}
WATCH_DIR=${WATCH_DIR:?WATCH_DIR is required}
PHLOW_BIN=${PHLOW_BIN:-phlow}
BEAT_S=${LANE_BEAT_S:-60}
TOTAL_BYTES=${TOTAL_BYTES:-}
DONE_FILE=${DONE_FILE:-$WATCH_DIR/.transfer-done}
WATCH_PID=${WATCH_PID:-}

while :; do
  bytes=$(du -sb "$WATCH_DIR" 2>/dev/null | cut -f1)
  beat_args=(--lane "$LANE_ID" --bytes-done "${bytes:-0}")
  if [ -n "$TOTAL_BYTES" ]; then
    beat_args+=(--bytes-total "$TOTAL_BYTES")
  fi
  "$PHLOW_BIN" --trusted lane-status beat "${beat_args[@]}" >/dev/null 2>&1 || true
  if [ -e "$DONE_FILE" ]; then
    break
  fi
  if [ -n "$WATCH_PID" ] && ! kill -0 "$WATCH_PID" 2>/dev/null; then
    break
  fi
  sleep "$BEAT_S"
done
