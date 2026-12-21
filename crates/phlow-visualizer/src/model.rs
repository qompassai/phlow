//! The visualizer's view of one agent, projected from phlow's native
//! lane-state record (`phlow_lanestatus::LaneStatus`).
//!
//! Fidelity note (measured, not asserted): phlow's native phase
//! vocabulary has SIX phases — queued, running, waiting, blocked,
//! done, failed. The shared trial spec's vocabulary has FOUR states —
//! working, waiting-for-input, blocked, done. The projection below is
//! therefore lossy in exactly three named places, and the native
//! phase is carried alongside so nothing the host knows is hidden:
//!
//! - `queued`  -> working (the activity label carries "queued");
//! - `waiting` -> waiting-for-input (native `waiting` is an external
//!   wait — broker queue, download, another lane — not necessarily a
//!   human input wait; the activity label carries the distinction);
//! - `failed`  -> done (the outcome kind carries "failed").

use phlow_lanestatus::{LaneStatus, Phase};
use serde::{Deserialize, Serialize};

/// The shared trial-spec state vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VizState {
    Working,
    WaitingForInput,
    Blocked,
    Done,
}

impl VizState {
    /// Project a native phase onto the spec vocabulary.
    pub fn project(phase: Phase) -> VizState {
        match phase {
            Phase::Queued | Phase::Running => VizState::Working,
            Phase::Waiting => VizState::WaitingForInput,
            Phase::Blocked => VizState::Blocked,
            Phase::Done | Phase::Failed => VizState::Done,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VizState::Working => "working",
            VizState::WaitingForInput => "waiting-for-input",
            VizState::Blocked => "blocked",
            VizState::Done => "done",
        }
    }
}

/// One agent as the visualizer shows it: the spec projection plus the
/// native fields the projection would otherwise drop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentView {
    /// Lane / agent identifier.
    pub agent_id: String,
    /// Task label (the lane's commission, one line).
    pub task_label: String,
    /// Native phase, verbatim (`queued|running|waiting|blocked|done|failed`).
    pub native_phase: String,
    /// Spec state, projected from the native phase.
    pub state: VizState,
    /// Per-agent activity label (the lane's current step, own words).
    pub activity: String,
    /// Broker state in the broker's own words, when the lane has one.
    pub broker_state: Option<String>,
    /// Progress counters (items done, items total), when reported.
    pub items: Option<(u64, Option<u64>)>,
    /// Terminal outcome kind (`completed|failed`), when terminal.
    pub outcome_kind: Option<String>,
    /// Milliseconds since the lane's last heartbeat at freeze time.
    pub heartbeat_age_ms: Option<u64>,
}

impl AgentView {
    /// Project a native lane record. `now_ms` is the freeze instant,
    /// used only for the heartbeat-age field.
    pub fn from_status(status: &LaneStatus, now_ms: u64) -> AgentView {
        AgentView {
            agent_id: status.lane_id.clone(),
            task_label: status.commission.clone(),
            native_phase: status.phase.as_str().to_owned(),
            state: VizState::project(status.phase),
            activity: status.step.clone(),
            broker_state: status.progress.broker_state.clone(),
            items: status
                .progress
                .items_done
                .map(|done| (done, status.progress.items_total)),
            outcome_kind: status.outcome.as_ref().map(|o| o.kind.clone()),
            heartbeat_age_ms: Some(now_ms.saturating_sub(status.heartbeat_unix_ms)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_is_total_over_native_phases() {
        // Every native phase projects; the three lossy folds are the
        // ones named in the module doc.
        assert_eq!(VizState::project(Phase::Queued), VizState::Working);
        assert_eq!(VizState::project(Phase::Running), VizState::Working);
        assert_eq!(VizState::project(Phase::Waiting), VizState::WaitingForInput);
        assert_eq!(VizState::project(Phase::Blocked), VizState::Blocked);
        assert_eq!(VizState::project(Phase::Done), VizState::Done);
        assert_eq!(VizState::project(Phase::Failed), VizState::Done);
    }
}
