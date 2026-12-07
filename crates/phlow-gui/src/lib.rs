//! phlow-gui — the gated GUI-agent surface.
//!
//! Sico-GUI-4B (Microsoft, MIT) drives an Android emulator through a
//! perceive→act loop. The 2026-12-07 estate trial (verdict ADAPT) established
//! the model's failure shape: it never made a false success claim in 40
//! adversarial steps, but it loops instead of concluding, and its own
//! `status: complete` is a claim, not evidence. This crate is the harness the
//! trial required before any phlow/diver surface:
//!
//! - [`action`] — the Sico action protocol, parsed from untrusted model
//!   output through a closed serde contract.
//! - [`loopbreak`] — a pure repeated-action loop breaker (step caps live in
//!   the task spec; the breaker kills the spin itself).
//! - [`predicate`] — per-task declared end-state predicates, evaluated
//!   purely over a [`predicate::Facts`] snapshot the driver collects from
//!   adb ground truth.
//! - [`decide`] — the pure completion authority: success is decided by
//!   predicate satisfaction over ground truth, never by the agent's claim.
//!   Agent claims are advisory inputs; a `complete` claim against an unmet
//!   (or pre-existing) end-state is recorded as a false claim.
//! - [`prompt`] — the vendor harness prompts and the model-output parser.
//! - [`task`] — the task-spec contract (prompt, step cap, predicates).
//! - [`assist`] — the declared driver assists (`slider_set`,
//!   `toggle_set`): spec-declared composite manipulations the driver
//!   performs mechanically under bounded budgets, with the measurement
//!   package (recorded ledger, dual model/system scoring, ablation)
//!   built into the same module. A declaration may carry hierarchy
//!   preconditions, judged by the gate at admission against the
//!   driver's snapshot of the live UI. Assists never judge;
//!   [`decide`] does.
//!
//! The library does no I/O. `phlow-gui-driver` (adb + vLLM HTTP) and
//! `phlow-gui-replay` (loop-breaker controls over recorded traces) are the
//! shells. On-screen text is untrusted data throughout: nothing the device
//! displays can change a task spec, a predicate, or a verdict.

pub mod action;
pub mod assist;
pub mod decide;
pub mod loopbreak;
pub mod predicate;
pub mod prompt;
pub mod task;
