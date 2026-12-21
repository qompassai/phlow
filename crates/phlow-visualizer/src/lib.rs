//! phlow-visualizer — the fleet visualizer, living inside phlow
//! (Option 2, adopted by Owner ruling 2026-12-20 after the two trial
//! builds were compared; it won on state fidelity).
//!
//! Plain words: this crate links phlow's own lane-state crates
//! (`phlow-lanestatus` for lane lifecycle, `phlow-attention` for the
//! focus board) and reads agent state natively, in-process — no IPC,
//! no transcript scraping, no wire format between the state and the
//! renderer.
//!
//! Surfaces: a terminal rendering and a web stage (the sibling
//! `phlow-visualizer-web` Leptos/WASM crate draws the atlas this
//! crate emits; HTMX panels are emitted as fragments). The terminal
//! surface chooses its renderer at startup by *probing* the terminal
//! (see `probe`): kitty graphics where the terminal answers the
//! protocol's own query, half-block cells where it does not. The
//! choice is never made from the terminal's name — the trials
//! measured ghostty 1.4 rendering kitty pixel-exact while foot 1.29
//! silently dropped the same stream, so a name table would encode
//! exactly the assumption the evidence refutes.
//!
//! Sprite art is placeholder-class (procedural, estate-authored);
//! keeper art is a separate, Owner-gated step.

#![forbid(unsafe_code)]

pub mod fixture;
pub mod kitty;
pub mod model;
pub mod png;
pub mod probe;
pub mod scene;
pub mod sprites;
pub mod term;
