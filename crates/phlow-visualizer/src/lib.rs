//! phlow-visualizer — TRIAL, Option 2 (Owner ruling 2026-12-20: trial
//! options 2 and 3 and compare).
//!
//! Plain words: this crate is the fleet visualizer built *inside*
//! phlow. It links phlow's own lane-state crates (`phlow-lanestatus`
//! for lane lifecycle, `phlow-attention` for the focus board) and
//! reads agent state natively, in-process — no IPC, no transcript
//! scraping, no wire format between the state and the renderer. That
//! native read is Option 2's claimed benefit; `measure` in the binary
//! quantifies it against a serialised round-trip of the same data.
//!
//! Surfaces: a terminal rendering (half-block ANSI) and a web stage
//! (the sibling `phlow-visualizer-web` Leptos/WASM crate draws the
//! atlas this crate emits; HTMX panels are emitted as fragments).
//!
//! This is a trial: it lives on a branch, lands nowhere, and its
//! report carries the measures the comparison runs on.

#![forbid(unsafe_code)]

pub mod fixture;
pub mod kitty;
pub mod model;
pub mod png;
pub mod scene;
pub mod sprites;
pub mod term;
