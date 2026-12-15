//! Lane status for phlow: the estate's answer to "is that lane
//! still working, or did it die quietly?".
//!
//! Plain words: work in this estate runs as *lanes* — bounded
//! commissions executed by agents and driver scripts, often inside
//! one long brokered build or one slow transfer that produces no
//! visible activity for an hour or more. Before this crate, the only
//! liveness signal was the agent runtime's last-activity timestamp,
//! which cannot distinguish a working lane from a dead one. Lanes now
//! report a small status record (see [`schema`]) into a store (see
//! [`store`]) at phase boundaries and on a heartbeat; readers get a
//! classified board (see [`board`]) instead of a guess, and the
//! observe-mode classifier (see [`classify`]) logs verdicts with
//! their evidence while taking no action.
//!
//! Surfaces: `phlow lane-status report|beat|board|classify|dir`
//! (CLI, also the bash-callable emitter), the TUI `/lanes` command,
//! and this crate's API for lane drivers that link phlow crates.
//!
//! # Bounds
//!
//! - [`LANES_MAX`]: most lane files one board read accepts.
//! - [`STATUS_FILE_MAX_BYTES`]: largest accepted status record.
//! - [`LANE_ID_MAX_BYTES`], [`COMMISSION_MAX_BYTES`],
//!   [`STEP_MAX_BYTES`], [`SUMMARY_MAX_BYTES`],
//!   [`BROKER_STATE_MAX_BYTES`], [`PHASE_MAX_BYTES`]: field caps,
//!   enforced on write and on read.
//!
//! # Unsafe policy
//!
//! This crate forbids unsafe code outright. The liveness probe is
//! `/proc` existence, not a signal syscall.

#![forbid(unsafe_code)]

pub mod board;
pub mod classify;
pub mod schema;
pub mod store;

pub use board::{Board, LaneView, read_board};
pub use classify::{
    Classification, FixedProbe, HEARTBEAT_FRESH_MS, LivenessProbe, OBSERVATION_LOG_MAX_BYTES,
    OBSERVATION_LOG_NAME, PROGRESS_FRESH_MS, ProcProbe, Thresholds, Verdict, classify,
    classify_all, classify_missing, observe,
};
pub use schema::{LaneStatus, Outcome, Phase, Progress, SCHEMA_VERSION, validate_lane_id};
pub use store::{ENV_DIR, LaneFile, StatusStore};

/// Most lane files one board read accepts. Beyond this the read
/// refuses rather than truncating silently: a board that drops lanes
/// is worse than one that errors.
pub const LANES_MAX: usize = 512;

/// Largest accepted status record, in bytes. A record is a handful of
/// short fields; 64 KiB is generous headroom and a hard stop for a
/// hostile or runaway writer.
pub const STATUS_FILE_MAX_BYTES: u64 = 64 * 1024;

/// Longest accepted lane identifier, in bytes. The id is also the
/// store file's stem; see [`schema::validate_lane_id`] for the rules.
pub const LANE_ID_MAX_BYTES: usize = 128;

/// Longest accepted commission line, in bytes.
pub const COMMISSION_MAX_BYTES: usize = 256;

/// Longest accepted phase name, in bytes (a parse bound; the six
/// real names are far shorter).
pub const PHASE_MAX_BYTES: usize = 64;

/// Longest accepted current-step line, in bytes.
pub const STEP_MAX_BYTES: usize = 512;

/// Longest accepted outcome summary, in bytes.
pub const SUMMARY_MAX_BYTES: usize = 512;

/// Longest accepted broker-state string, in bytes.
pub const BROKER_STATE_MAX_BYTES: usize = 64;

/// Now, as unix epoch milliseconds. The one clock read in the crate;
/// everything else takes `now_ms` as a parameter so verdicts are
/// reproducible in tests.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
