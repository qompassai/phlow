//! Time-Skip edit transactions for the phlow agent runtime.
//!
//! Before an agent (or a tool acting for one) edits a file, the
//! original is preserved in a content-addressed store; when the edit
//! is done, the operator's configured check suite judges the result;
//! a human — or the driving agent under stated policy — then keeps
//! the edits or restores the originals from a compare view.
//!
//! The primitive is **VCS-independent**: it never reads or writes git
//! state and works identically in a tree with no git, a dirty git
//! tree, and a clean one. It is also **honest about judgment**: when
//! no checks are configured, every transaction summary carries the
//! disclosure [`UNJUDGED_DISCLOSURE`] in plain copy — an unjudged
//! result is disclosed, never silently passed.
//!
//! Store layout (under `<workspace>/.phlow-timeskip/`):
//!
//! - `blobs/<sha256>` — preserved originals, content-addressed,
//!   written once, hash-verified before every restore.
//! - `tx/<id>/tx.json` — one JSON manifest per transaction; the
//!   manifest is the transaction's entire state, so a crashed process
//!   leaves a recoverable open transaction, never a torn one.
//!
//! Retention (enforced by [`Timeskip::gc`]): closed transactions are
//! evicted after [`RETENTION_MS`] or, oldest-closed first, while the
//! store exceeds [`STORE_BYTES_MAX`]; open transactions are never
//! evicted; unreferenced blobs are swept after eviction.
//!
//! Design provenance: clean-room implementation of the Time-Skip
//! mechanism (preserved original + configured checks + keep/restore)
//! as specified by the estate's Strata app review (2026-12-14). No
//! third-party code, text, or assets are used.

#![forbid(unsafe_code)]

mod diff;
mod error;
mod store;
mod transaction;

pub use diff::{DIFF_LINES_MAX, DIFF_OUTPUT_BYTES_MAX, looks_like_text, unified_diff};
pub use error::TimeskipError;
pub use transaction::{
    CheckResultRecord, CheckRun, GcReport, Judgment, Manifest, Timeskip, TxEntry, TxState,
    TxSummary, Verdict,
};

/// Directory name of the store inside a workspace root.
pub const STORE_DIR_NAME: &str = ".phlow-timeskip";

/// The disclosure printed in every summary of a transaction no check
/// suite judged. Verbatim by design: surfaces must not paraphrase it.
pub const UNJUDGED_DISCLOSURE: &str = "no checks configured — result unjudged";

/// Maximum bytes preserved per file (64 MiB).
pub const FILE_BYTES_MAX: u64 = 64 * 1024 * 1024;
/// Maximum files in one transaction.
pub const TX_FILES_MAX: usize = 256;
/// Maximum total preserved bytes in one transaction (256 MiB).
pub const TX_TOTAL_BYTES_MAX: u64 = 256 * 1024 * 1024;
/// Maximum bytes of one transaction manifest (1 MiB).
pub const MANIFEST_BYTES_MAX: u64 = 1024 * 1024;
/// Maximum total compare output across a transaction (1 MiB).
pub const DIFF_TOTAL_BYTES_MAX: usize = 1024 * 1024;
/// Maximum transaction directories scanned in one operation.
pub const TX_SCAN_MAX: usize = 4096;
/// Retention for closed transactions: 30 days, in milliseconds.
pub const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Store byte cap enforced by gc (512 MiB).
pub const STORE_BYTES_MAX: u64 = 512 * 1024 * 1024;
