//! Per-task JSON persistence with dispatch attribution.
//!
//! Since the HarnessWeaver instrumentation adoption (Owner ruling
//! 2026-12-12), a gauntlet run that is given a report directory
//! also persists one JSON record per executed task at
//! `<report-dir>/tasks/<task-id>.json`. Each record carries the
//! task report's own fields plus a `dispatch` object in the same
//! field shape as the lane-brief `dispatch:` record:
//! `executor_model`, `harness_profile`, `tool_surface`,
//! `turn_budget`.
//!
//! The dispatch values describe this harness process's own
//! execution attribution. They are read from the environment
//! (`GAUNTLET_EXECUTOR_MODEL`, `GAUNTLET_HARNESS_PROFILE`,
//! `GAUNTLET_TOOL_SURFACE`, `GAUNTLET_TURN_BUDGET`) because the
//! dispatcher — not the harness — knows them. A value the
//! environment does not supply is persisted as the literal
//! `undeclared`, never invented: an unattributed run stays
//! visible as unattributed. Persistence is additive: the stdout
//! stream and the `run-all` summary report are unchanged.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::{TaskOutcome, TaskReport};

/// The four dispatch field names of record, in shape order.
pub const DISPATCH_FIELDS: [&str; 4] = [
    "executor_model",
    "harness_profile",
    "tool_surface",
    "turn_budget",
];

/// Environment variable carrying the executor model name.
pub const ENV_EXECUTOR_MODEL: &str = "GAUNTLET_EXECUTOR_MODEL";

/// Environment variable carrying the harness profile name.
pub const ENV_HARNESS_PROFILE: &str = "GAUNTLET_HARNESS_PROFILE";

/// Environment variable carrying the tool surface name.
pub const ENV_TOOL_SURFACE: &str = "GAUNTLET_TOOL_SURFACE";

/// Environment variable carrying the turn budget (an unsigned
/// integer; anything else counts as unsupplied).
pub const ENV_TURN_BUDGET: &str = "GAUNTLET_TURN_BUDGET";

/// The literal persisted for a dispatch value the environment did
/// not supply.
pub const DISPATCH_UNDECLARED: &str = "undeclared";

/// One run's dispatch attribution, in the lane-brief field shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRecord {
    /// The model executing the run, by name.
    pub executor_model: String,
    /// The harness profile the run executes under.
    pub harness_profile: String,
    /// The tool surface in force for the run.
    pub tool_surface: String,
    /// The turn budget in force; `None` when the environment did
    /// not supply a parseable budget.
    pub turn_budget: Option<u64>,
}

impl DispatchRecord {
    /// Read the record from the process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Build the record from an arbitrary lookup (the test seam
    /// for [`DispatchRecord::from_env`]). Empty or whitespace-only
    /// values count as unsupplied.
    pub fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Self {
        let text = |key: &str| match lookup(key) {
            Some(v) if !v.trim().is_empty() => v,
            _ => DISPATCH_UNDECLARED.to_string(),
        };
        let turn_budget = lookup(ENV_TURN_BUDGET).and_then(|v| v.trim().parse::<u64>().ok());
        DispatchRecord {
            executor_model: text(ENV_EXECUTOR_MODEL),
            harness_profile: text(ENV_HARNESS_PROFILE),
            tool_surface: text(ENV_TOOL_SURFACE),
            turn_budget,
        }
    }

    /// The record as a JSON object carrying exactly the four
    /// fields of record.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert(
            "executor_model".to_string(),
            Value::from(self.executor_model.clone()),
        );
        m.insert(
            "harness_profile".to_string(),
            Value::from(self.harness_profile.clone()),
        );
        m.insert(
            "tool_surface".to_string(),
            Value::from(self.tool_surface.clone()),
        );
        m.insert(
            "turn_budget".to_string(),
            match self.turn_budget {
                Some(n) => Value::from(n),
                None => Value::Null,
            },
        );
        Value::Object(m)
    }
}

/// One task's persisted record: the report's own fields plus the
/// `dispatch` object.
pub fn task_record_json(report: &TaskReport, dispatch: &DispatchRecord) -> Value {
    let mut m = Map::new();
    m.insert("id".to_string(), Value::from(report.id));
    m.insert("name".to_string(), Value::from(report.name));
    m.insert("kind".to_string(), Value::from(report.kind.to_string()));
    m.insert(
        "outcome".to_string(),
        Value::from(match report.outcome {
            TaskOutcome::Pass { .. } => "pass",
            TaskOutcome::Fail { .. } => "fail",
        }),
    );
    m.insert("duration_ms".to_string(), Value::from(report.duration_ms));
    m.insert("dispatch".to_string(), dispatch.to_json());
    Value::Object(m)
}

