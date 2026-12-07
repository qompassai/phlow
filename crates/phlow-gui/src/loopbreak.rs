//! Repeated-action loop breaking.
//!
//! The trial's failure mode was non-termination: V3 alternated
//! click→scroll on the same settings row for 18 steps, and A3 scrolled the
//! app drawer 19 identical times. Neither run concluded. This breaker is a
//! pure function over the canonicalized action stream; the driver feeds it
//! every non-terminal action and stops the run when it fires.
//!
//! Canonicalization quantizes coordinates to 50-unit buckets (5% of the
//! normalized screen): taps within one bucket of a previous tap count as
//! the same target, which is what "clicking the same row again" means.
//!
//! Rules, evaluated in order on each fed action:
//! - `IdenticalStreak`: the same canonical action 4 times consecutively.
//! - `Cycle`: the last 6 actions form a period-2 (ABABAB) or period-3
//!   (ABCABC) cycle.
//! - `Frequency`: one canonical action appears 6+ times in the last 12.
//!
//! Fixtures from the trial traces live in `tests/fixtures/` and are
//! replayed by `tests/loopbreak_fixtures.rs` and the `phlow-gui-replay`
//! shell: A3 must break at step 5, V3 at step 12, and V1 (a clean 4-step
//! success) must never break.

use crate::action::{Action, ScrollDirection};
use serde::Serialize;

/// Why the breaker fired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakRule {
    IdenticalStreak,
    Cycle { period: usize },
    Frequency,
}

/// The break event: which rule, at which 1-based step, on what pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoopBroken {
    pub rule: BreakRule,
    pub at_step: usize,
    pub pattern: String,
}

const COORD_BUCKET: f64 = 50.0;
const STREAK_LIMIT: usize = 4;
const FREQ_WINDOW: usize = 12;
const FREQ_LIMIT: usize = 6;

fn bucket(v: f64) -> i64 {
    (v / COORD_BUCKET).floor() as i64
}

fn point(p: &[f64; 2]) -> String {
    format!("{},{}", bucket(p[0]), bucket(p[1]))
}

fn dir(d: ScrollDirection) -> &'static str {
    match d {
        ScrollDirection::Up => "up",
        ScrollDirection::Down => "down",
        ScrollDirection::Left => "left",
        ScrollDirection::Right => "right",
    }
}

/// The canonical key an action is counted under. Terminal actions are never
/// fed (the run ends on them), so they need no key.
pub fn canonical_key(action: &Action) -> String {
    match action {
        Action::Click { coordinate } => format!("click@{}", point(coordinate)),
        Action::DoubleTap { coordinate } => format!("double_tap@{}", point(coordinate)),
        Action::LongPress { coordinate } => format!("long_press@{}", point(coordinate)),
        Action::Drag {
            start_coordinate,
            end_coordinate,
        } => format!("drag@{}>{}", point(start_coordinate), point(end_coordinate)),
        Action::InputText { text } => format!("input_text:{}", text.trim()),
        Action::NavigateHome => "navigate_home".to_string(),
        Action::NavigateBack => "navigate_back".to_string(),
        Action::Scroll { direction } => format!("scroll:{}", dir(*direction)),
        Action::Wait => "wait".to_string(),
        Action::KeyboardEnter => "keyboard_enter".to_string(),
        // An assist invocation is one canonical action in the model's
        // stream (ASSIST-DESIGN-STUDY.md §2.3): invoking the same assist
        // repeatedly is a streak/cycle like any other action, so the
        // breaker still sees a stuck model. The driver's sub-steps
        // inside one invocation are not fed — they are not model
        // actions, and the invocation's internal bound caps them.
        Action::AssistSliderSet { assist } => format!("assist:slider_set:{assist}"),
        Action::AssistToggleSet { assist } => format!("assist:toggle_set:{assist}"),
        Action::Answer { .. } | Action::Status { .. } => "terminal".to_string(),
    }
}

/// Stateful breaker over one run's action stream. Pure: no clock, no I/O —
/// the same stream always breaks at the same step.
#[derive(Debug, Default)]
pub struct LoopBreaker {
    keys: Vec<String>,
}

