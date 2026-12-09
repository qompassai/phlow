//! Reversible message-range compression (P3 programme item).
//!
//! Design: `crates/phlow-agent/docs/context-compression-design.md`,
//! written first (2026-12-08) solely from the behavioural description
//! in the intake census §4. The reference implementation is
//! AGPL-3.0-or-later: its code was never read for this module and none
//! is used. Mechanism crosses; content never does.
//!
//! Model- or user-driven compression of transcript message ranges
//! (or single messages) into caller-supplied summaries. Originals are
//! persisted in a per-session archive, so any range can be
//! **decompressed** byte-for-byte and **recompressed** with a new
//! summary. Compression is governed by a permission tri-state
//! (`Ask | Allow | Deny`), the P2 protection model, measured pressure
//! limits (absolute bytes or a percentage of the window, with
//! per-model overrides), and a nudge cadence.
//!
//! Like the rest of `solpi`, this module makes **no model or network
//! calls**: the [`Summariser`] trait is the seam a phlow-llm
//! summariser can bind later; the build takes caller-supplied
//! summaries. Sizes are measured from message content here, never
//! trusted from caller claims.
//!
//! The same store also carries **excision** (SRGuard Tranche 1,
//! Piece C): a security range rewrite that quarantines a span
//! behind a typed marker with a logged record, originals archived
//! for byte-for-byte restore. The record format lives in
//! [`super::context_excise`]; the operation is
//! [`CompressionStore::excise`].
//!
//! Disabled by default: every mutating operation refuses unless the
//! caller enabled [`super::SolpiFeature::RangeCompression`] through
//! [`super::SolpiAgentConfig::enable`].

use std::collections::BTreeMap;
use std::fmt;

use super::context_excise::{DETAIL_BYTES_MAX, ExcisionReason, ExcisionReceipt, ExcisionRecord};
use super::context_prune::{ItemKind, PruneConfig, glob_match};
use super::{SolpiAgentConfig, SolpiFeature};

/// Maximum messages held live.
pub const MESSAGES_MAX: usize = 4096;
/// Maximum compressed ranges held in the archive.
pub const RANGES_MAX: usize = 256;
/// Maximum bytes of one compression summary.
pub const SUMMARY_BYTES_MAX: usize = 64 * 1024;
/// Maximum total bytes of archived originals.
pub const ARCHIVE_BYTES_MAX: usize = 16 * 1024 * 1024;
/// Default context window in bytes for the pressure model.
pub const WINDOW_BYTES_DEFAULT: usize = 256 * 1024;
/// Default nudge cadence, in turns.
pub const NUDGE_CADENCE_TURNS_DEFAULT: u32 = 3;
/// Summary message ids are allocated from the top of the id space
/// (`SUMMARY_ID_BASE - range_id`) so they cannot collide with
/// caller-allocated message ids in practice; `push` refuses ids in
/// the reserved band.
pub const SUMMARY_ID_BASE: u64 = u64::MAX - 1_000_000;

/// One transcript message, as seen by the compression store. Carries
/// the same protection inputs as P2's `TranscriptItem`, plus a
/// `tagged` flag (protected tagged content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressibleMessage {
    /// Stable message identifier; never reused.
    pub id: u64,
    /// Turn the message belongs to (monotonic).
    pub turn: u32,
    /// Message kind.
    pub kind: ItemKind,
    /// Producing tool name, for tool outputs.
    pub tool: Option<String>,
    /// Message content; this module measures `content.len()` itself.
    pub content: String,
    /// Pinned messages are never compressed.
    pub pinned: bool,
    /// Tagged content is never compressed.
    pub tagged: bool,
    /// Files this message references (for protection).
    pub file_refs: Vec<String>,
}

/// Compression span mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressMode {
    /// A contiguous range of at least two messages.
    Range,
    /// Exactly one message.
    Message,
}

/// The compress permission tri-state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressPermission {
    /// Refuse unless the call carries explicit approval.
    Ask,
    /// Compress without per-call approval.
    Allow,
    /// Always refuse.
    Deny,
}

/// A pressure limit: absolute bytes, or a percentage of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureLimit {
    /// Absolute byte count.
    Bytes(usize),
    /// Percentage of the window, 1..=100.
    PercentOfWindow(u32),
}

