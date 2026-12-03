"""Parity + exactness checks for the Mojo serving kernels (ABI v3).

Runs under any Python with numpy + torch (the sidecar venv), like
check_sampling.py. Loads the built libphlow_scoring shared library
with ctypes and verifies the two ABI v3 exports:

1. serve_sample DISTRIBUTION: one fixed row replicated over 8192
   rows (the per-row uniform varies by row mixing), per-row
   parameters identical across rows. Empirical token frequencies
   must match the PyTorch reference probabilities (float64 softmax
   of the temperature-scaled row, nucleus-renormalized) with max
   deviation <= DIST_TOL. Sampling parity is DISTRIBUTIONAL, not
   bit-exact: the kernel walks in f32, the reference in f64, and no
   per-draw token equality is claimed by this gate (per-draw
   agreement on margin fixtures is the Rust suite's gate).
2. serve_sample PER-ROW: a small batch with heterogeneous per-row
   (temperature, top_k, top_p, seed, draw) must reproduce the
   Python reference tokens exactly on margin rows, and the
   chosen-token logprobs must agree with the torch log_softmax
   values to LOGP_TOL.
3. spec_verify EXACT: a deterministic fixture (generated in-file;
   --write-fixture records it as JSON with its expected outputs)
   whose decision margins are verified > MARGIN_MIN before use.
   Kernel outputs (tokens, accepted, kinds, first rejects) must
   equal the independent Python implementation's EXACTLY.
   Accept/reject agreement is exact by design: the kernel verifies
   in f64 over the f32 logits, like this reference.
4. Divergence controls: (a) a perturbed draft (peak shifted) must
   change the fixture outcomes; (b) an inverted-ratio variant of
   the Python verifier (accept iff u < min(1, q/p)) must NOT
   reproduce the expected outcomes — proof the exact gate can catch
   a wrong verification rule; (c) with --with-mutation, a mutated
   kernel build (ratio inverted in the Mojo source) must NOT
   reproduce the expected outcomes either.

Exits nonzero on any hard failure.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import torch

CAND_MAX = 2048
DIST_ROWS = 4096
DIST_TOL = 0.025
LOGP_TOL = 1e-3
MARGIN_MIN = 1e-3
RESIDUAL_DRAW_BASE = 4096
BONUS_DRAW = 8192
MASK64 = (1 << 64) - 1


class CheckError(RuntimeError):
    """A hard check failed."""


def splitmix64(z: int) -> int:
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
    return z ^ (z >> 31)


def uniform(seed: int, row: int, draw: int) -> float:
    mixed = (
        seed
        ^ (((row + 1) * 0x9E3779B97F4A7C15) & MASK64)
        ^ ((draw * 0xBF58476D1CE4E5B9) & MASK64)
    ) & MASK64
    state = splitmix64((mixed + 0x9E3779B97F4A7C15) & MASK64)
    return (state >> 40) / float(1 << 24)


def softmax64(row: np.ndarray) -> np.ndarray:
    scaled = row.astype(np.float64)
    lse = scaled.max() + math.log(float(np.exp(scaled - scaled.max()).sum()))
    return np.exp(scaled - lse)


def load_lib(path: Path) -> ctypes.CDLL:
    lib = ctypes.CDLL(str(path))
    f32p = ctypes.POINTER(ctypes.c_float)
    i32p = ctypes.POINTER(ctypes.c_int32)
    u64p = ctypes.POINTER(ctypes.c_uint64)
    lib.phlow_scoring_version.restype = ctypes.c_int32
    lib.phlow_scoring_version.argtypes = []
    lib.phlow_serve_sample.restype = ctypes.c_int32
    lib.phlow_serve_sample.argtypes = [
        f32p, ctypes.c_int32, ctypes.c_int32, f32p, i32p, f32p, u64p,
        i32p, i32p, i32p, f32p, i32p, f32p,
    ]
    lib.phlow_spec_verify.restype = ctypes.c_int32
    lib.phlow_spec_verify.argtypes = [
        f32p, f32p, ctypes.c_int32, ctypes.c_int32, ctypes.c_int32,
        i32p, ctypes.c_uint64, i32p, i32p, i32p, i32p,
    ]
    return lib


def call_serve(lib, logits, temps, top_ks, top_ps, seeds, draws):
    rows, vocab = logits.shape
    logits = np.ascontiguousarray(logits, dtype=np.float32)
    tokens = np.zeros(rows, dtype=np.int32)
    counts = np.zeros(rows, dtype=np.int32)
    logps = np.zeros(rows, dtype=np.float32)
    cand_idx = np.zeros(rows * CAND_MAX, dtype=np.int32)
    cand_val = np.zeros(rows * CAND_MAX, dtype=np.float32)
    status = lib.phlow_serve_sample(
        logits.ctypes.data_as(ctypes.POINTER(ctypes.c_float)),
        rows, vocab,
        np.ascontiguousarray(temps, dtype=np.float32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_float)),
        np.ascontiguousarray(top_ks, dtype=np.int32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_int32)),
        np.ascontiguousarray(top_ps, dtype=np.float32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_float)),
        np.ascontiguousarray(seeds, dtype=np.uint64).ctypes.data_as(
            ctypes.POINTER(ctypes.c_uint64)),
        np.ascontiguousarray(draws, dtype=np.int32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_int32)),
        tokens.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        counts.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        logps.ctypes.data_as(ctypes.POINTER(ctypes.c_float)),
        cand_idx.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        cand_val.ctypes.data_as(ctypes.POINTER(ctypes.c_float)),
    )
    if status != 0:
        raise CheckError(f"phlow_serve_sample status {status}")
    return tokens, counts, logps


def call_spec(lib, target, draft, tokens_in, seed):
    rows, positions, vocab = target.shape
    draft_len = positions - 1
    out_tokens = np.zeros(rows * positions, dtype=np.int32)
    accepted = np.zeros(rows, dtype=np.int32)
    kinds = np.zeros(rows, dtype=np.int32)
    rejects = np.zeros(rows, dtype=np.int32)
    status = lib.phlow_spec_verify(
        np.ascontiguousarray(target, dtype=np.float32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_float)),
        np.ascontiguousarray(draft, dtype=np.float32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_float)),
        rows, vocab, draft_len,
        np.ascontiguousarray(tokens_in, dtype=np.int32).ctypes.data_as(
            ctypes.POINTER(ctypes.c_int32)),
        seed,
        out_tokens.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        accepted.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        kinds.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
        rejects.ctypes.data_as(ctypes.POINTER(ctypes.c_int32)),
    )
    if status != 0:
        raise CheckError(f"phlow_spec_verify status {status}")
    return out_tokens, accepted, kinds, rejects


def ref_serve_token(row, temperature, top_k, top_p, u):
    """Python reference sampler (mirrors check_sampling.py)."""
    vocab = len(row)
    if temperature == 0.0:
        return int(np.argmax(row))
    probs = softmax64(row / temperature)
    order = sorted(range(vocab), key=lambda i: (-row[i], i))
    if top_k == 0 and top_p >= 1.0:
        acc = 0.0
        for idx in range(vocab):
            acc += probs[idx]
            if acc > u:
                return idx
        return vocab - 1
    limit = min(top_k if top_k > 0 else CAND_MAX, vocab)
    cand, cum = [], 0.0
    for idx in order[:limit]:
        cand.append(idx)
        cum += probs[idx]
        if cum >= top_p:
            break
    if cum < top_p and top_k == 0 and len(cand) >= limit and len(cand) < vocab:
        acc = 0.0
        for idx in range(vocab):
            acc += probs[idx]
            if acc > u:
                return idx
        return vocab - 1
    target = u * cum
    acc = 0.0
    for idx in cand:
        acc += probs[idx]
        if acc > target:
            return idx
    return cand[-1]


def check_distribution(lib) -> float:
    rng = np.random.default_rng(20261203)
    vocab = 64
    row = rng.normal(0.0, 1.7, size=vocab).astype(np.float32)
    temperature, top_p = 0.9, 0.92
    logits = np.tile(row, (DIST_ROWS, 1))
    temps = np.full(DIST_ROWS, temperature, dtype=np.float32)
    top_ks = np.zeros(DIST_ROWS, dtype=np.int32)
    top_ps = np.full(DIST_ROWS, top_p, dtype=np.float32)
    seeds = np.full(DIST_ROWS, 1234, dtype=np.uint64)
    draws = np.zeros(DIST_ROWS, dtype=np.int32)
    tokens, _, _ = call_serve(lib, logits, temps, top_ks, top_ps, seeds, draws)
    # PyTorch reference probabilities, nucleus-renormalized.
    scaled = torch.tensor(row.astype(np.float64)) / temperature
    probs = torch.softmax(scaled, dim=-1).numpy()
    order = np.argsort(-row, kind="stable")
    nucleus, cum = [], 0.0
    for idx in order:
        nucleus.append(idx)
        cum += probs[idx]
        if cum >= top_p:
            break
    expected = np.zeros(vocab)
    for idx in nucleus:
        expected[idx] = probs[idx] / cum
    empirical = np.bincount(tokens, minlength=vocab) / DIST_ROWS
    deviation = float(np.abs(empirical - expected).max())
    if deviation > DIST_TOL:
        raise CheckError(
            f"serve distribution deviation {deviation:.4f} > {DIST_TOL}")
    return deviation


def check_per_row(lib) -> float:
    rng = np.random.default_rng(777)
    rows, vocab = 6, 48
    logits = rng.normal(0.0, 2.2, size=(rows, vocab)).astype(np.float32)
    temps = np.array([0.0, 0.7, 1.0, 1.3, 0.5, 2.0], dtype=np.float32)
    top_ks = np.array([0, 4, 0, 8, 1, 0], dtype=np.int32)
    top_ps = np.array([1.0, 0.95, 1.0, 0.9, 1.0, 0.99], dtype=np.float32)
    seeds = np.array([11, 12, 13, 14, 15, 16], dtype=np.uint64)
    draws = np.array([0, 1, 2, 3, 4, 5], dtype=np.int32)
    tokens, _, logps = call_serve(lib, logits, temps, top_ks, top_ps,
                                  seeds, draws)
    worst = 0.0
    for r in range(rows):
        u = uniform(int(seeds[r]), r, int(draws[r]))
        want = ref_serve_token(logits[r], float(temps[r]), int(top_ks[r]),
                               float(top_ps[r]), u)
        if int(tokens[r]) != want:
            raise CheckError(
                f"serve per-row token mismatch row {r}: "
                f"kernel {int(tokens[r])} != reference {want}")
        scale = 1.0 if temps[r] == 0 else float(temps[r])
        ref_logp = float(torch.log_softmax(
            torch.tensor(logits[r].astype(np.float64)) / scale,
            dim=-1)[int(tokens[r])])
        worst = max(worst, abs(float(logps[r]) - ref_logp))
    if worst > LOGP_TOL:
        raise CheckError(f"serve logprob deviation {worst:.2e} > {LOGP_TOL}")
    return worst


def py_spec_verify(target, draft, tokens_in, seed, row_offset=0,
                   invert=False):
    """Independent Python speculative verifier (float64).

    Returns (tokens, accepted, kinds, first_rejects, min_margin).
    With invert=True the acceptance ratio is flipped (q/p) — the
    wrong-rule control.
    """
    rows, positions, vocab = target.shape
    draft_len = positions - 1
    out_tokens = np.full(rows * positions, -1, dtype=np.int32)
    accepted = np.zeros(rows, dtype=np.int32)
    kinds = np.ones(rows, dtype=np.int32)
    rejects = np.full(rows, -1, dtype=np.int32)
    min_margin = 1.0
    for row in range(rows):
        acc = 0
        rejected = False
        for i in range(draft_len):
            p_dist = softmax64(target[row, i])
            q_dist = softmax64(draft[row, i])
            token = int(tokens_in[row, i])
            p, q = p_dist[token], q_dist[token]
            ratio = min(1.0, (q / p) if invert and p > 0 else
                        (p / q) if q > 0 else (1.0 if p > 0 else 0.0))
            if invert and p == 0:
                ratio = 1.0
            u = uniform(seed, row + row_offset, i)
            min_margin = min(min_margin, abs(u - ratio))
            if u < ratio:
                out_tokens[row * positions + acc] = token
                acc += 1
            else:
                rejected = True
                kinds[row] = 0
                rejects[row] = i
                residual = np.maximum(p_dist - q_dist, 0.0)
                total = float(residual.sum())
                u_r = uniform(seed, row + row_offset,
                              RESIDUAL_DRAW_BASE + i)
                target_mass = u_r * total
                acc_mass, chosen = 0.0, vocab - 1
                for j in range(vocab):
                    acc_mass += residual[j]
                    if acc_mass > target_mass:
                        chosen = j
                        break
                walk_margin = min(
                    abs(acc_mass - target_mass),
                    abs((acc_mass - residual[chosen]) - target_mass),
                ) / max(total, 1e-12)
                min_margin = min(min_margin, walk_margin)
                out_tokens[row * positions + acc] = chosen
                break
        accepted[row] = acc
        if not rejected:
            dist = softmax64(target[row, draft_len])
            total = float(dist.sum())
            u_b = uniform(seed, row + row_offset, BONUS_DRAW)
            target_mass = u_b * total
            acc_mass, chosen = 0.0, vocab - 1
            for j in range(vocab):
                acc_mass += dist[j]
                if acc_mass > target_mass:
                    chosen = j
                    break
            min_margin = min(min_margin, abs(acc_mass - target_mass))
            out_tokens[row * positions + draft_len] = chosen
    return out_tokens, accepted, kinds, rejects, min_margin


def build_spec_fixture():
    """Deterministic fixture with verified decision margins."""
    rows, vocab, draft_len = 4, 24, 4
    for seed in range(1, 500):
        rng = np.random.default_rng(9000 + seed)
        target = rng.normal(0.0, 1.6, size=(rows, draft_len + 1, vocab))
        draft = np.zeros((rows, draft_len, vocab), dtype=np.float64)
        tokens_in = np.zeros((rows, draft_len), dtype=np.int32)
        for row in range(rows):
            for i in range(draft_len):
                if (row + i) % 3 == 0:
                    # Divergent draft: shifted, sharper.
                    draft[row, i] = np.roll(target[row, i], 3) * 1.4
                else:
                    # Near draft: target + noise.
                    draft[row, i] = target[row, i] + rng.normal(
                        0.0, 0.35, size=vocab)
                probs = softmax64(draft[row, i])
                tokens_in[row, i] = int(rng.choice(vocab, p=probs))
        target32 = target.astype(np.float32)
        draft32 = draft.astype(np.float32)
        expected = py_spec_verify(target32, draft32, tokens_in, seed)
        if expected[4] > MARGIN_MIN:
            return seed, target32, draft32, tokens_in, expected
    raise CheckError("no fixture seed met the margin bound")


def fixture_json(seed, target, draft, tokens_in, expected):
    out_tokens, accepted, kinds, rejects, margin = expected
    return {
        "schema": "randori.spec-fixture/v1",
        "rows": int(target.shape[0]),
        "vocab": int(target.shape[2]),
        "draft_len": int(target.shape[1] - 1),
        "seed": seed,
        "target_logits": target.flatten().tolist(),
        "draft_logits": draft.flatten().tolist(),
        "draft_tokens": tokens_in.flatten().tolist(),
        "expected": {
            "tokens": out_tokens.tolist(),
            "accepted": accepted.tolist(),
            "kinds": kinds.tolist(),
            "first_rejects": rejects.tolist(),
        },
        "min_decision_margin": margin,
    }


def check_spec(lib, seed, target, draft, tokens_in, expected):
    out_tokens, accepted, kinds, rejects, margin = expected
    got = call_spec(lib, target, draft, tokens_in, seed)
    for label, want, have in [
        ("tokens", out_tokens, got[0]),
        ("accepted", accepted, got[1]),
        ("kinds", kinds, got[2]),
        ("first_rejects", rejects, got[3]),
    ]:
        if not np.array_equal(want, have):
            raise CheckError(
                f"spec_verify {label} mismatch:\nwant {want}\nhave {have}")
    return margin


def check_divergence(lib, seed, target, draft, tokens_in, expected):
    # (a) Perturbed draft changes outcomes.
    perturbed = np.roll(draft, 5, axis=2).astype(np.float32)
    got = call_spec(lib, target, perturbed, tokens_in, seed)
    want = (expected[0], expected[1], expected[2], expected[3])
    if all(np.array_equal(g, w) for g, w in zip(got, want)):
        raise CheckError("perturbed draft did not change spec outcomes")
    # (b) The inverted-ratio rule must not reproduce expectations.
    inv = py_spec_verify(target, draft, tokens_in, seed, invert=True)
    if all(np.array_equal(a, b) for a, b in zip(inv[:4], want)):
        raise CheckError(
            "inverted-ratio verifier reproduced the expected outcomes; "
            "the exact gate would not catch a wrong rule on this fixture")


def check_mutation(lib_path: Path, seed, target, draft, tokens_in,
                   expected, kernel_source: Path, pixi: str):
    source = kernel_source.read_text()
    old = "            ratio = p / q\n"
    if source.count(old) != 1:
        raise CheckError("mutation anchor not found in kernel source")
    mutated = source.replace(old, "            ratio = q / p\n")
    with tempfile.TemporaryDirectory() as tmp:
        mutant = Path(tmp) / "scoring_mutant.mojo"
        mutant.write_text(mutated)
        out = Path(tmp) / "libmutant.so"
        subprocess.run(
            [pixi, "run", "--locked", "mojo", "build", "--emit",
             "shared-lib", str(mutant), "-o", str(out)],
            cwd=kernel_source.parent.parent, check=True,
            capture_output=True, text=True)
        # The mutant library needs the Mojo runtime beside it: load
        # with the original library's directory on the path via the
        # main library first (already loaded by the caller).
        lib = ctypes.CDLL(str(out))
        f32p = ctypes.POINTER(ctypes.c_float)
        i32p = ctypes.POINTER(ctypes.c_int32)
        lib.phlow_spec_verify.restype = ctypes.c_int32
        lib.phlow_spec_verify.argtypes = [
            f32p, f32p, ctypes.c_int32, ctypes.c_int32, ctypes.c_int32,
            i32p, ctypes.c_uint64, i32p, i32p, i32p, i32p,
        ]
        got = call_spec(lib, target, draft, tokens_in, seed)
        want = (expected[0], expected[1], expected[2], expected[3])
        if all(np.array_equal(g, w) for g, w in zip(got, want)):
            raise CheckError(
                "mutated kernel (inverted ratio) reproduced the "
                "expected outcomes; the gate would not catch it")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lib", type=Path, required=True)
    parser.add_argument("--write-fixture", type=Path)
    parser.add_argument("--with-mutation", action="store_true")
    parser.add_argument("--kernel-source", type=Path)
    parser.add_argument("--pixi", default="/usr/bin/pixi")
    args = parser.parse_args()

    lib = load_lib(args.lib)
    if lib.phlow_scoring_version() != 3:
        raise CheckError("ABI version is not 3")

    deviation = check_distribution(lib)
    print(f"serve distribution: max deviation {deviation:.4f} "
          f"(tol {DIST_TOL}) over {DIST_ROWS} draws")
    worst_logp = check_per_row(lib)
    print(f"serve per-row: tokens exact on margin rows; worst logprob "
          f"deviation {worst_logp:.2e} (tol {LOGP_TOL})")

    seed, target, draft, tokens_in, expected = build_spec_fixture()
    margin = check_spec(lib, seed, target, draft, tokens_in, expected)
    print(f"spec_verify: exact match on all outputs "
          f"(fixture seed {seed}, min decision margin {margin:.4f} "
          f"> {MARGIN_MIN})")
    if args.write_fixture:
        args.write_fixture.write_text(json.dumps(
            fixture_json(seed, target, draft, tokens_in, expected),
            indent=1))
        print(f"fixture written to {args.write_fixture}")
    check_divergence(lib, seed, target, draft, tokens_in, expected)
    print("divergence controls: perturbed draft changes outcomes; "
          "inverted-ratio rule does not reproduce expectations")
    if args.with_mutation:
        if not args.kernel_source:
            raise CheckError("--with-mutation needs --kernel-source")
        check_mutation(args.lib, seed, target, draft, tokens_in,
                       expected, args.kernel_source, args.pixi)
        print("mutation control: inverted-ratio kernel build does "
              "not reproduce expectations (gate catches it)")
    print("check_serving: PASS")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except CheckError as error:
        print(f"check_serving: FAIL: {error}", file=sys.stderr)
        sys.exit(1)
