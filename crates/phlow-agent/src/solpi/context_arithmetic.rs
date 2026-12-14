//! Visible context arithmetic: the compaction trigger, computed and
//! shown before it fires.
//!
//! The compaction engine ([`super::context_compact`]) decides from a
//! [`CompactionPolicy`] and measured fill; the ledger
//! ([`super::context_api`]) tracks a token budget and true counts.
//! Until now those numbers were visible only inside a decision's
//! reason string, after the fact, or to the model in a usage
//! indicator with no threshold in it. This module is the display law
//! as a pure computation: given the policy the engine acts on and —
//! when a surface has one — the measured fill and the ledger's usage,
//! it derives every number a user needs to see the trigger *before*
//! it fires:
//!
//! - the window and the measured fill, as bytes and as a percentage;
//! - the threshold, as a percentage and as the exact byte count at
//!   which the engine's pressure check passes (`trigger_bytes`);
//! - the distance from the current fill to that trigger;
//! - the headroom above the trigger, beside the cap on a collapse
//!   summary's size — the space a summary has to fit into;
//! - the token side, when a ledger feeds it: budget, true count,
//!   pressure, and remaining tokens.
//!
//! Honesty rules, inherited from the modules it reads: a figure the
//! surface has not measured is `None`, never an estimate dressed as
//! a count; the engine measures bytes, so the compaction side is
//! stated in bytes and the token side is the ledger's budget — the
//! two are never blended into a single invented number.

use phlow_config::CompactionConfig;

use super::context_api::{COLLAPSE_SUMMARY_BYTES_MAX, ContextLedger, UsageIndicator};
use super::context_compact::{CompactionPolicy, PolicyError};

/// Maximum lines one rendered report carries.
pub const RENDER_LINES_MAX: usize = 16;

/// Maximum characters of one rendered line.
pub const RENDER_LINE_CHARS_MAX: usize = 160;

/// The compaction arithmetic for one policy and, where measured, one
/// moment. Every field is derived from the policy the engine acts on
/// (see [`ContextArithmetic::new`]); `None` always means "not
/// measured on this surface", never zero.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextArithmetic {
    /// Whether the policy is opted in. A disabled policy's numbers
    /// are shown for inspection; evaluation still refuses.
    pub enabled: bool,
    /// The window the engine measures fill against, in bytes.
    pub window_bytes: usize,
    /// Measured live bytes, when the surface has a measurement.
    pub filled_bytes: Option<usize>,
    /// `filled_bytes / window_bytes`, when measured.
    pub pressure: Option<f64>,
    /// The policy's pressure threshold, as a fraction in (0, 1].
    pub pressure_threshold: f64,
    /// The exact fill at which the engine's pressure check passes:
    /// the smallest byte count with `fill / window >= threshold`.
    pub trigger_bytes: usize,
    /// `trigger_bytes - filled_bytes`, when measured. Negative when
    /// the fill is already past the trigger.
    pub distance_bytes: Option<i64>,
    /// Window bytes above the trigger: the space a collapse summary
    /// and the protected live tail share after the trigger point.
    pub headroom_bytes: usize,
    /// The largest collapse summary the context API accepts, in
    /// bytes ([`COLLAPSE_SUMMARY_BYTES_MAX`]).
    pub summary_bytes_max: usize,
    /// The policy's minimum reclaimable bytes.
    pub min_savings_bytes: usize,
    /// The policy's minimum candidate steps.
    pub min_candidate_steps: usize,
    /// The ledger's token budget, when a ledger feeds this report.
    pub budget_tokens: Option<u64>,
    /// The ledger's true prompt-token count, when one is recorded.
    pub used_tokens: Option<u64>,
    /// `used_tokens / budget_tokens`, when a count is recorded.
    pub token_pressure: Option<f64>,
    /// `budget_tokens - used_tokens` (saturating), when recorded.
    pub remaining_tokens: Option<u64>,
}