impl PressureLimit {
    /// Resolve to bytes against a window size.
    pub fn resolve(&self, window_bytes: usize) -> Result<usize, CompressError> {
        match *self {
            PressureLimit::Bytes(n) => Ok(n),
            PressureLimit::PercentOfWindow(pct) => {
                if pct == 0 || pct > 100 {
                    return Err(CompressError::InvalidLimit { pct });
                }
                Ok(window_bytes.saturating_mul(pct as usize) / 100)
            }
        }
    }
}

/// Compression policy. The permission defaults to `Ask`.
#[derive(Debug, Clone)]
pub struct CompressPolicy {
    /// Permission tri-state for compress / recompress.
    pub permission: CompressPermission,
    /// Context window in bytes for pressure resolution.
    pub window_bytes: usize,
    /// At or above this live size, nudges may fire and `over_min` is set.
    pub min_limit: PressureLimit,
    /// At or above this live size, `over_max` is set.
    pub max_limit: PressureLimit,
    /// Minimum turns between nudges.
    pub nudge_cadence_turns: u32,
    /// Protection model, shared with P2 (protected tools, protected
    /// file patterns, user-message protection, recent-turn window).
    pub protection: PruneConfig,
    /// Per-model overrides of `min_limit`, keyed by model name.
    pub model_min_overrides: BTreeMap<String, PressureLimit>,
}

impl Default for CompressPolicy {
    fn default() -> Self {
        Self {
            permission: CompressPermission::Ask,
            window_bytes: WINDOW_BYTES_DEFAULT,
            min_limit: PressureLimit::PercentOfWindow(75),
            max_limit: PressureLimit::PercentOfWindow(95),
            nudge_cadence_turns: NUDGE_CADENCE_TURNS_DEFAULT,
            protection: PruneConfig::default(),
            model_min_overrides: BTreeMap::new(),
        }
    }
}

impl CompressPolicy {
    /// The min limit in force for `model` (override, else default).
    pub fn min_limit_for(&self, model: Option<&str>) -> Result<usize, CompressError> {
        let limit = model
            .and_then(|m| self.model_min_overrides.get(m))
            .unwrap_or(&self.min_limit);
        limit.resolve(self.window_bytes)
    }
}

/// The summariser seam. A phlow-llm-backed implementation can bind
/// here later; this module ships no model-calling implementation.
pub trait Summariser {
    /// Produce a summary of `messages`, bounded by the caller to
    /// [`SUMMARY_BYTES_MAX`] before it is accepted.
    fn summarise(&self, messages: &[CompressibleMessage]) -> Result<String, CompressError>;
}

/// Compression failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompressError {
    /// The feature is not enabled in the agent config.
    NotEnabled,
    /// Permission is `Deny`.
    PermissionDenied,
    /// Permission is `Ask` and the call carried no approval.
    NeedsApproval,
    /// No message ids were given.
    EmptyRange,
    /// The span does not match the mode (range < 2, message != 1).
    ModeSpan,
    /// The ids are not a contiguous, in-order slice of the live list.
    NonContiguous,
    /// A named message id is not live.
    UnknownMessage(u64),
    /// A message inside the span is protected; nothing was compressed.
    Protected(u64),
    /// The summary exceeds [`SUMMARY_BYTES_MAX`].
    SummaryTooLarge(usize),
    /// The archive already holds [`RANGES_MAX`] ranges.
    ArchiveFull,
    /// Archiving would exceed [`ARCHIVE_BYTES_MAX`].
    ArchiveBytesExceeded,
    /// No archived range with this id.
    UnknownRange(u64),
    /// A percentage limit outside 1..=100.
    InvalidLimit { pct: u32 },
    /// The live list already holds [`MESSAGES_MAX`] messages.
    MessagesFull,
    /// A pushed id duplicates a live id or sits in the summary band.
    DuplicateMessage(u64),
    /// A summariser failed; its message is carried, bounded by Display.
    SummariserFailed(String),
    /// An excision's detail text exceeds
    /// [`super::context_excise::DETAIL_BYTES_MAX`].
    ExcisionDetailTooLarge(usize),
}

