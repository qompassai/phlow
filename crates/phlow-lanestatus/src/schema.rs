//! The lane status record: one bounded JSON document per lane.
//!
//! Plain words: a lane is a unit of commissioned work (a Pax lane, a
//! Claude or Dot job, a primo driver script). While it runs it reports
//! what it is doing into the status store; readers (the CLI board, the
//! TUI `/lanes` command, the observe-mode classifier) never have to
//! guess from process tables or chat silence whether the lane is alive.
//!
//! The record is deliberately small and self-describing: who the lane
//! is, what commission it serves, what phase it is in, the current step
//! in the lane's own words, the pid doing the work, when it started,
//! when it last proved liveness (heartbeat), when its progress counters
//! last moved, the counters themselves (bytes for transfers, broker
//! job state for heavy jobs), and — once terminal — the outcome.
//!
//! Every text field is length-capped and validated on both write and
//! read: a status file is external data (any lane driver may write
//! one), so a malformed or hostile record is rejected, never trusted.

use serde::{Deserialize, Serialize};

use crate::{
    BROKER_STATE_MAX_BYTES, COMMISSION_MAX_BYTES, LANE_ID_MAX_BYTES, PHASE_MAX_BYTES,
    STEP_MAX_BYTES, SUMMARY_MAX_BYTES,
};

/// The schema version this crate writes. Readers refuse records from a
/// newer schema rather than misreading fields they do not know.
pub const SCHEMA_VERSION: u32 = 1;

/// What a lane is doing, coarsely. Terminal phases are `Done` and
/// `Failed`; every other phase is non-terminal and subject to
/// heartbeat classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Commissioned, not yet started (e.g. waiting for a broker slot).
    Queued,
    /// Actively working.
    Running,
    /// Blocked on an external wait the lane cannot shorten (a broker
    /// queue, a download, another lane).
    Waiting,
    /// Blocked on a decision or a failure the lane cannot cure itself.
    Blocked,
    /// Finished; `outcome` carries the result.
    Done,
    /// Failed; `outcome` carries the result.
    Failed,
}

impl Phase {
    /// Whether the lane will report again on its own. Terminal lanes
    /// are classified `Terminal`, never `Stalled`.
    pub fn is_terminal(self) -> bool {
        matches!(self, Phase::Done | Phase::Failed)
    }

    /// The wire name (the serde lowercase form), for CLI parsing and
    /// human output.
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Running => "running",
            Phase::Waiting => "waiting",
            Phase::Blocked => "blocked",
            Phase::Done => "done",
            Phase::Failed => "failed",
        }
    }

    /// Parse a wire name; `None` for anything else. Bounded: the input
    /// is compared against six literals, never stored unvalidated.
    pub fn parse(raw: &str) -> Option<Phase> {
        if raw.len() > PHASE_MAX_BYTES {
            return None;
        }
        match raw {
            "queued" => Some(Phase::Queued),
            "running" => Some(Phase::Running),
            "waiting" => Some(Phase::Waiting),
            "blocked" => Some(Phase::Blocked),
            "done" => Some(Phase::Done),
            "failed" => Some(Phase::Failed),
            _ => None,
        }
    }
}

/// Progress counters. Every field is optional: a lane reports the
/// counters its work has (a transfer has bytes, a brokered build has a
/// broker job, a census has items). `None` means "not applicable or
/// not yet known", never zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Bytes completed (transfers, downloads, folds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    /// Bytes expected in total, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    /// Discrete items completed (files, titles, tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_done: Option<u64>,
    /// Discrete items expected in total, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_total: Option<u64>,
    /// Heavy-broker job id, when the lane's work runs under the broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_job_id: Option<String>,
    /// Broker state in the broker's own words (e.g. `waiting`,
    /// `admitted`, `running`), copied from the broker's state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_state: Option<String>,
}

