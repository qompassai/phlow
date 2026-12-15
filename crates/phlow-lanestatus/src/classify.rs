//! The classifier (watchdog v2) — OBSERVE MODE ONLY.
//!
//! Plain words: the old watchdog had exactly one signal, "this lane
//! has been quiet for 30 minutes", which cannot tell a lane inside a
//! 90-minute brokered build from a dead lane. This classifier reads
//! the status store instead and sorts every lane into:
//!
//! - `Working` — a fresh heartbeat, a live pid, or progress that
//!   moved recently: at least one positive liveness signal.
//! - `Stalled` — none of the three: heartbeat stale, pid dead or
//!   absent, progress still. This is the only verdict that would ever
//!   justify a poke — and in observe mode it still takes no action.
//! - `Terminal` — the lane reported `done`/`failed`; not a liveness
//!   question any more.
//! - `Unknown` — no usable record: the lane has no status file (the
//!   legacy case, from before the status contract) or its file is
//!   corrupt. Unknown is a statement about our evidence, not the lane.
//!
//! Every verdict carries its evidence (the actual ages, pid, and
//! counter values it was computed from), and [`observe`] appends one
//! JSON line per lane to the observation log in the store directory.
//! Per the estate's observe-mode rule (D-718), the classifier LOGS
//! and takes NO action: it sends no pings, steers nothing, and kills
//! nothing. Promotion to live mode is the Owner's later call, on this
//! log's evidence.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use serde::Serialize;

use crate::schema::LaneStatus;
use crate::store::{LaneFile, StatusStore};

/// Default fresh-heartbeat window: a heartbeat younger than this is
/// positive proof of life on its own.
pub const HEARTBEAT_FRESH_MS: u64 = 120_000;

/// Default progress window: progress counters that moved within
/// this window count as alive even when the heartbeat is stale (a
/// lane whose driver beats rarely but whose bytes keep moving).
pub const PROGRESS_FRESH_MS: u64 = 900_000;

/// The observation log's file name inside the store directory.
pub const OBSERVATION_LOG_NAME: &str = "classifier-observations.jsonl";

/// The observation log rotates (one generation, `.1`) past this size,
/// so observe mode can run forever without filling the disk it watches.
pub const OBSERVATION_LOG_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Classification thresholds, named so an operator can tune them in
/// one place when the observe-mode evidence justifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// Heartbeat age at or below this is fresh.
    pub heartbeat_fresh_ms: u64,
    /// Progress age at or below this counts as moving.
    pub progress_fresh_ms: u64,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds {
            heartbeat_fresh_ms: HEARTBEAT_FRESH_MS,
            progress_fresh_ms: PROGRESS_FRESH_MS,
        }
    }
}

/// How a lane sorts. See the module docs for what each verdict means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Classification {
    /// At least one positive liveness signal.
    Working,
    /// No liveness signal at all.
    Stalled,
    /// The lane reported a terminal phase.
    Terminal,
    /// No usable record to judge from.
    Unknown,
}

impl Classification {
    /// The wire/display name.
    pub fn as_str(self) -> &'static str {
        match self {
            Classification::Working => "working",
            Classification::Stalled => "stalled",
            Classification::Terminal => "terminal",
            Classification::Unknown => "unknown",
        }
    }
}

/// One lane's verdict with the evidence it was computed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verdict {
    /// The lane judged (the file stem for corrupt records).
    pub lane_id: String,
    /// The classification.
    pub classification: Classification,
    /// Heartbeat age in milliseconds at judgment time; `None` when
    /// there is no usable record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_age_ms: Option<u64>,
    /// Human-readable evidence lines, in the order the signals were
    /// checked. These are what a reader audits the verdict against.
    pub evidence: Vec<String>,
}

/// A process-liveness probe. Abstracted so tests inject verdicts and
/// the production probe stays a single, auditable mechanism.
pub trait LivenessProbe {
    /// Whether `pid` currently names a live process.
    fn alive(&self, pid: u32) -> bool;
}

/// The production probe: `/proc/<pid>` exists. Linux-only by
/// construction — primo and hatch are the estate's hosts — and
/// honest about it: on a host without `/proc` every probe answers
/// `false`, and the evidence line names the mechanism so a reader
/// can discount it.
pub struct ProcProbe;

