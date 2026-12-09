//! Per-session tool-catalog pruning with confidence-gated escalation.
//!
//! Plain words: an agent session that attaches a large MCP catalog pays
//! for every tool schema on every turn. This crate picks, once at
//! session start, the small subset of the catalog the session is likely
//! to need, and restores tools observably if the session proves the
//! pick wrong. It is a clean-room re-authoring of the method published
//! in arXiv:2612.12523 ("Tool-Prune", Hemanth HM, CC BY 4.0); no
//! reference code was read or used. The design record, including every
//! place the paper under-specifies its own method and what was chosen
//! there, is `../DESIGN.md`.
//!
//! # Shape
//!
//! - [`retriever`] — the offline quantized retriever: schema-weighted
//!   features, corpus-IDF Count-Sketch (d = 1024), SRHT rotation,
//!   4-bit PolarQuant + QJL residual scoring, sigmoid calibration.
//! - [`select`] — the uncertainty-aware drop-off filter that sizes a
//!   candidate set instead of returning a rigid Top-k.
//! - [`session`] — the session pruner: prune once from the session
//!   brief, an always-on core set, wrong-prune incidents, and
//!   append-only escalation (single tool + neighbourhood, then the
//!   full catalog at the incident limit). Tranche 2 adds criteria
//!   hints: session-side hints ride alongside the brief, per-tool
//!   hints merge into a tool's criteria at index time, and every
//!   hinted prune records the exact set difference the hints caused
//!   against a bare-brief shadow prune.
//!
//! # Bounds
//!
//! - [`MAX_TOOLS`]: largest catalog the index accepts.
//! - [`MAX_TEXT_BYTES`]: largest single text field feature-extracted.
//! - [`MAX_QUERY_BYTES`]: largest brief/query text accepted.
//! - All arithmetic is f64 over fixed-size arrays; iteration order is
//!   catalog order everywhere it can affect output, so scoring is
//!   deterministic for a fixed catalog and build of this crate.
//!
//! # Unsafe policy
//!
//! This crate forbids unsafe code outright, matching phlow's house
//! style (the tree this layer is fitted to).

#![forbid(unsafe_code)]

pub mod retriever;
pub mod select;
pub mod session;
pub mod text;

/// Largest catalog (in tools) the index accepts. The largest fleet
/// surface of record is 260 tools (fathom `--profile full`); this cap
/// leaves two orders of magnitude of headroom while keeping every
/// per-tool allocation bounded.
pub const MAX_TOOLS: usize = 100_000;

/// Largest single text field (description, criteria) fed to feature
/// extraction, in bytes. Longer fields are truncated at a char
/// boundary; extraction is a routing signal, not evidence, so a
/// truncated tail cannot change a verdict — only a ranking.
pub const MAX_TEXT_BYTES: usize = 65_536;

/// Largest session brief / query text accepted, in bytes.
pub const MAX_QUERY_BYTES: usize = 65_536;

/// Estate token estimator: `ceil(chars / 4)` over the serialized form,
/// the same estimator the CCR benefit study and gunsmith census use,
/// so every token figure this crate reports compares directly with
/// theirs.
pub fn est_tokens(serialized: &str) -> usize {
    serialized.len().div_ceil(4)
}
