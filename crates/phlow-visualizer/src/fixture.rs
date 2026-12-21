//! The shared trial fixture: a deterministic freeze of fleet lane
//! state, in phlow's native record shape.
//!
//! Format `phlow-visualizer-fixture/1`: the lane records are verbatim
//! `phlow_lanestatus::LaneStatus` documents as read from the status
//! store, sorted by lane id, plus freeze provenance. Both trial
//! options consume this exact format; the Option-2 freeze is taken
//! natively through `phlow_lanestatus::StatusStore::read_all`.

use phlow_lanestatus::store::LaneFile;
use phlow_lanestatus::{LaneStatus, StatusStore};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A frozen board: verbatim native lane records + provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fixture {
    /// Format tag: `phlow-visualizer-fixture/1`.
    pub format: String,
    /// Where the records were frozen from (the store directory).
    pub frozen_from: String,
    /// Freeze instant, unix epoch milliseconds.
    pub frozen_unix_ms: u64,
    /// The lane records, sorted by lane id for determinism.
    pub lanes: Vec<LaneStatus>,
    /// Store files that failed to parse at freeze time (the native
    /// store surfaces them as `LaneFile::Corrupt`; a frozen board
    /// must not silently drop them from the count).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub corrupt_records: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Fixture {
    /// Freeze the store at `store_dir` natively, in-process.
    pub fn freeze(store_dir: &Path, now_ms: u64) -> Result<Fixture, String> {
        let store = StatusStore::at(store_dir.to_path_buf());
        let mut lanes: Vec<LaneStatus> = Vec::new();
        let mut corrupt_records = 0usize;
        for file in store.read_all()? {
            match file {
                LaneFile::Parsed(status) => lanes.push((*status).clone()),
                LaneFile::Corrupt { .. } => corrupt_records += 1,
            }
        }
        lanes.sort_by(|a, b| a.lane_id.cmp(&b.lane_id));
        Ok(Fixture {
            format: "phlow-visualizer-fixture/1".to_owned(),
            frozen_from: store_dir.display().to_string(),
            frozen_unix_ms: now_ms,
            lanes,
            corrupt_records,
        })
    }

    /// Load a fixture written by [`Fixture::freeze`] (or by the
    /// Option-3 lane, in the same format).
    pub fn load(path: &Path) -> Result<Fixture, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let fixture: Fixture =
            serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
        if fixture.format != "phlow-visualizer-fixture/1" {
            return Err(format!("unsupported fixture format {:?}", fixture.format));
        }
        Ok(fixture)
    }

    /// Serialise deterministically (sorted lanes, stable field order
    /// from the record's own serde shape).
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("serialise fixture: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phlow_lanestatus::Phase;

    fn status(id: &str, phase: Phase) -> LaneStatus {
        LaneStatus::new(id, "test commission", phase, "test step", 1_000)
    }

    #[test]
    fn fixture_round_trips() {
        let fixture = Fixture {
            format: "phlow-visualizer-fixture/1".to_owned(),
            frozen_from: "test".to_owned(),
            frozen_unix_ms: 2_000,
            lanes: vec![
                status("lane-a", Phase::Running),
                status("lane-b", Phase::Done),
            ],
            corrupt_records: 0,
        };
        let json = fixture.to_json().expect("serialises");
        let back: Fixture = serde_json::from_str(&json).expect("parses");
        assert_eq!(fixture, back);
    }
}
