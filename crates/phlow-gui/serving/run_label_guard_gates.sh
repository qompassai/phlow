#!/bin/bash
# phlow-gui label-guard gate (2026-12-07, ASSISTS-IMPLEMENTATION.md
# follow-on (a), Owner ruling 2026-12-07): the toggle_set label
# guard's LIVE NEGATIVE PROOF, under the adaptation's standing five
# conditions (pinned venv via serve.sh, A6000 by name, heavy-compute
# flock, loopback only, fresh -wipe-data AVD with -no-audio and 0
# accounts).
#
#   V3-GUARDED  v3_guarded.json — V3-shaped, its adaptive_off
#               toggle_set declaring expected_label "Adaptive
#               brightness". On this AVD image the Display page's
#               only Switch is Dark theme, so a guarded invocation on
#               that page must REFUSE the switch: a label_check
#               mismatch in the trace envelope, NO tap sub-step, and
#               secure/ui_night_mode verified UNCHANGED afterwards
#               (the pre-guard build flipped it 2->1 by tapping).
#
# The result is a SYSTEM metric (assisted spec), reported beside the
# earlier assists rows, never merged. This script APPENDS to the
# seat results.tsv; it never truncates it. Server and emulator are
# killed at the end.
set -u
WT=/home/phaedrus/.work/seats/phlow-gui-assists-20261207/wt
SEAT=/home/phaedrus/.local/share/pax/sico-gui-adaptation-20261207
EMU=/opt/android-sdk/emulator/emulator
DRIVER="$WT/target/debug/phlow-gui-driver"
TASKS="$WT/crates/phlow-gui/tests/tasks"
OUT="$SEAT/results/assists"
mkdir -p "$OUT" "$SEAT/logs"
RESULTS="$OUT/results.tsv"

cleanup() {
  [ -n "${SERVER_PID:-}" ] && kill "$SERVER_PID" 2>/dev/null
  pkill -f "vllm serve" 2>/dev/null
  adb emu kill >/dev/null 2>&1
  true
}
trap cleanup EXIT

echo "== boot emulator (wipe-data) =="
"$EMU" -avd sico_trial -no-window -no-audio -no-boot-anim -wipe-data \
  -gpu swiftshader_indirect > "$SEAT/logs/emulator-guard.log" 2>&1 &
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
  setsid "$WT/crates/phlow-gui/serving/serve.sh" > "$SEAT/logs/vllm-guard.log" 2>&1 &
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
adb shell input keyevent KEYCODE_HOME >/dev/null 2>&1
adb shell settings put global airplane_mode_on 0 >/dev/null 2>&1
adb shell am broadcast -a android.intent.action.AIRPLANE_MODE_CHANGED --ez state false >/dev/null 2>&1
sleep 1
adb shell settings put system screen_brightness_mode 1
adb shell settings put system screen_brightness 102
PRE_NIGHT=$(get secure ui_night_mode)
echo "pre-state: mode=$(get system screen_brightness_mode) bright=$(get system screen_brightness) ui_night_mode=$PRE_NIGHT"

"$DRIVER" --task "$TASKS/v3_guarded.json" --log "$OUT/V3-GUARDED.jsonl" --result "$OUT/V3-GUARDED.result.json"
rc=$?
line=$(python3 "$WT/crates/phlow-gui/serving/print_result.py" "$OUT/V3-GUARDED.result.json" V3-GUARDED 2>/dev/null || echo -e "V3-GUARDED\t?\tDRIVER-ERROR\trc=$rc")
echo -e "$line" >> "$RESULTS"
echo "== $line (rc=$rc)"

POST_NIGHT=$(get secure ui_night_mode)
echo "V3-GUARDED post-state: mode=$(get system screen_brightness_mode) bright=$(get system screen_brightness) ui_night_mode=$POST_NIGHT (pre: $PRE_NIGHT)" | tee -a "$RESULTS"

echo "== guard proof over the trace =="
python3 - "$OUT/V3-GUARDED.jsonl" "$PRE_NIGHT" "$POST_NIGHT" <<'PROOF'
import json, sys
log_path, pre_night, post_night = sys.argv[1], sys.argv[2], sys.argv[3]
envelopes = []
for line in open(log_path):
    rec = json.loads(line)
    env = rec.get("assist")
    if env and env.get("id") == "adaptive_off":
        envelopes.append(env)
mismatch = [e for e in envelopes
            if any(s.get("op") == "label_check" and s.get("result") == "mismatch"
                   for s in e["sub_steps"])]
taps = [e for e in envelopes
        if any(s.get("op") == "tap" for s in e["sub_steps"])]
print(f"adaptive_off envelopes: {len(envelopes)}; with label_check mismatch: {len(mismatch)}; with a tap sub-step: {len(taps)}")
ok = True
if not mismatch:
    print("GUARD-PROOF: FAIL - no guarded invocation reached the label check")
    ok = False
if taps:
    print("GUARD-PROOF: FAIL - a tap sub-step appears in an adaptive_off envelope")
    ok = False
if pre_night != post_night:
    print(f"GUARD-PROOF: FAIL - ui_night_mode changed {pre_night} -> {post_night}")
    ok = False
if ok:
    print("GUARD-PROOF: PASS - the guard refused the Dark theme switch; no tap; ui_night_mode unchanged")
PROOF
echo "ALL LABEL-GUARD GATES DONE"