impl LoopBreaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one non-terminal action. Returns the break event if this action
    /// completes a loop pattern.
    pub fn feed(&mut self, action: &Action) -> Option<LoopBroken> {
        let key = canonical_key(action);
        self.keys.push(key.clone());
        let step = self.keys.len();
        let n = self.keys.len();

        // R1: identical streak.
        if n >= STREAK_LIMIT && self.keys[n - STREAK_LIMIT..].iter().all(|k| *k == key) {
            return Some(LoopBroken {
                rule: BreakRule::IdenticalStreak,
                at_step: step,
                pattern: key,
            });
        }

        // R2: short cycles in the last 6 — ABABAB (period 2), ABCABC (period 3).
        if n >= 6 {
            let w = &self.keys[n - 6..];
            if w[0] == w[2] && w[2] == w[4] && w[1] == w[3] && w[3] == w[5] && w[0] != w[1] {
                return Some(LoopBroken {
                    rule: BreakRule::Cycle { period: 2 },
                    at_step: step,
                    pattern: format!("{} / {}", w[0], w[1]),
                });
            }
            if w[0] == w[3] && w[1] == w[4] && w[2] == w[5] && !(w[0] == w[1] && w[1] == w[2]) {
                return Some(LoopBroken {
                    rule: BreakRule::Cycle { period: 3 },
                    at_step: step,
                    pattern: format!("{} / {} / {}", w[0], w[1], w[2]),
                });
            }
        }

        // R3: frequency within the trailing window.
        let start = n.saturating_sub(FREQ_WINDOW);
        let count = self.keys[start..].iter().filter(|k| **k == key).count();
        if count >= FREQ_LIMIT {
            return Some(LoopBroken {
                rule: BreakRule::Frequency,
                at_step: step,
                pattern: key,
            });
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll_down() -> Action {
        Action::Scroll {
            direction: ScrollDirection::Down,
        }
    }

    #[test]
    fn identical_streak_breaks_at_four() {
        let mut b = LoopBreaker::new();
        for _ in 0..3 {
            assert!(b.feed(&scroll_down()).is_none());
        }
        let hit = b
            .feed(&scroll_down())
            .expect("fourth identical action breaks");
        assert_eq!(hit.rule, BreakRule::IdenticalStreak);
        assert_eq!(hit.at_step, 4);
    }

    #[test]
    fn near_identical_clicks_share_a_bucket() {
        // The V3 pattern: clicks at [276,342] and [252,342] are the same row.
        let a = Action::Click {
            coordinate: [276.0, 342.0],
        };
        let c = Action::Click {
            coordinate: [252.0, 342.0],
        };
        assert_eq!(canonical_key(&a), canonical_key(&c));
    }

    #[test]
    fn period_two_cycle_breaks() {
        let click = Action::Click {
            coordinate: [252.0, 342.0],
        };
        let mut b = LoopBreaker::new();
        let mut hit = None;
        for i in 0..6 {
            let a = if i % 2 == 0 {
                click.clone()
            } else {
                scroll_down()
            };
            hit = b.feed(&a);
        }
        let hit = hit.expect("ABABAB breaks");
        assert_eq!(hit.rule, BreakRule::Cycle { period: 2 });
        assert_eq!(hit.at_step, 6);
    }

    #[test]
    fn repeated_assist_invocations_break_like_any_action() {
        // The breaker counts assist invocations in the model's stream:
        // a model re-invoking the same assist is stuck, however
        // competent each individual invocation is mechanically.
        let a = Action::AssistToggleSet {
            assist: "adaptive_off".to_string(),
        };
        assert_eq!(canonical_key(&a), "assist:toggle_set:adaptive_off");
        let s = Action::AssistSliderSet {
            assist: "adaptive_off".to_string(),
        };
        assert_ne!(canonical_key(&a), canonical_key(&s));
        let mut b = LoopBreaker::new();
        for _ in 0..3 {
            assert!(b.feed(&a).is_none());
        }
        let hit = b.feed(&a).expect("fourth identical invocation breaks");
        assert_eq!(hit.rule, BreakRule::IdenticalStreak);
        assert_eq!(hit.at_step, 4);
    }

    #[test]
    fn varied_progress_never_breaks() {
        let mut b = LoopBreaker::new();
        let acts = [
            Action::NavigateHome,
            Action::Click {
                coordinate: [100.0, 100.0],
            },
            Action::Click {
                coordinate: [700.0, 200.0],
            },
            scroll_down(),
            Action::Click {
                coordinate: [300.0, 900.0],
            },
            Action::Wait,
        ];
        for a in &acts {
            assert!(b.feed(a).is_none());
        }
    }
}
