#!/bin/bash
# vLLM serving for the phlow-gui gated surface.
#
# - Pinned venv in the adaptation seat (vllm==0.24.0; the freeze is
#   requirements.lock.txt beside this script, generated from that venv).
# - A6000 only, verified BY NAME before vLLM starts: with
#   CUDA_DEVICE_ORDER=PCI_BUS_ID, index 1 is the A6000 on primo (index 0 is
#   the 4070 Laptop). If the visible device is not the A6000, refuse.
# - The estate heavy-compute flock is held for the server's lifetime.
# - Loopback only. The model directory is the trial seat's gate-passed
#   checkpoint (hashes re-verified in the adaptation record).
# - --skip-mm-profiling: vLLM's encoder-cache profiling probes the HF
#   processor with a text-only placeholder prompt
#   (<|vision_start|><|image_pad|><|vision_end|>), and transformers 5.x's
#   processor validation hard-fails that probe ("image_pad tokens in the
#   text but no images were passed") during EngineCore init — the server
#   cannot start without skipping the probe (reproduced 2026-12-07 on
#   transformers 5.26 and 5.27). Real requests always carry the image and
#   are unaffected. Skipping costs the encoder memory profile; at 0.90
#   utilization on a 46 GB A6000 with a 4B model that is not a constraint.
set -eu
SEAT=/home/phaedrus/.local/share/pax/sico-gui-adaptation-20261207
MODEL=/home/phaedrus/.local/share/pax/sico-gui-trial-20261207/Sico-GUI-4B
PORT="${SICO_GUI_PORT:-8901}"

exec 9>/tmp/estate-heavy-compute.lock
if ! flock -w 1800 9; then echo "REFUSED: heavy-compute flock timeout" >&2; exit 4; fi

# Primo's CUDA lives at /opt/cuda, not torch's default /usr/local/cuda:
# without this, Triton's JIT dies with "Could not find nvcc" during
# EngineCore init (2026-12-07 gates run 2). Estate-standard CUDA env.
export CUDA_HOME=/opt/cuda
export PATH="/opt/cuda/bin:$PATH"
export CUDA_DEVICE_ORDER=PCI_BUS_ID
export CUDA_VISIBLE_DEVICES=1
"$SEAT/venv/bin/python" - <<'PYEOF'
import sys
import torch
name = torch.cuda.get_device_name(0)
print(f"visible device: {name}", flush=True)
if "A6000" not in name:
    print(f"REFUSED: visible device is {name}, not the A6000", file=sys.stderr)
    sys.exit(4)
PYEOF

exec "$SEAT/venv/bin/vllm" serve "$MODEL" \
  --served-model-name sico-gui-4b \
  --host 127.0.0.1 --port "$PORT" \
  --gpu-memory-utilization 0.90 \
  --skip-mm-profiling \
  --max-model-len 16384 \
  --limit-mm-per-prompt '{"image": 1}'