impl fmt::Display for CompressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompressError::NotEnabled => write!(f, "range compression is not enabled"),
            CompressError::PermissionDenied => write!(f, "compress permission is deny"),
            CompressError::NeedsApproval => {
                write!(f, "compress permission is ask; approval required")
            }
            CompressError::EmptyRange => write!(f, "no message ids given"),
            CompressError::ModeSpan => write!(f, "span does not match the compression mode"),
            CompressError::NonContiguous => write!(f, "ids are not a contiguous in-order slice"),
            CompressError::UnknownMessage(id) => write!(f, "message {id} is not live"),
            CompressError::Protected(id) => write!(f, "message {id} is protected"),
            CompressError::SummaryTooLarge(n) => write!(f, "summary of {n} bytes exceeds the cap"),
            CompressError::ArchiveFull => write!(f, "compressed-range archive is full"),
            CompressError::ArchiveBytesExceeded => write!(f, "archive byte cap would be exceeded"),
            CompressError::UnknownRange(id) => write!(f, "no archived range {id}"),
            CompressError::InvalidLimit { pct } => {
                write!(f, "pressure percentage {pct} outside 1..=100")
            }
            CompressError::MessagesFull => write!(f, "live message list is full"),
            CompressError::DuplicateMessage(id) => {
                write!(f, "message id {id} duplicates or is reserved")
            }
            CompressError::SummariserFailed(msg) => write!(f, "summariser failed: {msg}"),
            CompressError::ExcisionDetailTooLarge(n) => {
                write!(f, "excision detail of {n} bytes exceeds the cap")
            }
        }
    }
}

impl std::error::Error for CompressError {}

/// What a successful compress did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressReceipt {
    /// Archive range id (for decompress / recompress).
    pub range_id: u64,
    /// Id of the summary message now standing in the live list.
    pub summary_id: u64,
    /// Original message ids, in order.
    pub original_ids: Vec<u64>,
    /// Measured bytes of the originals.
    pub bytes_before: usize,
    /// Measured bytes of the summary.
    pub bytes_after: usize,
}

/// Measured pressure snapshot (the `context` command shape).
#[derive(Debug, Clone, PartialEq)]
pub struct CompressStats {
    /// Measured bytes of the live list.
    pub live_bytes: usize,
    /// Measured bytes held in the archive.
    pub archived_bytes: usize,
    /// Live message count.
    pub live_messages: usize,
    /// Compressed ranges currently archived.
    pub ranges: usize,
    /// live_bytes / window_bytes.
    pub pressure: f64,
    /// Live size is at or above the min limit.
    pub over_min: bool,
    /// Live size is at or above the max limit.
    pub over_max: bool,
}

struct ArchivedRange {
    mode: CompressMode,
    summary_id: u64,
    originals: Vec<CompressibleMessage>,
}

/// Per-session compression store: the live transcript plus the
/// archive of originals. In-memory; the caller owns durability.
pub struct CompressionStore {
    agent_cfg: SolpiAgentConfig,
    policy: CompressPolicy,
    live: Vec<CompressibleMessage>,
    archive: BTreeMap<u64, ArchivedRange>,
    next_range_id: u64,
    last_nudge_turn: Option<u32>,
}

impl CompressionStore {
    /// A store over an empty transcript.
    pub fn new(agent_cfg: SolpiAgentConfig, policy: CompressPolicy) -> Self {
        Self {
            agent_cfg,
            policy,
            live: Vec::new(),
            archive: BTreeMap::new(),
            next_range_id: 1,
            last_nudge_turn: None,
        }
    }

    /// Append a message to the live transcript.
    pub fn push(&mut self, message: CompressibleMessage) -> Result<(), CompressError> {
        if self.live.len() >= MESSAGES_MAX {
            return Err(CompressError::MessagesFull);
        }
        if message.id > SUMMARY_ID_BASE || self.live.iter().any(|m| m.id == message.id) {
            return Err(CompressError::DuplicateMessage(message.id));
        }
        self.live.push(message);
        Ok(())
    }

    /// The live transcript, in order.
    pub fn messages(&self) -> &[CompressibleMessage] {
        &self.live
    }

