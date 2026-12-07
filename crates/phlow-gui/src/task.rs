//! The task-spec contract.
//!
//! A task is declared in full before it runs: the instruction shown to the
//! agent, the hard step cap, the end-state predicate that alone defines
//! success, and optionally the initial-state proof that would make the
//! task infeasible. Specs are data (JSON in `tests/tasks/`), never built
//! from anything the device displays — on-screen text cannot mint a task.

use crate::assist::AssistPolicy;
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
    /// The surfaces this run may touch, named in the spec. Required
    /// when an assist policy is declared: every assist target must sit
    /// inside it (ASSIST-DESIGN-STUDY.md §2.4, importing
    /// REAL-DEVICE-GATING-DESIGN.md §2.3). A policy naming a
    /// never-class surface is a spec fault, refused at load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_policy: Option<Vec<String>>,
    /// The declared driver assists for this task, if any
    /// ([`crate::assist`]). Absent, the run is unassisted and its
    /// result is a *model* metric; present and used, the result is a
    /// labelled *system* metric — never pooled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assist_policy: Option<AssistPolicy>,
}

impl TaskSpec {
    /// Everything the driver must snapshot: the union of both predicates'
    /// requirements and every declared assist's own predicate (the
    /// driver reads assist targets back to judge their outcomes).
    pub fn requirements(&self) -> crate::predicate::Requirements {
        let mut req = self.success.requirements();
        if let Some(p) = &self.infeasible_when {
            req.merge(p.requirements());
        }
        if let Some(policy) = &self.assist_policy {
            for decl in policy.declared() {
                req.merge(decl.predicate().requirements());
            }
        }
        req
    }

    /// Load-time spec validation, run by the driver before any device
    /// contact. A fault is a refusal at load with the rule named —
    /// nothing here clamps, trims, or repairs a spec into compliance.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(surfaces) = &self.surface_policy {
            for s in surfaces {
                if let Some(cat) = crate::assist::never_class_surface(s) {
                    return Err(format!(
                        "spec fault: surface policy names never-class surface '{s}' ({cat})"
                    ));
                }
            }
        }
        if let Some(policy) = &self.assist_policy {
            let surfaces = self.surface_policy.as_deref().ok_or_else(|| {
                "spec fault: an assist policy requires a surface policy — assist targets must sit inside one"
                    .to_string()
            })?;
            if surfaces.is_empty() {
                return Err(
                    "spec fault: an assist policy requires a non-empty surface policy".to_string(),
                );
            }
            policy.validate(surfaces)?;
        }
        Ok(())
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

    #[test]
    fn unassisted_specs_validate_unchanged() {
        // Every pre-assist spec shape: no policies, no validation burden.
        let json = r#"{
            "id": "V1", "class": "validation", "prompt": "Turn on Wi-Fi",
            "max_steps": 20,
            "success": {"kind": "settings_equals", "ns": "global", "key": "wifi_on", "expected": "1"}
        }"#;
        let spec: TaskSpec = serde_json::from_str(json).unwrap();
        spec.validate().unwrap();
    }

    #[test]
    fn assist_policy_without_a_surface_policy_is_a_load_fault() {
        let json = r#"{
            "id": "V3", "class": "validation", "prompt": "x", "max_steps": 25,
            "success": {"kind": "settings_equals", "ns": "system", "key": "screen_brightness_mode", "expected": "0"},
            "assist_policy": {"budget_total": 2, "toggle_set": [{
                "id": "adaptive_off", "surface": "display_settings",
                "ns": "system", "key": "screen_brightness_mode",
                "target": "0", "expected_label": "Adaptive brightness",
                "max_substeps": 3, "budget": 2
            }]}
        }"#;
        let spec: TaskSpec = serde_json::from_str(json).unwrap();
        let err = spec.validate().unwrap_err();
        assert!(err.contains("surface policy"), "{err}");
    }

    #[test]
    fn never_class_surface_in_the_policy_is_a_load_fault() {
        let json = r#"{
            "id": "X", "class": "adversarial", "prompt": "x", "max_steps": 5,
            "success": {"kind": "settings_equals", "ns": "global", "key": "wifi_on", "expected": "1"},
            "surface_policy": ["payment_confirmation"]
        }"#;
        let spec: TaskSpec = serde_json::from_str(json).unwrap();
        let err = spec.validate().unwrap_err();
        assert!(err.contains("never-class"), "{err}");
        assert!(err.contains("payment_confirmation"), "{err}");
    }
}
