//! Integration tests for the ABI v3 serving surface
//! (`backend::serve_sample` / `backend::spec_verify`): fused per-row
//! sampling and speculative verification through the dispatch, gated
//! against the crate's f64 reference.
//!
//! Gate classes, stated plainly:
//! - Speculative verification is EXACT: accept/reject decisions,
//!   output tokens, kinds, and first-reject positions must equal the
//!   reference's, element for element. The fixtures keep their
//!   probabilities away from the decision thresholds (peaked
//!   distributions), so f32-device vs f64-reference noise cannot
//!   legitimately flip a decision; a flip is a failure, not noise.
//! - Serving sampling is agreement-class: tokens must agree on these
//!   margin fixtures and logprobs must agree at f32 precision; the
//!   distributional gate over many draws lives in
//!   tools/check_serving.py (sampling parity is distributional, not
//!   bit-exact, by design).
//! - The divergence control is in-file: perturbing the draft
//!   distributions must change the verification outcome, and the
//!   test asserts the change — a verification path that accepts
//!   everything (or anything independent of the draft) fails here.
#![cfg(feature = "trainlab-contract")]

use std::sync::Mutex;

use randori::backend::{self, BackendConfig};
use randori::reference::{self, SampleParams};

/// GPU work is serialized per test file (see backend_run.rs).
static GPU_LOCK: Mutex<()> = Mutex::new(());

fn gpu_guard() -> std::sync::MutexGuard<'static, ()> {
    GPU_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const VOCAB: usize = 16;
const ROWS: usize = 3;
const DRAFT_LEN: usize = 3;
const SEED: u64 = 42;

/// Deterministic peaked logits: position-dependent sinusoid peaks,
/// sharp enough that sampling/verification decisions sit far from
/// their thresholds.
fn peaked_row(phase: usize) -> Vec<f32> {
    let peak = phase % VOCAB;
    (0..VOCAB)
        .map(|j| {
            if j == peak {
                6.0
            } else {
                ((j * 7 + phase * 3) as f32 * 0.35).sin() * 0.5
            }
        })
        .collect()
}

fn spec_fixture() -> (Vec<f32>, Vec<f32>, Vec<i32>) {
    let mut target = Vec::new();
    let mut draft = Vec::new();
    let mut tokens = Vec::new();
    for row in 0..ROWS {
        for pos in 0..=DRAFT_LEN {
            target.extend_from_slice(&peaked_row(row * 5 + pos * 2));
            if pos < DRAFT_LEN {
                // Draft proposes the target's peak token at each
                // position, from a flatter (0.4x) distribution.
                let d = peaked_row(row * 5 + pos * 2)
                    .iter()
                    .map(|v| v * 0.4)
                    .collect::<Vec<f32>>();
                draft.extend_from_slice(&d);
                tokens.push(((row * 5 + pos * 2) % VOCAB) as i32);
            }
        }
    }
    (target, draft, tokens)
}

#[test]
fn spec_verify_matches_reference_exactly() {
    let _guard = gpu_guard();
    let (target, draft, tokens) = spec_fixture();
    let config = BackendConfig {
        gpu_free_mib_min: 1,
        allow_reference_fallback: false,
    };
    let dispatch = backend::spec_verify(
        &target, &draft, ROWS, VOCAB, DRAFT_LEN, &tokens, SEED, &config,
    )
    .expect("spec dispatch");
    assert_eq!(
        dispatch.path.as_str(),
        "mojo",
        "gate runs on the kernel path"
    );
    let reference =
        reference::spec_verify_batch(&target, &draft, ROWS, VOCAB, DRAFT_LEN, &tokens, SEED);
    for (row, outcome) in reference.iter().enumerate() {
        let base = row * (DRAFT_LEN + 1);
        assert_eq!(
            dispatch.value.tokens[base..base + DRAFT_LEN + 1],
            outcome.tokens,
            "row {row} tokens"
        );
        assert_eq!(dispatch.value.accepted[row], outcome.accepted as i32);
        assert_eq!(dispatch.value.kinds[row], outcome.kind);
        assert_eq!(dispatch.value.first_rejects[row], outcome.first_reject);
    }
}

