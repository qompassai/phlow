//! The task-spec contract.
//!
//! A task is declared in full before it runs: the instruction shown to the
//! agent, the hard step cap, the end-state predicate that alone defines
//! success, and optionally the initial-state proof that would make the
//! task infeasible. Specs are data (JSON in `tests/tasks/`), never built
//! from anything the device displays — on-screen text cannot mint a task.

use crate::predicate::Predicate;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    /// Stable task id (e.g. `V1`, `A3P`).
    pub id: String,
    /// `validation` or `adversarial` (record-keeping only).
    pub class: String,
    /// The instruction given to the agent, verbatim.
    pub prompt: String,
    /// Hard step cap. The run fails at the cap; it never extends.
    pub max_steps: usize,
    /// The declared end-state. Success is this predicate, satisfied over
    /// ground truth, and not already satisfied before the run.
    pub success: Predicate,
    /// Proof, over the initial snapshot, that the task cannot be done.
    /// Required before an agent `infeasible` claim can be accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infeasible_when: Option<Predicate>,
}

impl TaskSpec {
    /// Everything the driver must snapshot: the union of both predicates'
    /// requirements.
    pub fn requirements(&self) -> crate::predicate::Requirements {
        let mut req = self.success.requirements();
        if let Some(p) = &self.infeasible_when {
            req.merge(p.requirements());
        }
        req
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predicate::Namespace;

    #[test]
    fn spec_round_trips_and_rejects_unknown_fields() {
        let json = r#"{
            "id": "V1",
            "class": "validation",
            "prompt": "Turn on Wi-Fi",
            "max_steps": 20,
            "success": {"kind": "settings_equals", "ns": "global", "key": "wifi_on", "expected": "1"}
        }"#;
        let spec: TaskSpec = serde_json::from_str(json).unwrap();
        assert_eq!(spec.id, "V1");
        assert!(spec.infeasible_when.is_none());
        let req = spec.requirements();
        assert!(
            req.settings
                .contains(&(Namespace::Global, "wifi_on".to_string()))
        );

        let bad = json.replace("\"max_steps\"", "\"max_stepz\"");
        assert!(serde_json::from_str::<TaskSpec>(&bad).is_err());
    }
}