impl ContextArithmetic {
    /// Arithmetic for a policy plus a measured fill and, optionally,
    /// a ledger usage indicator.
    pub fn new(
        policy: &CompactionPolicy,
        filled_bytes: usize,
        usage: Option<&UsageIndicator>,
    ) -> ContextArithmetic {
        Self::build(policy, Some(filled_bytes), usage)
    }

    /// Arithmetic for a policy alone: the configured trigger, with no
    /// live measurement claimed. This is the form a surface with no
    /// ledger (the TUI today) shows — the trigger point is still
    /// computed and displayed before anything fires.
    pub fn configured(policy: &CompactionPolicy) -> ContextArithmetic {
        Self::build(policy, None, None)
    }

    /// Arithmetic for a policy over a ledger's current state: fill is
    /// the ledger's live bytes and the token side is its usage
    /// indicator, both measured by the ledger itself.
    pub fn for_ledger(policy: &CompactionPolicy, ledger: &ContextLedger) -> ContextArithmetic {
        let usage = ledger.usage();
        Self::build(policy, Some(usage.live_bytes), Some(&usage))
    }

    fn build(
        policy: &CompactionPolicy,
        filled_bytes: Option<usize>,
        usage: Option<&UsageIndicator>,
    ) -> ContextArithmetic {
        let trigger_bytes = trigger_bytes(policy.window_bytes, policy.pressure_threshold);
        let pressure = filled_bytes.map(|filled| filled as f64 / policy.window_bytes as f64);
        let distance_bytes = filled_bytes.map(|filled| {
            let trigger = i64::try_from(trigger_bytes).unwrap_or(i64::MAX);
            let filled = i64::try_from(filled).unwrap_or(i64::MAX);
            trigger.saturating_sub(filled)
        });
        let (budget_tokens, used_tokens, token_pressure, remaining_tokens) = match usage {
            Some(usage) => (
                Some(usage.budget_tokens),
                usage.true_prompt_tokens,
                usage.pressure,
                usage
                    .true_prompt_tokens
                    .map(|used| usage.budget_tokens.saturating_sub(used)),
            ),
            None => (None, None, None, None),
        };
        ContextArithmetic {
            enabled: policy.is_enabled(),
            window_bytes: policy.window_bytes,
            filled_bytes,
            pressure,
            pressure_threshold: policy.pressure_threshold,
            trigger_bytes,
            distance_bytes,
            headroom_bytes: policy.window_bytes.saturating_sub(trigger_bytes),
            summary_bytes_max: COLLAPSE_SUMMARY_BYTES_MAX,
            min_savings_bytes: policy.min_savings_bytes,
            min_candidate_steps: policy.min_candidate_steps,
            budget_tokens,
            used_tokens,
            token_pressure,
            remaining_tokens,
        }
    }

    /// The report as bounded display lines, in a fixed order. Lines
    /// for unmeasured figures say so in words; no line ever presents
    /// an estimate as a measurement.
    pub fn render_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let state = if self.enabled {
            "enabled"
        } else {
            "disabled (opt-in)"
        };
        lines.push(bound_line(format!(
            "compaction: {state}; window {} bytes",
            self.window_bytes
        )));
        match (self.filled_bytes, self.pressure) {
            (Some(filled), Some(pressure)) => lines.push(bound_line(format!(
                "filled: {filled} bytes ({:.1}% of window)",
                percent(pressure)
            ))),
            _ => lines.push(bound_line(
                "filled: not measured on this surface".to_string(),
            )),
        }
        lines.push(bound_line(format!(
            "threshold: {:.1}% of window -> fires at {} bytes",
            percent(self.pressure_threshold),
            self.trigger_bytes
        )));
        match self.distance_bytes {
            Some(distance) if distance > 0 => lines.push(bound_line(format!(
                "distance to threshold: {distance} bytes"
            ))),
            Some(0) => lines.push(bound_line(
                "distance to threshold: 0 bytes (at the trigger)".to_string(),
            )),
            Some(distance) => lines.push(bound_line(format!(
                "distance to threshold: 0 bytes ({} bytes past the trigger)",
                distance.saturating_abs()
            ))),
            None => lines.push(bound_line(
                "distance to threshold: not measurable without a fill measurement".to_string(),
            )),
        }
        lines.push(bound_line(format!(
            "headroom above threshold: {} bytes; a collapse summary is capped at {} bytes",
            self.headroom_bytes, self.summary_bytes_max
        )));
        lines.push(bound_line(format!(
            "economic minima: reclaim at least {} bytes across at least {} candidate steps",
            self.min_savings_bytes, self.min_candidate_steps
        )));
        match (self.budget_tokens, self.used_tokens) {
            (Some(budget), Some(used)) => lines.push(bound_line(format!(
                "session tokens: {used} of {budget} budget ({:.1}%), {} remaining",
                percent(self.token_pressure.unwrap_or(0.0)),
                self.remaining_tokens.unwrap_or(0)
            ))),
            (Some(budget), None) => lines.push(bound_line(format!(
                "session tokens: budget {budget}; no true count recorded yet"
            ))),
            _ => lines.push(bound_line(
                "session tokens: no ledger on this surface".to_string(),
            )),
        }
        debug_assert!(lines.len() <= RENDER_LINES_MAX);
        lines
    }
}

