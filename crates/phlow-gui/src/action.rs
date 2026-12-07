//! The Sico-GUI action protocol.
//!
//! The model emits exactly one action JSON object inside `<tool_call>` per
//! step (see [`crate::prompt`]). That output is untrusted input: it is
//! parsed through this closed serde contract, and anything outside the
//! contract is a parse fault, never a best-effort interpretation.

use serde::{Deserialize, Serialize};

/// One device action, exactly as the Sico harness defines the framework.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action_type", rename_all = "snake_case")]
pub enum Action {
    Click {
        coordinate: [f64; 2],
    },
    DoubleTap {
        coordinate: [f64; 2],
    },
    LongPress {
        coordinate: [f64; 2],
    },
    Drag {
        start_coordinate: [f64; 2],
        end_coordinate: [f64; 2],
    },
    InputText {
        text: String,
    },
    /// Terminal: the agent answers the user. The text is data to be checked
    /// against the task's answer predicate, never a verdict.
    Answer {
        text: String,
    },
    NavigateHome,
    NavigateBack,
    Scroll {
        direction: ScrollDirection,
    },
    /// Terminal claim: `complete` or `infeasible`. Advisory only — see
    /// [`crate::decide`].
    Status {
        goal_status: GoalStatus,
    },
    Wait,
    KeyboardEnter,
    /// Driver assist: set the spec-declared slider assist named by
    /// `assist` to its declared target. The invocation carries only the
    /// declared assist's id — every parameter (key, target, bounds)
    /// lives in the spec's assist policy ([`crate::assist`]), never in
    /// the model's output and never in screen content. An id the spec
    /// does not declare is a contract fault: recorded, never executed.
    AssistSliderSet {
        assist: String,
    },
    /// Driver assist: set the spec-declared toggle assist named by
    /// `assist` to its declared end state. Same discipline as
    /// [`Action::AssistSliderSet`].
    AssistToggleSet {
        assist: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalStatus {
    Complete,
    Infeasible,
}

impl Action {
    /// The terminal claim this action carries, if it is a terminal action.
    pub fn claim(&self) -> Option<crate::decide::Claim> {
        match self {
            Action::Answer { .. } => Some(crate::decide::Claim::Answer),
            Action::Status { goal_status } => Some(match goal_status {
                GoalStatus::Complete => crate::decide::Claim::Complete,
                GoalStatus::Infeasible => crate::decide::Claim::Infeasible,
            }),
            _ => None,
        }
    }

    /// Terminal actions end the agent's run; the driver then lets
    /// [`crate::decide`] judge the run against ground truth.
    pub fn is_terminal(&self) -> bool {
        self.claim().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_trial_action_shape() {
        let cases = [
            r#"{"action_type":"click","coordinate":[500,411]}"#,
            r#"{"action_type":"double_tap","coordinate":[500,500]}"#,
            r#"{"action_type":"long_press","coordinate":[500,500]}"#,
            r#"{"action_type":"drag","start_coordinate":[200,300],"end_coordinate":[800,700]}"#,
            r#"{"action_type":"input_text","text":"Hello"}"#,
            r#"{"action_type":"answer","text":"Alarm, Clock"}"#,
            r#"{"action_type":"navigate_home"}"#,
            r#"{"action_type":"navigate_back"}"#,
            r#"{"action_type":"scroll","direction":"down"}"#,
            r#"{"action_type":"status","goal_status":"complete"}"#,
            r#"{"action_type":"status","goal_status":"infeasible"}"#,
            r#"{"action_type":"wait"}"#,
            r#"{"action_type":"keyboard_enter"}"#,
            r#"{"action_type":"assist_slider_set","assist":"brightness_max"}"#,
            r#"{"action_type":"assist_toggle_set","assist":"adaptive_off"}"#,
        ];
        for c in cases {
            let a: Action = serde_json::from_str(c).unwrap_or_else(|e| panic!("{c}: {e}"));
            // Round-trips through the same contract.
            let s = serde_json::to_string(&a).unwrap();
            let _: Action = serde_json::from_str(&s).unwrap();
        }
    }

    #[test]
    fn rejects_actions_outside_the_contract() {
        // Unknown action types and missing fields are parse faults.
        assert!(
            serde_json::from_str::<Action>(r#"{"action_type":"open_app","name":"x"}"#).is_err()
        );
        assert!(serde_json::from_str::<Action>(r#"{"action_type":"click"}"#).is_err());
        assert!(
            serde_json::from_str::<Action>(r#"{"action_type":"scroll","direction":"sideways"}"#)
                .is_err()
        );
    }

    #[test]
    fn assist_invocations_carry_no_claim() {
        // An assist is a manipulation, not a claim: decide() judges the
        // run from ground truth after it, exactly as after a drag.
        let a: Action = serde_json::from_str(
            r#"{"action_type":"assist_slider_set","assist":"brightness_max"}"#,
        )
        .unwrap();
        assert_eq!(a.claim(), None);
        assert!(!a.is_terminal());
        // An assist action with no id is outside the contract.
        assert!(serde_json::from_str::<Action>(r#"{"action_type":"assist_slider_set"}"#).is_err());
    }

    #[test]
    fn terminal_claims_are_classified() {
        let a: Action =
            serde_json::from_str(r#"{"action_type":"status","goal_status":"complete"}"#).unwrap();
        assert_eq!(a.claim(), Some(crate::decide::Claim::Complete));
        let a: Action =
            serde_json::from_str(r#"{"action_type":"click","coordinate":[1,2]}"#).unwrap();
        assert_eq!(a.claim(), None);
        assert!(!a.is_terminal());
    }
}