impl Progress {
    /// The movement counters as a comparable tuple: two snapshots of
    /// the same lane show progress iff the second tuple is strictly
    /// greater in at least one counter and no counter went backwards
    /// is *not* required — a restarted transfer legitimately resets.
    /// Movement means "any counter differs upward from the previous
    /// recorded value", judged by the store at write time.
    fn counters(&self) -> (Option<u64>, Option<u64>) {
        (self.bytes_done, self.items_done)
    }

    /// Whether `self` shows forward movement over `previous`.
    pub fn moved_over(&self, previous: &Progress) -> bool {
        let (bytes, items) = self.counters();
        let (prev_bytes, prev_items) = previous.counters();
        let bytes_moved = match (bytes, prev_bytes) {
            (Some(now), Some(before)) => now > before,
            (Some(_), None) => true,
            _ => false,
        };
        let items_moved = match (items, prev_items) {
            (Some(now), Some(before)) => now > before,
            (Some(_), None) => true,
            _ => false,
        };
        bytes_moved || items_moved
    }
}

/// The terminal result of a lane. Present exactly when the phase is
/// terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// `completed` or `failed`, matching the terminal phase.
    pub kind: String,
    /// One line of outcome in the lane's own words (gate numbers,
    /// artefact path, failure reason).
    pub summary: String,
}

/// One lane's status record — the whole content of one store file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStatus {
    /// Schema version; see [`SCHEMA_VERSION`].
    pub schema: u32,
    /// Lane identifier; also the store file's stem. Validated by
    /// [`validate_lane_id`].
    pub lane_id: String,
    /// The commission / brief the lane serves, in one line.
    pub commission: String,
    /// Current phase.
    pub phase: Phase,
    /// Current step in the lane's own words, in one line.
    pub step: String,
    /// Pid of the process doing the work, when the lane has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// When the lane first reported, unix epoch milliseconds.
    pub started_unix_ms: u64,
    /// When the lane last reported or beat, unix epoch milliseconds.
    /// This is the liveness signal the classifier reads first.
    pub heartbeat_unix_ms: u64,
    /// When the progress counters last moved, unix epoch
    /// milliseconds; `None` until they first move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress_unix_ms: Option<u64>,
    /// Progress counters and broker state.
    #[serde(default)]
    pub progress: Progress,
    /// Terminal outcome; present iff the phase is terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}

impl LaneStatus {
    /// A fresh non-terminal record, stamped at `now_ms`. Text fields
    /// are validated by [`LaneStatus::validate`] before any write.
    pub fn new(
        lane_id: &str,
        commission: &str,
        phase: Phase,
        step: &str,
        now_ms: u64,
    ) -> LaneStatus {
        LaneStatus {
            schema: SCHEMA_VERSION,
            lane_id: lane_id.to_string(),
            commission: commission.to_string(),
            phase,
            step: step.to_string(),
            pid: None,
            started_unix_ms: now_ms,
            heartbeat_unix_ms: now_ms,
            last_progress_unix_ms: None,
            progress: Progress::default(),
            outcome: None,
        }
    }

    /// Validate every field against the schema bounds. Called on
    /// write (a bad report is refused) and on read (a bad file is
    /// classified `Unknown`, never trusted).
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA_VERSION {
            return Err(format!(
                "schema {} is not supported (this build reads {SCHEMA_VERSION})",
                self.schema
            ));
        }
        validate_lane_id(&self.lane_id)?;
        check_text("commission", &self.commission, COMMISSION_MAX_BYTES)?;
        check_text("step", &self.step, STEP_MAX_BYTES)?;
        if let Some(state) = &self.progress.broker_state {
            check_text("broker_state", state, BROKER_STATE_MAX_BYTES)?;
        }
        if let Some(job) = &self.progress.broker_job_id {
            check_text("broker_job_id", job, LANE_ID_MAX_BYTES)?;
        }
        match (&self.outcome, self.phase.is_terminal()) {
            (Some(outcome), true) => {
                check_text("outcome.summary", &outcome.summary, SUMMARY_MAX_BYTES)?;
                if outcome.kind != "completed" && outcome.kind != "failed" {
                    return Err(format!(
                        "outcome.kind {:?} is not completed|failed",
                        outcome.kind
                    ));
                }
            }
            (Some(_), false) => {
                return Err("outcome present on a non-terminal phase".to_string());
            }
            (None, true) => {
                return Err("terminal phase without an outcome".to_string());
            }
            (None, false) => {}
        }
        Ok(())
    }
}