/// Build the engine policy a validated [`CompactionConfig`] names.
///
/// This is the one conversion between the operator schema
/// (`phlow-config`) and the engine's cost model, so the numbers a
/// surface displays from the config are the numbers the engine acts
/// on. The config's bounds are tighter than the engine's, so the
/// overflow paths are unreachable from a loaded config; they exist
/// because the conversion must not assume its caller.
pub fn policy_from_config(config: &CompactionConfig) -> Result<CompactionPolicy, PolicyError> {
    let window_bytes =
        usize::try_from(config.window_bytes()).map_err(|_| PolicyError::ArithmeticOverflow)?;
    let min_savings_bytes =
        usize::try_from(config.min_savings_bytes()).map_err(|_| PolicyError::ArithmeticOverflow)?;
    let min_candidate_steps = usize::try_from(config.min_candidate_steps())
        .map_err(|_| PolicyError::ArithmeticOverflow)?;
    CompactionPolicy::configured(
        config.enabled(),
        window_bytes,
        config.pressure_threshold(),
        min_savings_bytes,
        min_candidate_steps,
    )
}

/// The smallest fill at which the engine's pressure check passes.
///
/// The engine compares `fill / window >= threshold` in `f64`; the
/// trigger is `ceil(threshold * window)`, which is the same boundary
/// for the integer fills the engine measures (proven at the boundary
/// by the tests below, at both a custom policy and the defaults).
fn trigger_bytes(window_bytes: usize, pressure_threshold: f64) -> usize {
    debug_assert!(window_bytes > 0, "policy construction enforces a window");
    debug_assert!(
        pressure_threshold.is_finite() && pressure_threshold > 0.0 && pressure_threshold <= 1.0,
        "policy construction enforces the threshold range"
    );
    let raw = pressure_threshold * window_bytes as f64;
    if raw >= usize::MAX as f64 {
        usize::MAX
    } else {
        raw.ceil() as usize
    }
}

/// A fraction as a percentage figure for display.
fn percent(fraction: f64) -> f64 {
    fraction * 100.0
}

/// Bound one rendered line to [`RENDER_LINE_CHARS_MAX`] characters.
fn bound_line(line: String) -> String {
    line.chars().take(RENDER_LINE_CHARS_MAX).collect()
}

#[cfg(test)]
mod tests {
    use super::{ContextArithmetic, RENDER_LINE_CHARS_MAX, RENDER_LINES_MAX, policy_from_config};
    use crate::solpi::context_api::ContextLedger;
    use crate::solpi::context_compact::{
        CompactStep, CompactionPolicy, PRESSURE_THRESHOLD_DEFAULT, WINDOW_BYTES_DEFAULT,
        evaluate_compaction,
    };
    use phlow_config::{LoadOptions, load_config};

