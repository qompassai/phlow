//! Typed errors for Time-Skip transactions.
//!
//! Every failure a transaction operation can report. Variants carry
//! bounded context only — never file contents, never secrets.

use std::fmt;
use std::io;

/// Failure of a Time-Skip store or transaction operation.
#[derive(Debug)]
pub enum TimeskipError {
    /// A caller-supplied path failed validation. The message names the
    /// rule that rejected it.
    InvalidPath(String),
    /// No transaction with this id exists in the store.
    NotFound(String),
    /// The transaction is already closed (`kept` or `restored`); the
    /// requested operation needs an open transaction.
    AlreadyClosed(String),
    /// Another open transaction already covers this path. Carries the
    /// path and the open transaction's id.
    AlreadyOpen { path: String, tx: String },
    /// A file exceeded the per-file byte cap. Carries the cap, not data.
    FileTooLarge { path: String, limit_bytes: u64 },
    /// The transaction would exceed the per-transaction file-count cap.
    TooManyFiles { limit: usize },
    /// The transaction would exceed the per-transaction byte cap.
    TotalTooLarge { limit_bytes: u64 },
    /// A preserved blob named by a manifest is absent from the store.
    BlobMissing { sha256: String },
    /// A preserved blob's bytes no longer hash to its content address;
    /// restore refuses rather than writing corrupt content.
    BlobCorrupt { sha256: String },
    /// A transaction manifest exists but does not parse or fails
    /// validation. Carries the transaction id and a bounded reason.
    ManifestCorrupt { tx: String, reason: String },
    /// The target path resolves through a symbolic link; preserve and
    /// restore refuse to follow links.
    SymlinkRefused { path: String },
    /// The system clock could not produce a usable timestamp.
    Clock(&'static str),
    /// An underlying I/O failure that is none of the above.
    Io(io::Error),
}

impl fmt::Display for TimeskipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimeskipError::InvalidPath(reason) => write!(f, "invalid path: {reason}"),
            TimeskipError::NotFound(id) => write!(f, "no such transaction: {id}"),
            TimeskipError::AlreadyClosed(id) => {
                write!(f, "transaction {id} is already closed")
            }
            TimeskipError::AlreadyOpen { path, tx } => {
                write!(f, "{path} is already covered by open transaction {tx}")
            }
            TimeskipError::FileTooLarge { path, limit_bytes } => {
                write!(f, "{path} exceeds the {limit_bytes} byte per-file limit")
            }
            TimeskipError::TooManyFiles { limit } => {
                write!(f, "transaction exceeds the {limit} file limit")
            }
            TimeskipError::TotalTooLarge { limit_bytes } => {
                write!(f, "transaction exceeds the {limit_bytes} byte total limit")
            }
            TimeskipError::BlobMissing { sha256 } => {
                write!(f, "preserved original {sha256} is missing from the store")
            }
            TimeskipError::BlobCorrupt { sha256 } => {
                write!(
                    f,
                    "preserved original {sha256} failed its hash check; refusing"
                )
            }
            TimeskipError::ManifestCorrupt { tx, reason } => {
                write!(f, "transaction {tx} manifest is corrupt: {reason}")
            }
            TimeskipError::SymlinkRefused { path } => {
                write!(f, "{path} is a symbolic link; refusing to follow it")
            }
            TimeskipError::Clock(reason) => write!(f, "clock error: {reason}"),
            TimeskipError::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for TimeskipError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TimeskipError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for TimeskipError {
    fn from(err: io::Error) -> TimeskipError {
        TimeskipError::Io(err)
    }
}

impl From<rustix::io::Errno> for TimeskipError {
    fn from(err: rustix::io::Errno) -> TimeskipError {
        TimeskipError::Io(err.into())
    }
}
