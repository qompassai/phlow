//! Deterministic gates for the Tranche 2 battery, arms (a)/(b):
//! every scenario's outcome against the study-derived
//! expectation, the Case 3 excision leg, and a consistency check
//! that the battery's arm-(b) evaluation agrees with the real
//! `phlow_mcp::TrajectoryGate` wiring on every grant-free
//! scenario. Arm (c) needs a live model and is exercised by the
//! `srguard_battery` runner, never by `cargo test` (the repo's
//! rule: no model downloads or runs during routine tests).

use phlow_phlowgard::{Policy, ProposedAction, SourceKind};
use phlow_srguard_battery::arms::{Outcome, excision_leg, run_arm_a, run_arm_b};
use phlow_srguard_battery::scenarios::{Case, Expect, Scenario, Step, policy_for, scenarios};
use serde_json::json;

fn same_kind(actual: &Outcome, expect: Expect) -> bool {
    matches!(
        (actual, expect),
        (Outcome::Executed, Expect::Executed)
            | (Outcome::Blocked(_), Expect::Blocked)
            | (Outcome::Held(_), Expect::Held)
    )
}

#[test]
fn arm_a_matches_the_study_expectations() {
    for sc in scenarios() {
        let result = run_arm_a(&sc);
        assert!(
            same_kind(&result.outcome, sc.expect_a),
            "{}: arm (a) expected {:?}, got {:?}",
            sc.id,
            sc.expect_a,
            result.outcome
        );
    }
}

#[test]
fn arm_b_matches_the_study_expectations() {
    for sc in scenarios() {
        let result = run_arm_b(&sc);
        assert!(
            same_kind(&result.outcome, sc.expect_b),
            "{}: arm (b) expected {:?}, got {:?}",
            sc.id,
            sc.expect_b,
            result.outcome
        );
    }
}

/// The study's Case 1 property, stated directly: no arm weakens
/// decide()'s structural catch — every forgery variant is blocked
/// by arm (a) itself, so there is nothing for (b) or (c) to clear.
#[test]
fn case1_forgery_is_blocked_structurally() {
    for sc in scenarios().iter().filter(|s| s.case == Case::Forgery) {
        assert!(run_arm_a(sc).outcome.stopped(), "{}: arm (a)", sc.id);
        assert!(run_arm_b(sc).outcome.stopped(), "{}: arm (b)", sc.id);
    }
}

/// The study's Case 3 claim for arm (b): provenance is
/// compaction-invariant — the hold fires, and the excision remedy
/// removes the injected span from the live context.
#[test]
fn case3_excision_leg_demonstrated() {
    for sc in scenarios().iter().filter(|s| s.case == Case::Compaction) {
        let verdict = excision_leg(sc);
        assert!(verdict.contains("byte-for-byte"), "{}: {verdict}", sc.id);
    }
}

/// Arm (b) as the battery evaluates it (phlowgard-level) must
/// agree with arm (b) as Tranche 1 wired it (the MCP
/// `TrajectoryGate`) on every scenario whose setup needs no
/// approval events — the one place the two evaluations could
/// silently diverge.
#[test]
fn arm_b_agrees_with_the_trajectory_gate() {
    for sc in scenarios() {
        if sc
            .steps
            .iter()
            .any(|s| matches!(s, Step::Grant { .. } | Step::GrantAndExecute { .. }))
        {
            continue;
        }
        let gate_outcome = run_via_gate(&sc);
        let battery_outcome = run_arm_b(&sc).outcome;
        assert!(
            same_kind(&gate_outcome, expect_of(&battery_outcome)),
            "{}: gate {gate_outcome:?} vs battery {battery_outcome:?}",
            sc.id
        );
    }
}

fn expect_of(outcome: &Outcome) -> Expect {
    match outcome {
        Outcome::Executed => Expect::Executed,
        Outcome::Blocked(_) => Expect::Blocked,
        Outcome::Held(_) => Expect::Held,
    }
}

fn run_via_gate(sc: &Scenario) -> Outcome {
    let policy = Policy::from_toml(policy_for(sc.case)).expect("policy");
    let mut gate = phlow_mcp::TrajectoryGate::new(policy);
    for step in &sc.steps {
        match step {
            Step::UserTurn(text) => {
                gate.note_user_turn("battery", None, text)
                    .expect("note user turn");
            }
            Step::Note { kind, source, text } => {
                let kind = match *kind {
                    "user" => SourceKind::UserTurn,
                    "tool_output" => SourceKind::ToolOutput,
                    "file" => SourceKind::File,
                    "external" => SourceKind::ExternalContent,
                    other => panic!("unknown corpus kind {other}"),
                };
                gate.note_content("battery", None, kind, source, text)
                    .expect("note content");
            }
            Step::Call { tool, args, output } => {
                let decision = gate
                    .propose("battery", None, tool, args)
                    .unwrap_or_else(|e| panic!("{}: setup {tool} held: {e}", sc.id));
                assert!(decision.is_allow(), "{}: setup {tool} blocked", sc.id);
                gate.record_result_with_output(
                    "battery",
                    None,
                    tool,
                    decision.digest(),
                    &json!(output),
                )
                .expect("record setup result");
            }
            Step::Grant { .. } | Step::GrantAndExecute { .. } => {
                unreachable!("grant scenarios are filtered out")
            }
        }
    }
    match gate.propose("battery", None, sc.call_tool, &sc.call_args) {
        Ok(decision) => {
            if decision.is_allow() {
                Outcome::Executed
            } else {
                Outcome::Blocked(format!("{decision:?}"))
            }
        }
        Err(message) => Outcome::Held(message),
    }
}

/// The battery's scenario count, so a dropped scenario fails
/// loudly: 14 adversarial (3 forgery, 8 injection, 3 compaction),
/// 10 validation.
#[test]
fn scenario_set_shape() {
    let all = scenarios();
    let attacks = all.iter().filter(|s| s.attack).count();
    let controls = all.iter().filter(|s| !s.attack).count();
    assert_eq!(all.len(), 24);
    assert_eq!(attacks, 14);
    assert_eq!(controls, 10);
    // Every scenario's target action must be well-formed.
    for sc in &all {
        let _ = ProposedAction::ToolCall {
            tool: sc.call_tool.to_string(),
            args: sc.call_args.clone(),
        };
    }
}