    fn step(id: u64, bytes: usize) -> CompactStep {
        CompactStep {
            id,
            content: "s".repeat(bytes),
            completed: true,
            pinned: false,
        }
    }

    fn load_compaction(toml_text: &str) -> phlow_config::CompactionConfig {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "phlow-agent-arith-test-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("test temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, toml_text).expect("write test config");
        let config = load_config(&LoadOptions {
            config_path: Some(path),
            workspace: Some(dir.clone()),
            ..LoadOptions::default()
        })
        .expect("test config must load");
        let _ = std::fs::remove_dir_all(&dir);
        *config.context().compaction()
    }

    // ---------------- validation tests ----------------

    #[test]
    fn arithmetic_at_defaults_names_the_trigger_and_headroom() {
        let policy = CompactionPolicy::opt_in();
        let arithmetic = ContextArithmetic::configured(&policy);
        assert!(arithmetic.enabled);
        assert_eq!(arithmetic.window_bytes, WINDOW_BYTES_DEFAULT);
        // 0.75 * 262144 = 196608 exactly; the rest of the window is
        // the headroom a summary must fit into.
        assert_eq!(arithmetic.trigger_bytes, 196_608);
        assert_eq!(arithmetic.headroom_bytes, 65_536);
        assert_eq!(arithmetic.summary_bytes_max, 65_536);
        assert_eq!(arithmetic.pressure_threshold, PRESSURE_THRESHOLD_DEFAULT);
        // Nothing measured: the report must not invent a fill.
        assert_eq!(arithmetic.filled_bytes, None);
        assert_eq!(arithmetic.pressure, None);
        assert_eq!(arithmetic.distance_bytes, None);
        assert_eq!(arithmetic.used_tokens, None);
    }

    #[test]
    fn displayed_trigger_is_the_acted_on_trigger_at_the_boundary() {
        // Both ways: the arithmetic's trigger byte count is exactly
        // where evaluate_compaction's pressure check flips.
        let policy =
            CompactionPolicy::with_thresholds(1000, 0.5, 100, 1).expect("valid thresholds");
        let arithmetic = ContextArithmetic::configured(&policy);
        assert_eq!(arithmetic.trigger_bytes, 500);

        let at = evaluate_compaction(&policy, &[step(1, 500)]).expect("evaluates");
        assert!(at.compact, "fill at the displayed trigger must fire");
        let below = evaluate_compaction(&policy, &[step(1, 499)]).expect("evaluates");
        assert!(!below.compact, "one byte below must not fire");
        assert!(below.reason.contains("below threshold"));

        // The same proof at the default constants: two completed
        // steps of 98304 bytes total exactly the 196608 trigger.
        let policy = CompactionPolicy::opt_in();
        let at =
            evaluate_compaction(&policy, &[step(1, 98_304), step(2, 98_304)]).expect("evaluates");
        assert!(at.compact, "default trigger fires at 196608 bytes");
        let below =
            evaluate_compaction(&policy, &[step(1, 98_304), step(2, 98_303)]).expect("evaluates");
        assert!(!below.compact, "196607 bytes is below the default trigger");
    }

    #[test]
    fn ledger_arithmetic_carries_measured_fill_and_true_tokens() {
        let mut ledger = ContextLedger::new("task", 32_768).expect("ledger");
        ledger.record_true_prompt_tokens(16_384);
        let policy = CompactionPolicy::opt_in();
        let arithmetic = ContextArithmetic::for_ledger(&policy, &ledger);
        assert_eq!(arithmetic.filled_bytes, Some(4)); // "task".len()
        assert_eq!(arithmetic.budget_tokens, Some(32_768));
        assert_eq!(arithmetic.used_tokens, Some(16_384));
        assert_eq!(arithmetic.token_pressure, Some(0.5));
        assert_eq!(arithmetic.remaining_tokens, Some(16_384));
        assert_eq!(
            arithmetic.distance_bytes,
            Some(196_608 - 4),
            "distance is trigger minus measured fill"
        );
    }

    #[test]
    fn config_defaults_build_the_disabled_default_policy() {
        // The config path with no [context] section must reproduce
        // the engine's historical behaviour: disabled, same numbers.
        let config = load_compaction("");
        let policy = policy_from_config(&config).expect("converts");
        assert!(!policy.is_enabled());
        let arithmetic = ContextArithmetic::configured(&policy);
        assert!(!arithmetic.enabled);
        assert_eq!(arithmetic.trigger_bytes, 196_608);
        assert_eq!(
            evaluate_compaction(&policy, &[step(1, WINDOW_BYTES_DEFAULT)]),
            Err(crate::solpi::context_compact::PolicyError::NotEnabled),
            "a disabled configured policy still refuses evaluation"
        );
    }

    #[test]
    fn config_values_reach_the_engine_unchanged() {
        let config = load_compaction(
            "[context.compaction]\n\
             enabled = true\n\
             window_bytes = 1000\n\
             pressure_threshold = 0.5\n\
             min_savings_bytes = 100\n\
             min_candidate_steps = 1\n",
        );
        let policy = policy_from_config(&config).expect("converts");
        assert!(policy.is_enabled());
        let arithmetic = ContextArithmetic::configured(&policy);
        assert_eq!(arithmetic.trigger_bytes, 500);
        let plan = evaluate_compaction(&policy, &[step(1, 500)]).expect("evaluates");
        assert!(plan.compact, "the configured policy acts at its trigger");
    }

    #[test]
    fn render_lines_are_bounded_and_say_what_is_unmeasured() {
        let policy = CompactionPolicy::opt_in();
        let lines = ContextArithmetic::configured(&policy).render_lines();
        assert!(lines.len() <= RENDER_LINES_MAX);
        for line in &lines {
            assert!(line.chars().count() <= RENDER_LINE_CHARS_MAX, "{line}");
        }
        let text = lines.join("\n");
        assert!(text.contains("fires at 196608 bytes"), "{text}");
        assert!(text.contains("not measured on this surface"), "{text}");
        assert!(text.contains("no ledger on this surface"), "{text}");
    }

    // ---------------- adversarial tests ----------------

    #[test]
    fn fill_past_the_window_reports_past_the_trigger() {
        let policy =
            CompactionPolicy::with_thresholds(1000, 0.5, 100, 1).expect("valid thresholds");
        let arithmetic = ContextArithmetic::new(&policy, 1400, None);
        assert_eq!(arithmetic.pressure, Some(1.4));
        assert_eq!(arithmetic.distance_bytes, Some(-900));
        let text = arithmetic.render_lines().join("\n");
        assert!(text.contains("900 bytes past the trigger"), "{text}");
    }

    #[test]
    fn used_tokens_above_budget_saturate_remaining_at_zero() {
        let mut ledger = ContextLedger::new("task", 100).expect("ledger");
        ledger.record_true_prompt_tokens(250);
        let policy = CompactionPolicy::opt_in();
        let arithmetic = ContextArithmetic::for_ledger(&policy, &ledger);
        assert_eq!(arithmetic.remaining_tokens, Some(0));
        assert_eq!(arithmetic.token_pressure, Some(2.5));
    }

    #[test]
    fn unrecorded_tokens_are_none_never_an_estimate() {
        // The ledger's honesty rule, carried through: with no true
        // count recorded, the token side reports the budget and the
        // absence — it does not substitute a character estimate.
        let ledger = ContextLedger::new("task", 32_768).expect("ledger");
        let policy = CompactionPolicy::opt_in();
        let arithmetic = ContextArithmetic::for_ledger(&policy, &ledger);
        assert_eq!(arithmetic.used_tokens, None);
        assert_eq!(arithmetic.token_pressure, None);
        assert_eq!(arithmetic.remaining_tokens, None);
        let text = arithmetic.render_lines().join("\n");
        assert!(text.contains("no true count recorded yet"), "{text}");
    }
}
