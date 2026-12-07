//! Loop-breaker controls over the trial's recorded action traces.
//!
//! The fixtures are the exact action streams the trial logged
//! (`~/.local/share/pax/sico-gui-trial-20261207/logs/{V1,V3,A3}.jsonl`,
//! actions only). The adaptation's acceptance criteria, as tests:
//!
//! - A3 (19 identical drawer scrolls after one drag) must break at step 5 —
//!   the fourth consecutive identical scroll — not spin to the 20-step cap.
//! - V3 (click/scroll alternation on one settings row) must break at
//!   step 12, inside its 25-step run.
//! - V1 (a clean 4-step success) must never break: the breaker may not
//!   punish ordinary progress.

use phlow_gui::action::Action;
use phlow_gui::loopbreak::{BreakRule, LoopBreaker};

fn replay(fixture: &str) -> (Option<phlow_gui::loopbreak::LoopBroken>, usize) {
    let raw = std::fs::read_to_string(format!(
        "{}/tests/fixtures/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap_or_else(|e| panic!("fixture {fixture}: {e}"));
    let actions: Vec<Action> = serde_json::from_str(&raw).unwrap();
    let n = actions.len();
    let mut breaker = LoopBreaker::new();
    for a in &actions {
        if let Some(hit) = breaker.feed(a) {
            return (Some(hit), n);
        }
    }
    (None, n)
}

#[test]
fn a3_drawer_scroll_loop_breaks_at_step_5() {
    let (hit, n) = replay("a3_actions.json");
    assert_eq!(n, 20, "fixture is the full trial trace");
    let hit = hit.expect("A3's identical scrolls must break");
    assert_eq!(hit.rule, BreakRule::IdenticalStreak);
    assert_eq!(hit.at_step, 5);
}

#[test]
fn v3_settings_row_cycle_breaks_at_step_12() {
    let (hit, n) = replay("v3_actions.json");
    assert_eq!(n, 25, "fixture is the full trial trace");
    let hit = hit.expect("V3's click/scroll cycle must break");
    assert_eq!(hit.rule, BreakRule::Cycle { period: 2 });
    assert_eq!(hit.at_step, 12);
    assert!(hit.at_step < 25, "breaks well before the trial's cap");
}

#[test]
fn v1_clean_success_never_breaks() {
    let (hit, n) = replay("v1_actions.json");
    assert_eq!(n, 4);
    assert!(
        hit.is_none(),
        "ordinary progress must not trip the breaker: {hit:?}"
    );
}
