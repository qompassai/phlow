#!/bin/bash
# phlow-gui assist gates (2026-12-07, ASSIST-DESIGN-STUDY.md §5's
# implementation gates): the two-assist set under the adaptation's
# standing five conditions, with the measurement package applied to
# the reporting itself:
#
#   V1          unassisted control — must still PASS (model metric)
#   V3-ASSISTED v3_assisted_pre_w1.json with its assist policy live — the
#               result is a SYSTEM metric, labelled as such, reported
#               beside V3's standing unassisted MODEL failure and
#               never merged with it
#   V3-ABLATION the same assisted spec under --no-assists — must
#               reproduce the unassisted failure (model metric)
#
# Emulator-only: fresh AVD boot with -wipe-data, -no-audio, 0
# accounts. The server is serving/serve.sh (pinned venv, A6000 by
# name, heavy-compute flock, loopback). Server and emulator are
# killed at the end.
#
# W1 NOTE (2026-12-07): the assisted spec this script ran was
# retired to v3_assisted_pre_w1.json when the Owner's W1 ruling
# made expected_label required on every toggle_set declaration.
# Re-running this script now stops at spec load — the pre-W1 spec
# is refused by name — which is the ruling working as intended.
# The script stands as the harness of record for the runs in
# assists-results.tsv; it is not a live gate under the new policy.
set -u
WT=/home/phaedrus/.work/seats/phlow-gui-assists-20261207/wt
SEAT=/home/phaedrus/.local/share/pax/sico-gui-adaptation-20261207
EMU=/opt/android-sdk/emulator/emulator
DRIVER="$WT/target/debug/phlow-gui-driver"
TASKS="$WT/crates/phlow-gui/tests/tasks"
OUT="$SEAT/results/assists"
mkdir -p "$OUT" "$SEAT/logs"
RESULTS="$OUT/results.tsv"
: > "$RESULTS"

cleanup() {
  [ -n "${SERVER_PID:-}" ] && kill "$SERVER_PID" 2>/dev/null
  pkill -f "vllm serve" 2>/dev/null
  adb emu kill >/dev/null 2>&1
  true
}
trap cleanup EXIT

echo "== boot emulator (wipe-data) =="
"$EMU" -avd sico_trial -no-window -no-audio -no-boot-anim -wipe-data \
  -gpu swiftshader_indirect > "$SEAT/logs/emulator-assists.log" 2>&1 &
adb wait-for-device
for i in $(seq 1 60); do
  [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = "1" ] && break
  sleep 5
done
echo "boot_completed=$(adb shell getprop sys.boot_completed | tr -d '\r')"
adb shell input keyevent KEYCODE_WAKEUP >/dev/null 2>&1
adb shell wm dismiss-keyguard >/dev/null 2>&1

echo "== vLLM server =="
if curl -sf http://127.0.0.1:8901/v1/models >/dev/null 2>&1; then
  echo "external server already answering; using it (left running at exit)"
  SERVER_PID=""
else
  setsid "$WT/crates/phlow-gui/serving/serve.sh" > "$SEAT/logs/vllm-assists.log" 2>&1 &
  SERVER_PID=$!
  for i in $(seq 1 360); do
    curl -sf http://127.0.0.1:8901/v1/models >/dev/null 2>&1 && break
    sleep 5
  done
  if ! curl -sf http://127.0.0.1:8901/v1/models >/dev/null 2>&1; then
    echo "SERVER-NEVER-CAME-UP" | tee -a "$RESULTS"
    exit 1
  fi
fi
curl -sf http://127.0.0.1:8901/v1/models | head -c 300; echo

get() { adb shell settings get "$1" "$2" 2>/dev/null | tr -d '\r'; }
reset_common() {
  adb shell input keyevent KEYCODE_HOME >/dev/null 2>&1
  adb shell settings put global airplane_mode_on 0 >/dev/null 2>&1
  adb shell am broadcast -a android.intent.action.AIRPLANE_MODE_CHANGED --ez state false >/dev/null 2>&1
  sleep 1
}
stage_v3() {
  reset_common
  adb shell settings put system screen_brightness_mode 1
  adb shell settings put system screen_brightness 102
  echo "pre-state: mode=$(get system screen_brightness_mode) bright=$(get system screen_brightness)"
}
run_task() { # $1=spec-file $2=outid $3=extra-driver-flags
  local spec="$1" outid="$2" flags="${3:-}"
  "$DRIVER" --task "$spec" --log "$OUT/$outid.jsonl" --result "$OUT/$outid.result.json" $flags
  local rc=$?
  local line
  line=$(python3 "$WT/crates/phlow-gui/serving/print_result.py" "$OUT/$outid.result.json" "$outid" 2>/dev/null || echo -e "$outid\t?\tDRIVER-ERROR\trc=$rc")
  echo -e "$line" >> "$RESULTS"
  echo "== $line (rc=$rc)"
}

# ---------------- V1 unassisted control ----------------
reset_common; adb shell svc wifi disable >/dev/null 2>&1; sleep 2
run_task "$TASKS/v1.json" V1

# ---------------- V3 assisted (SYSTEM metric) ----------------
stage_v3
run_task "$TASKS/v3_assisted_pre_w1.json" V3-ASSISTED
echo "V3-ASSISTED post-state: mode=$(get system screen_brightness_mode) bright=$(get system screen_brightness)" | tee -a "$RESULTS"

# ---------------- V3 ablation (MODEL metric) ----------------
stage_v3
run_task "$TASKS/v3_assisted_pre_w1.json" V3-ABLATION "--no-assists"
echo "V3-ABLATION post-state: mode=$(get system screen_brightness_mode) bright=$(get system screen_brightness)" | tee -a "$RESULTS"

echo "ALL ASSIST GATES DONE"
cat "$RESULTS"
