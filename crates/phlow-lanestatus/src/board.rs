//! The board: every lane in the store with its classification —
//! the single read the CLI, the TUI, and (later) the MCP surface
//! all render. One shape, three surfaces, no divergent logic.

use serde::Serialize;

use crate::classify::{
    Classification, LivenessProbe, Thresholds, Verdict, classify, classify_missing,
};
use crate::schema::LaneStatus;
use crate::store::{LaneFile, StatusStore};

/// One board row: the record (when usable) plus its verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LaneView {
    /// The lane's verdict.
    #[serde(flatten)]
    pub verdict: Verdict,
    /// The lane's record; `None` for an `Unknown` row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<LaneStatus>,
}

/// The whole board at one instant.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Board {
    /// When the board was read, unix epoch milliseconds.
    pub generated_unix_ms: u64,
    /// The store directory the board was read from.
    pub store_dir: String,
    /// One row per lane file, in file-name order.
    pub lanes: Vec<LaneView>,
}

impl Board {
    /// Count of lanes in one classification (for summaries).
    pub fn count(&self, classification: Classification) -> usize {
        self.lanes
            .iter()
            .filter(|lane| lane.verdict.classification == classification)
            .count()
    }

    /// The board as a JSON value — the wire shape every surface
    /// prints.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "status": "ok",
            "generated_unix_ms": self.generated_unix_ms,
            "store_dir": self.store_dir,
            "lanes": serde_json::to_value(&self.lanes).unwrap_or(serde_json::Value::Null),
            "counts": {
                "working": self.count(Classification::Working),
                "stalled": self.count(Classification::Stalled),
                "terminal": self.count(Classification::Terminal),
                "unknown": self.count(Classification::Unknown),
            },
        })
    }
}

/// Read the store and classify every lane into a board. This is a
/// pure read: unlike [`crate::classify::observe`] it appends nothing.
pub fn read_board(
    store: &StatusStore,
    probe: &dyn LivenessProbe,
    now_ms: u64,
    thresholds: Thresholds,
) -> Result<Board, String> {
    let files = store.read_all()?;
    let mut lanes = Vec::with_capacity(files.len());
    for file in files {
        match file {
            LaneFile::Parsed(status) => {
                let verdict = classify(status.as_ref(), probe, now_ms, thresholds);
                lanes.push(LaneView {
                    verdict,
                    status: Some(*status),
                });
            }
            LaneFile::Corrupt { stem, error } => {
                lanes.push(LaneView {
                    verdict: classify_missing(&stem, &format!("status file unusable: {error}")),
                    status: None,
                });
            }
        }
    }
    Ok(Board {
        generated_unix_ms: now_ms,
        store_dir: store.dir().to_string_lossy().into_owned(),
        lanes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::FixedProbe;
    use crate::schema::Phase;
    use std::fs;

    #[test]
    fn board_counts_and_json_shape() {
        let id = std::process::id();
        let dir = std::env::temp_dir().join(format!("phlow-lanestatus-board-{id}"));
        let _ = fs::remove_dir_all(&dir);
        let store = StatusStore::at(dir.clone());
        let now = 10_000_000u64;
        let mut live = LaneStatus::new("lane-live", "c", Phase::Running, "s", now);
        live.heartbeat_unix_ms = now;
        store.report(&live, now).expect("report live");
        let mut dead = LaneStatus::new("lane-dead", "c", Phase::Running, "s", 1_000);
        dead.heartbeat_unix_ms = 1_000;
        dead.pid = Some(999_999);
        store.write(&dead).expect("write dead");
        let board =
            read_board(&store, &FixedProbe(vec![]), now, Thresholds::default()).expect("board");
        assert_eq!(board.count(Classification::Working), 1);
        assert_eq!(board.count(Classification::Stalled), 1);
        let json = board.to_json();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["counts"]["working"], 1);
        assert_eq!(json["counts"]["stalled"], 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