/// Persist one task record at `<dir>/<task-id>.json`, creating
/// `dir` first when needed. Returns the path written.
///
/// The task id is validated before it becomes a file name:
/// registry ids are `task-NN` shaped, and an id carrying anything
/// but ASCII alphanumerics and `-` is refused, never sanitized.
pub fn persist_task_record(
    dir: &Path,
    report: &TaskReport,
    dispatch: &DispatchRecord,
) -> std::io::Result<PathBuf> {
    let id = report.id;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("gauntlet: task id '{id}' cannot name a record file"),
        ));
    }
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{id}.json"));
    let text = task_record_json(report, dispatch).to_string();
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TaskKind, TaskOutcome};

    fn sample_report() -> TaskReport {
        TaskReport {
            id: "task-01",
            name: "sample task",
            kind: TaskKind::Rust,
            outcome: TaskOutcome::Pass {
                evidence: vec!["mechanism shown".to_string()],
            },
            duration_ms: 42,
        }
    }

    fn sample_dispatch() -> DispatchRecord {
        DispatchRecord {
            executor_model: "model-x".to_string(),
            harness_profile: "profile-y".to_string(),
            tool_surface: "surface-z".to_string(),
            turn_budget: Some(150),
        }
    }

    #[test]
    fn dispatch_json_carries_exactly_the_four_fields() {
        let v = sample_dispatch().to_json();
        let obj = v.as_object().expect("dispatch record is an object");
        assert_eq!(obj.len(), DISPATCH_FIELDS.len());
        for field in DISPATCH_FIELDS {
            assert!(obj.contains_key(field), "missing field {field}");
        }
        assert_eq!(obj["executor_model"], Value::from("model-x"));
        assert_eq!(obj["harness_profile"], Value::from("profile-y"));
        assert_eq!(obj["tool_surface"], Value::from("surface-z"));
        assert_eq!(obj["turn_budget"], Value::from(150));
    }

    #[test]
    fn from_lookup_defaults_to_undeclared() {
        let d = DispatchRecord::from_lookup(|_| None);
        assert_eq!(d.executor_model, DISPATCH_UNDECLARED);
        assert_eq!(d.harness_profile, DISPATCH_UNDECLARED);
        assert_eq!(d.tool_surface, DISPATCH_UNDECLARED);
        assert_eq!(d.turn_budget, None);
        // An unsupplied budget persists as null, never as a guess.
        assert_eq!(d.to_json()["turn_budget"], Value::Null);
    }

    #[test]
    fn from_lookup_reads_supplied_values() {
        let d = DispatchRecord::from_lookup(|key| match key {
            ENV_EXECUTOR_MODEL => Some("  ".to_string()),
            ENV_HARNESS_PROFILE => Some("prof".to_string()),
            ENV_TURN_BUDGET => Some(" 200 ".to_string()),
            _ => None,
        });
        // Whitespace-only counts as unsupplied.
        assert_eq!(d.executor_model, DISPATCH_UNDECLARED);
        assert_eq!(d.harness_profile, "prof");
        assert_eq!(d.turn_budget, Some(200));
        // An unparseable budget counts as unsupplied.
        let d2 = DispatchRecord::from_lookup(|key| match key {
            ENV_TURN_BUDGET => Some("many".to_string()),
            _ => None,
        });
        assert_eq!(d2.turn_budget, None);
    }

    #[test]
    fn task_record_json_embeds_report_and_dispatch() {
        let v = task_record_json(&sample_report(), &sample_dispatch());
        assert_eq!(v["id"], Value::from("task-01"));
        assert_eq!(v["outcome"], Value::from("pass"));
        assert_eq!(v["duration_ms"], Value::from(42));
        let d = &v["dispatch"];
        for field in DISPATCH_FIELDS {
            assert!(d.get(field).is_some(), "record missing field {field}");
        }
    }

    #[test]
    fn persist_writes_a_parseable_record() {
        let dir = std::env::temp_dir().join(format!(
            "phlow-gauntlet-task-record-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = persist_task_record(&dir, &sample_report(), &sample_dispatch())
            .expect("persist must succeed");
        let text = std::fs::read_to_string(&path).expect("record file readable");
        let v: Value = serde_json::from_str(&text).expect("record parses as JSON");
        for field in DISPATCH_FIELDS {
            assert!(
                v["dispatch"].get(field).is_some(),
                "persisted record missing field {field}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_refuses_a_path_shaped_id() {
        let mut report = sample_report();
        report.id = "../escape";
        let dir = std::env::temp_dir().join("phlow-gauntlet-task-record-refusal");
        assert!(persist_task_record(&dir, &report, &sample_dispatch()).is_err());
    }
}