impl LivenessProbe for ProcProbe {
    fn alive(&self, pid: u32) -> bool {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

/// A probe that answers from a fixed set of live pids. For tests and
/// for synthetic fixtures (the live proof plants one lane on a real
/// sleeper pid and one on a dead pid).
pub struct FixedProbe(pub Vec<u32>);

impl LivenessProbe for FixedProbe {
    fn alive(&self, pid: u32) -> bool {
        self.0.contains(&pid)
    }
}

/// Classify one parsed record. Pure: all inputs are parameters, so
/// the verdict is reproducible from the record plus the clock.
pub fn classify(
    status: &LaneStatus,
    probe: &dyn LivenessProbe,
    now_ms: u64,
    thresholds: Thresholds,
) -> Verdict {
    let lane_id = status.lane_id.clone();
    if status.phase.is_terminal() {
        let summary = status
            .outcome
            .as_ref()
            .map(|outcome| outcome.summary.clone())
            .unwrap_or_default();
        return Verdict {
            lane_id,
            classification: Classification::Terminal,
            heartbeat_age_ms: Some(now_ms.saturating_sub(status.heartbeat_unix_ms)),
            evidence: vec![format!(
                "phase {} (terminal), outcome: {summary}",
                status.phase.as_str()
            )],
        };
    }
    let heartbeat_age = now_ms.saturating_sub(status.heartbeat_unix_ms);
    let mut evidence = vec![format!(
        "heartbeat age {heartbeat_age} ms (fresh window {} ms)",
        thresholds.heartbeat_fresh_ms
    )];
    if heartbeat_age <= thresholds.heartbeat_fresh_ms {
        evidence.push("heartbeat is fresh".to_string());
        return Verdict {
            lane_id,
            classification: Classification::Working,
            heartbeat_age_ms: Some(heartbeat_age),
            evidence,
        };
    }
    if let Some(pid) = status.pid {
        let alive = probe.alive(pid);
        evidence.push(format!(
            "pid {pid} {} per /proc probe",
            if alive { "is alive" } else { "is not alive" }
        ));
        if alive {
            return Verdict {
                lane_id,
                classification: Classification::Working,
                heartbeat_age_ms: Some(heartbeat_age),
                evidence,
            };
        }
    } else {
        evidence.push("no pid recorded".to_string());
    }
    if let Some(progress_ms) = status.last_progress_unix_ms {
        let progress_age = now_ms.saturating_sub(progress_ms);
        evidence.push(format!(
            "progress last moved {progress_age} ms ago (bytes_done {:?}, items_done {:?}; window {} ms)",
            status.progress.bytes_done, status.progress.items_done, thresholds.progress_fresh_ms
        ));
        if progress_age <= thresholds.progress_fresh_ms {
            return Verdict {
                lane_id,
                classification: Classification::Working,
                heartbeat_age_ms: Some(heartbeat_age),
                evidence,
            };
        }
    } else {
        evidence.push("progress counters never moved".to_string());
    }
    evidence.push("no liveness signal held".to_string());
    Verdict {
        lane_id,
        classification: Classification::Stalled,
        heartbeat_age_ms: Some(heartbeat_age),
        evidence,
    }
}

/// Classify a lane with no usable record.
pub fn classify_missing(lane_id: &str, reason: &str) -> Verdict {
    Verdict {
        lane_id: lane_id.to_string(),
        classification: Classification::Unknown,
        heartbeat_age_ms: None,
        evidence: vec![reason.to_string()],
    }
}

/// Classify every lane file in the store.
pub fn classify_all(
    files: &[LaneFile],
    probe: &dyn LivenessProbe,
    now_ms: u64,
    thresholds: Thresholds,
) -> Vec<Verdict> {
    files
        .iter()
        .map(|file| match file {
            LaneFile::Parsed(status) => classify(status.as_ref(), probe, now_ms, thresholds),
            LaneFile::Corrupt { stem, error } => {
                classify_missing(stem, &format!("status file unusable: {error}"))
            }
        })
        .collect()
}

/// One observe-mode pass: read the store, classify every lane, and
/// append the verdicts to the observation log. Returns the verdicts
/// so the caller (the CLI) can also print them. This is the whole of
/// the classifier's effect on the world: one log append.
pub fn observe(
    store: &StatusStore,
    probe: &dyn LivenessProbe,
    now_ms: u64,
    thresholds: Thresholds,
) -> Result<Vec<Verdict>, String> {
    let files = store.read_all()?;
    let verdicts = classify_all(&files, probe, now_ms, thresholds);
    append_observations(store, &verdicts, now_ms)?;
    Ok(verdicts)
}

/// Append one JSON line per verdict to the observation log, rotating
/// once past the size cap. Each line is self-contained: the time,
/// the store directory, and the verdict with its evidence.
fn append_observations(
    store: &StatusStore,
    verdicts: &[Verdict],
    now_ms: u64,
) -> Result<(), String> {
    if verdicts.is_empty() {
        return Ok(());
    }
    store.ensure_dir()?;
    let path = store.dir().join(OBSERVATION_LOG_NAME);
    rotate_if_needed(&path)?;
    let mut text = String::new();
    for verdict in verdicts {
        let line = serde_json::json!({
            "observed_unix_ms": now_ms,
            "store": store.dir().to_string_lossy(),
            "verdict": verdict,
        });
        text.push_str(
            &serde_json::to_string(&line).map_err(|error| format!("serialize verdict: {error}"))?,
        );
        text.push('\n');
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("open {}: {error}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("append {}: {error}", path.display()))?;
    Ok(())
}

/// Rotate the observation log to `<name>.1` when it is at or over
/// the cap. One generation only: observe mode is evidence for a
/// promotion decision, not an archive.
fn rotate_if_needed(path: &PathBuf) -> Result<(), String> {
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("stat {}: {error}", path.display())),
    };
    if size >= OBSERVATION_LOG_MAX_BYTES {
        let rotated = path.with_extension("jsonl.1");
        fs::rename(path, &rotated)
            .map_err(|error| format!("rotate {}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Outcome, Phase};
    use crate::store::StatusStore;

    const NOW: u64 = 100_000_000;

    fn lane(heartbeat_ms: u64) -> LaneStatus {
        let mut status = LaneStatus::new("lane-a", "commission", Phase::Running, "step", 1_000);
        status.heartbeat_unix_ms = heartbeat_ms;
        status
    }

    #[test]
    fn fresh_heartbeat_is_working() {
        let verdict = classify(
            &lane(NOW - 1_000),
            &FixedProbe(vec![]),
            NOW,
            Thresholds::default(),
        );
        assert_eq!(verdict.classification, Classification::Working);
    }

    #[test]
    fn stale_heartbeat_live_pid_is_working() {
        let mut status = lane(NOW - 3_600_000);
        status.pid = Some(777);
        let verdict = classify(&status, &FixedProbe(vec![777]), NOW, Thresholds::default());
        assert_eq!(verdict.classification, Classification::Working);
        assert!(verdict.evidence.iter().any(|line| line.contains("777")));
    }

    #[test]
    fn stale_heartbeat_dead_pid_still_progress_is_stalled() {
        let mut status = lane(NOW - 3_600_000);
        status.pid = Some(777);
        let verdict = classify(&status, &FixedProbe(vec![]), NOW, Thresholds::default());
        assert_eq!(verdict.classification, Classification::Stalled);
    }

    #[test]
    fn stale_heartbeat_but_recent_progress_is_working() {
        let mut status = lane(NOW - 3_600_000);
        status.pid = Some(777);
        status.progress.bytes_done = Some(500);
        status.last_progress_unix_ms = Some(NOW - 60_000);
        let verdict = classify(&status, &FixedProbe(vec![]), NOW, Thresholds::default());
        assert_eq!(
            verdict.classification,
            Classification::Working,
            "moving progress rescues a stale heartbeat: {:?}",
            verdict.evidence
        );
    }

    #[test]
    fn terminal_is_terminal_even_when_stale() {
        let mut status = lane(NOW - 86_400_000);
        status.phase = Phase::Done;
        status.outcome = Some(Outcome {
            kind: "completed".to_string(),
            summary: "done".to_string(),
        });
        let verdict = classify(&status, &FixedProbe(vec![]), NOW, Thresholds::default());
        assert_eq!(verdict.classification, Classification::Terminal);
    }

    #[test]
    fn missing_and_corrupt_are_unknown() {
        let missing = classify_missing("ghost", "no status file");
        assert_eq!(missing.classification, Classification::Unknown);
        let files = vec![LaneFile::Corrupt {
            stem: "lane-b".to_string(),
            error: "parse: boom".to_string(),
        }];
        let verdicts = classify_all(&files, &FixedProbe(vec![]), NOW, Thresholds::default());
        assert_eq!(verdicts[0].classification, Classification::Unknown);
        assert_eq!(verdicts[0].lane_id, "lane-b");
    }

    #[test]
    fn observe_writes_a_log_line_per_lane() {
        let id = std::process::id();
        let dir = std::env::temp_dir().join(format!("phlow-lanestatus-observe-{id}"));
        let _ = fs::remove_dir_all(&dir);
        let store = StatusStore::at(dir.clone());
        store.report(&lane(NOW), NOW).expect("report");
        let verdicts =
            observe(&store, &FixedProbe(vec![]), NOW, Thresholds::default()).expect("observe");
        assert_eq!(verdicts.len(), 1);
        let log = fs::read_to_string(dir.join(OBSERVATION_LOG_NAME)).expect("log exists");
        assert_eq!(log.lines().count(), 1);
        assert!(
            log.contains("\"working\""),
            "log line carries the verdict: {log}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