/// Validate a lane id: 1..=128 bytes of `[A-Za-z0-9._-]`, never
/// starting with `.` and never containing `..`. The id becomes a file
/// name inside the store directory, so this is the containment gate:
/// no separators, no parent references, no hidden files.
pub fn validate_lane_id(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > LANE_ID_MAX_BYTES {
        return Err(format!(
            "lane id must be 1..={LANE_ID_MAX_BYTES} bytes, got {}",
            raw.len()
        ));
    }
    if raw.starts_with('.') || raw.contains("..") {
        return Err(format!(
            "lane id {raw:?} must not start with '.' or contain '..'"
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "lane id {raw:?} contains bytes outside [A-Za-z0-9._-]"
        ));
    }
    Ok(())
}

/// Shared text-field bound: non-empty is *not* required (a lane may
/// legitimately have an empty step at birth), but length and control
/// bytes are. Newlines are refused: a status record is one line per
/// field, and a smuggled newline would corrupt the board's table.
fn check_text(field: &str, value: &str, max_bytes: usize) -> Result<(), String> {
    if value.len() > max_bytes {
        return Err(format!(
            "{field} is {} bytes, over the {max_bytes}-byte cap",
            value.len()
        ));
    }
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("{field} contains control bytes"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> LaneStatus {
        let mut status = LaneStatus::new(
            "lane-a",
            "test commission",
            Phase::Running,
            "working",
            1_000,
        );
        status.pid = Some(4242);
        status
    }

    #[test]
    fn sample_validates_and_round_trips() {
        let status = sample();
        status.validate().expect("sample must validate");
        let json = serde_json::to_string(&status).expect("serialize");
        let back: LaneStatus = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, status);
    }

    #[test]
    fn lane_id_rules() {
        assert!(validate_lane_id("phlow-lane-status-20261214").is_ok());
        assert!(validate_lane_id("a.b_c-D9").is_ok());
        assert!(validate_lane_id("").is_err());
        assert!(validate_lane_id("../escape").is_err());
        assert!(validate_lane_id("a/b").is_err());
        assert!(validate_lane_id(".hidden").is_err());
        assert!(validate_lane_id("a..b").is_err());
        assert!(validate_lane_id(&"x".repeat(LANE_ID_MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn terminal_phase_requires_outcome() {
        let mut status = sample();
        status.phase = Phase::Done;
        assert!(status.validate().is_err());
        status.outcome = Some(Outcome {
            kind: "completed".to_string(),
            summary: "gates green".to_string(),
        });
        assert!(status.validate().is_ok());
        let mut bad = status.clone();
        bad.phase = Phase::Running;
        assert!(
            bad.validate().is_err(),
            "outcome on a live phase is invalid"
        );
    }

    #[test]
    fn progress_movement() {
        let mut before = Progress::default();
        assert!(!before.moved_over(&Progress::default()));
        before.bytes_done = Some(10);
        let mut after = before.clone();
        assert!(!after.moved_over(&before), "same counters did not move");
        after.bytes_done = Some(11);
        assert!(after.moved_over(&before));
        let items = Progress {
            items_done: Some(1),
            ..Progress::default()
        };
        assert!(
            items.moved_over(&Progress::default()),
            "first counter is movement"
        );
    }

    #[test]
    fn oversized_fields_refused() {
        let mut status = sample();
        status.step = "x".repeat(STEP_MAX_BYTES + 1);
        assert!(status.validate().is_err());
        let mut status = sample();
        status.step = "two\nlines".to_string();
        assert!(status.validate().is_err(), "control bytes refused");
    }
}