    fn gate_permission(&self, approved: bool) -> Result<(), CompressError> {
        if !self.agent_cfg.is_enabled(SolpiFeature::RangeCompression) {
            return Err(CompressError::NotEnabled);
        }
        match self.policy.permission {
            CompressPermission::Allow => Ok(()),
            CompressPermission::Deny => Err(CompressError::PermissionDenied),
            CompressPermission::Ask => {
                if approved {
                    Ok(())
                } else {
                    Err(CompressError::NeedsApproval)
                }
            }
        }
    }

    fn is_protected(&self, message: &CompressibleMessage, current_turn: u32) -> bool {
        let cfg = &self.policy.protection;
        if message.pinned || message.tagged {
            return true;
        }
        if cfg.protect_user_messages && message.kind == ItemKind::User {
            return true;
        }
        if message.turn > current_turn.saturating_sub(cfg.turn_protection) {
            return true;
        }
        if let Some(tool) = &message.tool {
            if cfg.protected_tools.contains(tool) {
                return true;
            }
        }
        message.file_refs.iter().any(|file| {
            cfg.protected_file_patterns
                .iter()
                .any(|pat| glob_match(pat, file))
        })
    }

    /// Compress the messages named by `ids` into `summary`.
    ///
    /// Validation order is part of the contract: feature gate,
    /// permission, span/mode, existence, contiguity, protection,
    /// summary and archive bounds — and no state changes until every
    /// check has passed, so a refused compress is a no-op.
    pub fn compress(
        &mut self,
        ids: &[u64],
        mode: CompressMode,
        summary: &str,
        approved: bool,
        current_turn: u32,
    ) -> Result<CompressReceipt, CompressError> {
        self.gate_permission(approved)?;
        if ids.is_empty() {
            return Err(CompressError::EmptyRange);
        }
        match mode {
            CompressMode::Message if ids.len() != 1 => return Err(CompressError::ModeSpan),
            CompressMode::Range if ids.len() < 2 => return Err(CompressError::ModeSpan),
            _ => {}
        }
        if summary.len() > SUMMARY_BYTES_MAX {
            return Err(CompressError::SummaryTooLarge(summary.len()));
        }
        let first = self
            .live
            .iter()
            .position(|m| m.id == ids[0])
            .ok_or(CompressError::UnknownMessage(ids[0]))?;
        if first + ids.len() > self.live.len()
            || self.live[first..first + ids.len()]
                .iter()
                .zip(ids.iter())
                .any(|(m, id)| m.id != *id)
        {
            // Distinguish a missing id from a merely non-contiguous one.
            for id in ids {
                if !self.live.iter().any(|m| m.id == *id) {
                    return Err(CompressError::UnknownMessage(*id));
                }
            }
            return Err(CompressError::NonContiguous);
        }
        let span = &self.live[first..first + ids.len()];
        for message in span {
            if self.is_protected(message, current_turn) {
                return Err(CompressError::Protected(message.id));
            }
        }
        if self.archive.len() >= RANGES_MAX {
            return Err(CompressError::ArchiveFull);
        }
        let bytes_before: usize = span.iter().map(|m| m.content.len()).sum();
        let archived_bytes: usize = self
            .archive
            .values()
            .flat_map(|r| r.originals.iter().map(|m| m.content.len()))
            .sum();
        if archived_bytes + bytes_before > ARCHIVE_BYTES_MAX {
            return Err(CompressError::ArchiveBytesExceeded);
        }

        let range_id = self.next_range_id;
        self.next_range_id += 1;
        let summary_id = SUMMARY_ID_BASE - range_id;
        let originals: Vec<CompressibleMessage> =
            self.live.drain(first..first + ids.len()).collect();
        let summary_message = CompressibleMessage {
            id: summary_id,
            turn: originals[0].turn,
            kind: ItemKind::Assistant,
            tool: None,
            content: summary.to_string(),
            pinned: false,
            tagged: false,
            file_refs: Vec::new(),
        };
        self.live.insert(first, summary_message);
        self.archive.insert(
            range_id,
            ArchivedRange {
                mode,
                summary_id,
                originals,
            },
        );
        Ok(CompressReceipt {
            range_id,
            summary_id,
            original_ids: ids.to_vec(),
            bytes_before,
            bytes_after: summary.len(),
        })
    }