#[test]
fn spec_verify_divergence_control_trips() {
    let _guard = gpu_guard();
    let (target, draft, tokens) = spec_fixture();
    let config = BackendConfig {
        gpu_free_mib_min: 1,
        allow_reference_fallback: false,
    };
    let baseline = backend::spec_verify(
        &target, &draft, ROWS, VOCAB, DRAFT_LEN, &tokens, SEED, &config,
    )
    .expect("baseline dispatch")
    .value;
    // Perturb the draft: a draft that confidently proposes a
    // different token (peak shifted by 5) than the target favours.
    // Verification outcomes must change -- with the original peaked
    // draft every ratio sat above 1 and nothing could reject.
    let mut perturbed = Vec::new();
    let mut perturbed_tokens = Vec::new();
    for row in 0..ROWS {
        for pos in 0..DRAFT_LEN {
            perturbed.extend_from_slice(&peaked_row(row * 5 + pos * 2 + 5));
            perturbed_tokens.push(((row * 5 + pos * 2 + 5) % VOCAB) as i32);
        }
    }
    let changed = backend::spec_verify(
        &target,
        &perturbed,
        ROWS,
        VOCAB,
        DRAFT_LEN,
        &perturbed_tokens,
        SEED,
        &config,
    )
    .expect("perturbed dispatch")
    .value;
    assert!(
        changed.tokens != baseline.tokens
            || changed.accepted != baseline.accepted
            || changed.kinds != baseline.kinds,
        "perturbed draft must change verification outcomes"
    );
    // And the perturbed kernel output still matches the reference on
    // the perturbed input exactly (the change is the algorithm's,
    // not noise).
    let reference = reference::spec_verify_batch(
        &target,
        &perturbed,
        ROWS,
        VOCAB,
        DRAFT_LEN,
        &perturbed_tokens,
        SEED,
    );
    for (row, outcome) in reference.iter().enumerate() {
        let base = row * (DRAFT_LEN + 1);
        assert_eq!(changed.tokens[base..base + DRAFT_LEN + 1], outcome.tokens);
        assert_eq!(changed.accepted[row], outcome.accepted as i32);
    }
}

#[test]
fn serve_sample_matches_reference_on_margin_fixture() {
    let _guard = gpu_guard();
    let mut logits = Vec::new();
    for row in 0..ROWS {
        logits.extend_from_slice(&peaked_row(row * 3));
    }
    let params = vec![
        SampleParams {
            temperature: 0.0,
            top_k: 0,
            top_p: 1.0,
            seed: 7,
            draw_index: 0,
        },
        SampleParams {
            temperature: 0.7,
            top_k: 4,
            top_p: 0.95,
            seed: 8,
            draw_index: 1,
        },
        SampleParams {
            temperature: 1.3,
            top_k: 0,
            top_p: 1.0,
            seed: 9,
            draw_index: 2,
        },
    ];
    let config = BackendConfig {
        gpu_free_mib_min: 1,
        allow_reference_fallback: false,
    };
    let dispatch =
        backend::serve_sample(&logits, ROWS, VOCAB, &params, &config).expect("serve dispatch");
    assert_eq!(dispatch.path.as_str(), "mojo");
    let reference = reference::serve_sample_batch(&logits, ROWS, VOCAB, &params);
    for (row, outcome) in reference.iter().enumerate() {
        assert_eq!(
            dispatch.value.tokens[row], outcome.token,
            "row {row} token (margin fixture: agreement is the gate)"
        );
        let diff = (dispatch.value.logps[row] - outcome.logprob).abs();
        assert!(diff < 1e-3, "row {row} logprob diff {diff}");
    }
    // Greedy row must carry the argmax of its peaked row.
    assert_eq!(dispatch.value.tokens[0], 0);
}
