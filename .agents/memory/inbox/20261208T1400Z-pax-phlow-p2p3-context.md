# P2 context-prune + P3 reversible range compression landed (local branch)

Date: 2026-12-08. Branch: `pax/phlow-p2p3-20261208` (local only, not
pushed, not merged — Pax gates). Base: `fe19c0e`.

- P2 commit `6e13245`: intake context-prune mechanism landed as
  `crates/phlow-agent/src/solpi/context_prune.rs` beside
  `context_compact.rs`; `SolpiFeature::ContextPrune` via
  `SolpiAgentConfig`, disabled by default;
  `evaluate_prune_then_compact` composes prune-first-then-compact
  with no double-counted bytes. Gates: `tests/context_prune.rs`
  12/12; full phlow-agent suite at that tree green (72 lib + 23
  integration + 12 new, 1 ignored, 0 failed, rc=0).
- P3 design commit `436427b`: `docs/context-compression-design.md`,
  written before the build, solely from intake CENSUS.md §4
  (sha256 be402cc0b3f4cb7368026b24ad106c3842b4e446d87b2a19feaa45b06ac7fb0b).
  Reference is AGPL; no reference code read or used.
- P3 build: `solpi/context_compress.rs` — `CompressionStore` with
  compress / decompress / recompress, permission tri-state
  (Ask default), P2 protection model, measured pressure limits
  (bytes or % of window, per-model min overrides), nudge cadence,
  `Summariser` trait seam (no model calls in-module; phlow-llm
  binding is a follow-on). `SolpiFeature::RangeCompression`,
  disabled by default. Gates: `tests/context_compress.rs` 8/8, rc=0.
- NOT RUN: full phlow-agent regression on the final (P3) tree —
  environmental: `/tmp/primo-heavy.lock` contention from parallel
  lanes; two flock waits timed out (1700 s and 3300 s) without
  acquiring the lock. Re-run before any merge gate.

Validation commands: `cargo test -p phlow-agent --test context_prune`,
`cargo test -p phlow-agent --test context_compress`,
`cargo test -p phlow-agent` (P2 tree only).