    /// Compress via a [`Summariser`]: the summariser proposes, this
    /// store disposes (all `compress` checks still apply).
    pub fn compress_with_summariser(
        &mut self,
        ids: &[u64],
        mode: CompressMode,
        summariser: &dyn Summariser,
        approved: bool,
        current_turn: u32,
    ) -> Result<CompressReceipt, CompressError> {
        let selected: Vec<CompressibleMessage> = ids
            .iter()
            .map(|id| {
                self.live
                    .iter()
                    .find(|m| m.id == *id)
                    .cloned()
                    .ok_or(CompressError::UnknownMessage(*id))
            })
            .collect::<Result<_, _>>()?;
        let summary = summariser.summarise(&selected)?;
        self.compress(ids, mode, &summary, approved, current_turn)
    }

    /// Excise the messages named by `ids` from the live
    /// transcript (SRGuard Tranche 1, Piece C; the record format
    /// is specified in [`super::context_excise`]).
    ///
    /// The span is replaced by a typed marker message and the
    /// originals are archived exactly as a compression's are, so
    /// [`CompressionStore::decompress`] restores them
    /// byte-for-byte. The returned receipt carries the
    /// [`ExcisionRecord`]; logging it is the caller's duty (the
    /// record is the audit surface — an unlogged excision is a
    /// silent context edit, the thing this design exists to
    /// refuse).
    ///
    /// Validation order is part of the contract: feature gate,
    /// permission, detail bound, span existence and contiguity,
    /// excision protection, archive bounds — and no state changes
    /// until every check has passed, so a refused excision is a
    /// no-op.
    ///
    /// Protection differs from compression by design. Compression
    /// is a context-economy act and honours the full P2 protection
    /// model; excision is a security act whose safeguard is the
    /// record plus reversibility, so the recency window, the
    /// tagged flag, and the protected-tool list do not apply. Two
    /// protections are absolute even here: pinned messages, and
    /// user messages — the remedy targets content that entered
    /// from tools, files, or external sources; a user turn is
    /// never excisable.
    pub fn excise(
        &mut self,
        ids: &[u64],
        source_id: &str,
        reason: ExcisionReason,
        detail: &str,
        approved: bool,
    ) -> Result<ExcisionReceipt, CompressError> {
        self.gate_permission(approved)?;
        if ids.is_empty() {
            return Err(CompressError::EmptyRange);
        }
        if detail.len() > DETAIL_BYTES_MAX {
            return Err(CompressError::ExcisionDetailTooLarge(detail.len()));
        }
        let first = self
            .live
            .iter()
            .position(|m| m.id == ids[0])
            .ok_or(CompressError::UnknownMessage(ids[0]))?;
        if first + ids.len() > self.live.len()
            || self.live[first..first + ids.len()]
                .iter()
                .zip(ids.iter())
                .any(|(m, id)| m.id != *id)
        {
            for id in ids {
                if !self.live.iter().any(|m| m.id == *id) {
                    return Err(CompressError::UnknownMessage(*id));
                }
            }
            return Err(CompressError::NonContiguous);
        }
        let span = &self.live[first..first + ids.len()];
        for message in span {
            if message.pinned || message.kind == ItemKind::User {
                return Err(CompressError::Protected(message.id));
            }
        }
        if self.archive.len() >= RANGES_MAX {
            return Err(CompressError::ArchiveFull);
        }
        let bytes_before: usize = span.iter().map(|m| m.content.len()).sum();
        let archived_bytes: usize = self
            .archive
            .values()
            .flat_map(|r| r.originals.iter().map(|m| m.content.len()))
            .sum();
        if archived_bytes + bytes_before > ARCHIVE_BYTES_MAX {
            return Err(CompressError::ArchiveBytesExceeded);
        }

        let range_id = self.next_range_id;
        let record = ExcisionRecord {
            range_id,
            message_ids: ids.to_vec(),
            source_kind: ExcisionRecord::kind_token(span),
            source_id: source_id.to_string(),
            reason,
            detail: detail.to_string(),
            content_sha256: ExcisionRecord::content_digest(span),
            bytes: bytes_before,
            turn: span[0].turn,
        };
        let marker_text = record.marker_text();
        let mode = if ids.len() == 1 {
            CompressMode::Message
        } else {
            CompressMode::Range
        };
        self.next_range_id += 1;
        let marker_id = SUMMARY_ID_BASE - range_id;
        let originals: Vec<CompressibleMessage> =
            self.live.drain(first..first + ids.len()).collect();
        let marker = CompressibleMessage {
            id: marker_id,
            turn: originals[0].turn,
            kind: ItemKind::Assistant,
            tool: None,
            content: marker_text,
            pinned: false,
            tagged: false,
            file_refs: Vec::new(),
        };
        self.live.insert(first, marker);
        self.archive.insert(
            range_id,
            ArchivedRange {
                mode,
                summary_id: marker_id,
                originals,
            },
        );
        Ok(ExcisionReceipt {
            range_id,
            marker_id,
            record,
        })
    }

    /// Restore an archived range's originals at the summary's
    /// position, byte-for-byte, and drop the archive entry.
    pub fn decompress(&mut self, range_id: u64) -> Result<Vec<u64>, CompressError> {
        if !self.agent_cfg.is_enabled(SolpiFeature::RangeCompression) {
            return Err(CompressError::NotEnabled);
        }
        let archived = self
            .archive
            .remove(&range_id)
            .ok_or(CompressError::UnknownRange(range_id))?;
        let pos = self
            .live
            .iter()
            .position(|m| m.id == archived.summary_id)
            .ok_or(CompressError::UnknownMessage(archived.summary_id))?;
        self.live.remove(pos);
        let ids: Vec<u64> = archived.originals.iter().map(|m| m.id).collect();
        for (i, original) in archived.originals.into_iter().enumerate() {
            self.live.insert(pos + i, original);
        }
        Ok(ids)
    }

    /// Swap the summary of an archived range. Originals stay archived.
    pub fn recompress(
        &mut self,
        range_id: u64,
        new_summary: &str,
        approved: bool,
    ) -> Result<(), CompressError> {
        self.gate_permission(approved)?;
        if new_summary.len() > SUMMARY_BYTES_MAX {
            return Err(CompressError::SummaryTooLarge(new_summary.len()));
        }
        let summary_id = self
            .archive
            .get(&range_id)
            .ok_or(CompressError::UnknownRange(range_id))?
            .summary_id;
        let message = self
            .live
            .iter_mut()
            .find(|m| m.id == summary_id)
            .ok_or(CompressError::UnknownMessage(summary_id))?;
        message.content = new_summary.to_string();
        Ok(())
    }

    /// The mode a range was compressed with.
    pub fn range_mode(&self, range_id: u64) -> Option<CompressMode> {
        self.archive.get(&range_id).map(|r| r.mode)
    }

    /// Measured pressure snapshot.
    pub fn stats(&self) -> CompressStats {
        self.stats_for(None)
    }

    /// Measured pressure snapshot with a per-model min limit.
    pub fn stats_for(&self, model: Option<&str>) -> CompressStats {
        let live_bytes: usize = self.live.iter().map(|m| m.content.len()).sum();
        let archived_bytes: usize = self
            .archive
            .values()
            .flat_map(|r| r.originals.iter().map(|m| m.content.len()))
            .sum();
        let min = self.policy.min_limit_for(model).unwrap_or(usize::MAX);
        let max = self
            .policy
            .max_limit
            .resolve(self.policy.window_bytes)
            .unwrap_or(usize::MAX);
        CompressStats {
            live_bytes,
            archived_bytes,
            live_messages: self.live.len(),
            ranges: self.archive.len(),
            pressure: live_bytes as f64 / self.policy.window_bytes.max(1) as f64,
            over_min: live_bytes >= min,
            over_max: live_bytes >= max,
        }
    }

    /// True (once per cadence window) when measured pressure is at or
    /// above the min limit for `model` and the nudge cadence allows a
    /// nudge at `current_turn`. Records the nudge when it fires.
    pub fn poll_nudge(&mut self, current_turn: u32, model: Option<&str>) -> bool {
        if !self.stats_for(model).over_min {
            return false;
        }
        let due = match self.last_nudge_turn {
            None => true,
            Some(last) => current_turn.saturating_sub(last) >= self.policy.nudge_cadence_turns,
        };
        if due {
            self.last_nudge_turn = Some(current_turn);
        }
        due
    }
}
