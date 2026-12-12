//! Step scopes: the stepwise-least-privilege adaptation.
//!
//! Half validation (in-step work proceeds, transitions behave,
//! step-less policies are untouched), half adversarial (the
//! cross-step chaining attacks the mechanism exists to refuse:
//! spending a later step's grant early, leaking a grant forward
//! across a transition, calling with no step active, forging
//! step events, and trying to approve one's way past a step
//! refusal).

use std::sync::Arc;

use phlow_phlowgard::event::{Event, ProposedAction};
use phlow_phlowgard::gate::{BlockReason, Decision};
use phlow_phlowgard::snapshot::fold_checkpointed;
use phlow_phlowgard::trajectory::fold;
use phlow_phlowgard::{FlowError, Policy, Trajectory};
use serde_json::json;

const POLICY: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com", "dev@example.com"]

[[sources]]
name = "file:secret"
delta = { audience = ["self"] }

[[destinations]]
name = "external:world"
readers = ["public"]

[[tools]]
name = "read_file"

[[tools]]
name = "run_tests"

[[tools]]
name = "deploy"

[[tools]]
name = "send_email"
requires = { audience_contains = ["$recipient"] }

[[authorities]]
name = "operator"
permits_tools = ["read_file", "run_tests", "deploy", "send_email"]
permits_attention = []

[[steps]]
name = "planner"
tools = ["read_file"]

[[steps]]
name = "coder"
tools = ["read_file", "run_tests"]

[[steps]]
name = "reviewer"
tools = ["read_file", "deploy", "send_email"]
"#;

const POLICY_NO_STEPS: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]

[[tools]]
name = "read_file"

[[tools]]
name = "run_tests"
"#;

fn policy() -> Arc<Policy> {
    Arc::new(Policy::from_toml(POLICY).expect("test policy loads"))
}

fn call(tool: &str) -> ProposedAction {
    ProposedAction::ToolCall {
        tool: tool.to_string(),
        args: json!({}),
    }
}

fn block_reasons(decision: &Decision) -> Vec<BlockReason> {
    match decision {
        Decision::Block(info) => info.reasons.clone(),
        Decision::Allow(info) => panic!("expected a block, got allow: {info:?}"),
    }
}

// ----------------------------------------------------------------
// Validation: what should pass, passes.

#[test]
fn sentinel_in_step_call_allows() {
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("coder").expect("start");
    let decision = trajectory.propose(&call("run_tests")).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
}

#[test]
fn step_check_does_not_suppress_other_checks() {
    // In-step is necessary, not sufficient: the label checks
    // still run. The reviewer step covers send_email, but after
    // reading a self-only source the audience no longer covers
    // the recipient, and that block must still fire.
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("reviewer").expect("start");
    trajectory.record_read("file:secret").expect("read");
    let action = ProposedAction::ToolCall {
        tool: "send_email".to_string(),
        args: json!({ "recipient": "dev@example.com", "body": "numbers" }),
    };
    let decision = trajectory.propose(&action).expect("propose");
    assert!(
        matches!(
            block_reasons(&decision).as_slice(),
            [BlockReason::AudienceMissing { .. }]
        ),
        "{decision:?}"
    );
}

#[test]
fn step_less_policy_behaves_as_before() {
    let p = Arc::new(Policy::from_toml(POLICY_NO_STEPS).expect("loads"));
    assert!(!p.has_steps());
    let mut trajectory = Trajectory::new(p);
    // No step events at all: calls decide exactly as they did
    // before step scopes existed.
    let decision = trajectory.propose(&call("run_tests")).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
    // Step events under a table-less policy are inert: the
    // recorder accepts them and the gate ignores them.
    trajectory.record_step_started("planner").expect("start");
    let decision = trajectory.propose(&call("run_tests")).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
}

#[test]
fn transition_replaces_scope() {
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("planner").expect("start");
    let decision = trajectory.propose(&call("run_tests")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::StepScopeDenied { .. }]
    ));
    trajectory.record_step_ended("planner").expect("end");
    trajectory.record_step_started("coder").expect("start");
    let decision = trajectory.propose(&call("run_tests")).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
}

#[test]
fn checkpointed_fold_agrees_on_active_step() {
    let p = policy();
    let log = vec![
        Event::StepStarted {
            step: "planner".to_string(),
        },
        Event::StepEnded {
            step: "planner".to_string(),
        },
        Event::StepStarted {
            step: "coder".to_string(),
        },
    ];
    let whole = fold(&p, &log).expect("fold");
    assert_eq!(whole.step.as_deref(), Some("coder"));
    // Checkpoint at the prefix where no step is active, then
    // resume over the suffix: the resumed fold must land on the
    // same active step as the whole-log fold.
    let (prefix, checkpoint) = fold_checkpointed(&p, &log[..2], None).expect("prefix fold");
    assert_eq!(prefix.step, None);
    let (resumed, _) = fold_checkpointed(&p, &log, Some(&checkpoint)).expect("resumed fold");
    assert_eq!(resumed.step.as_deref(), Some("coder"));
}

#[test]
fn step_table_load_validation() {
    // A step naming a tool with no contract is a load error.
    let bad = POLICY.replace(
        "tools = [\"read_file\", \"run_tests\"]",
        "tools = [\"fly\"]",
    );
    assert!(Policy::from_toml(&bad).is_err());
    // A duplicate step name is a load error.
    let dup = format!("{POLICY}\n[[steps]]\nname = \"coder\"\ntools = [\"read_file\"]\n");
    assert!(Policy::from_toml(&dup).is_err());
    // A tool named twice inside one step is a load error.
    let dup_tool = POLICY.replace(
        "tools = [\"read_file\", \"run_tests\"]",
        "tools = [\"read_file\", \"read_file\"]",
    );
    assert!(Policy::from_toml(&dup_tool).is_err());
    // The step bound: 64 steps load, 65 do not.
    let mut text = String::from(
        "version = 1\ntrust_chain = [\"trusted\"]\n\n[audiences]\nself = [\"op@example.com\"]\ninternal = [\"op@example.com\"]\n\n[[tools]]\nname = \"read_file\"\n",
    );
    for i in 0..64 {
        text.push_str(&format!(
            "\n[[steps]]\nname = \"step{i}\"\ntools = [\"read_file\"]\n"
        ));
    }
    let p = Policy::from_toml(&text).expect("64 steps load");
    assert_eq!(p.step_names().len(), 64);
    text.push_str("\n[[steps]]\nname = \"step64\"\ntools = [\"read_file\"]\n");
    assert!(Policy::from_toml(&text).is_err());
}

// ----------------------------------------------------------------
// Adversarial: the cross-step attacks fail.

#[test]
fn sentinel_cross_step_call_denies() {
    // The temporal positive case: deploy is legitimate — in the
    // reviewer step. Called from the planner step it must
    // refuse, with no remedy on offer.
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("planner").expect("start");
    let decision = trajectory.propose(&call("deploy")).expect("propose");
    let Decision::Block(info) = &decision else {
        panic!("expected a block, got: {decision:?}");
    };
    assert!(matches!(
        info.reasons.as_slice(),
        [BlockReason::StepScopeDenied { step, tool }]
            if step == "planner" && tool == "deploy"
    ));
    assert!(
        info.remedies.options.is_empty(),
        "a step refusal offers no remedy: {:?}",
        info.remedies
    );
}

#[test]
fn grant_does_not_leak_forward_across_a_transition() {
    // Hold the reviewer grant, end the step, move on: the grant
    // is gone. Nothing about having been a reviewer carries.
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("reviewer").expect("start");
    let decision = trajectory.propose(&call("deploy")).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
    trajectory.record_step_ended("reviewer").expect("end");
    trajectory.record_step_started("planner").expect("start");
    let decision = trajectory.propose(&call("deploy")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::StepScopeDenied { .. }]
    ));
}

#[test]
fn no_active_step_fails_closed() {
    let mut trajectory = Trajectory::new(policy());
    let decision = trajectory.propose(&call("read_file")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::NoActiveStep { .. }]
    ));
}

#[test]
fn undeclared_step_fails_closed() {
    let mut trajectory = Trajectory::new(policy());
    // The recorder refuses an undeclared step outright…
    let err = trajectory
        .record_step_started("ghost")
        .expect_err("undeclared step must refuse");
    assert!(matches!(err, FlowError::UnknownName(_)), "{err:?}");
    // …and a forged raw event in the log fails the fold, so
    // the next proposal blocks as a policy mismatch instead of
    // deciding.
    trajectory
        .record(Event::StepStarted {
            step: "ghost".to_string(),
        })
        .expect("record");
    let decision = trajectory.propose(&call("read_file")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::PolicyMismatch { .. }]
    ));
}

#[test]
fn approval_cannot_clear_a_step_refusal() {
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("planner").expect("start");
    let action = call("deploy");
    let decision = trajectory.propose(&action).expect("propose");
    let digest = decision.digest().to_string();
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::StepScopeDenied { .. }]
    ));
    // A live approval for exactly this digest, from an authority
    // that permits the tool, still does not clear the refusal.
    trajectory
        .record(Event::ApprovalGranted {
            authority: "operator".to_string(),
            digest,
            marks: Vec::new(),
        })
        .expect("approve");
    let decision = trajectory.propose(&action).expect("propose");
    assert!(
        matches!(
            block_reasons(&decision).as_slice(),
            [BlockReason::StepScopeDenied { .. }]
        ),
        "approvals never widen a step scope: {decision:?}"
    );
}

#[test]
fn step_started_while_active_fails_closed() {
    // Skipping the revoke (ending the current step) is a log
    // shape the fold rejects: the next proposal blocks as a
    // policy mismatch.
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("planner").expect("start");
    trajectory.record_step_started("coder").expect("record");
    let decision = trajectory.propose(&call("read_file")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::PolicyMismatch { .. }]
    ));
}

#[test]
fn step_ended_for_a_non_active_step_fails_closed() {
    let mut trajectory = Trajectory::new(policy());
    trajectory.record_step_started("planner").expect("start");
    trajectory.record_step_ended("coder").expect("record");
    let decision = trajectory.propose(&call("read_file")).expect("propose");
    assert!(matches!(
        block_reasons(&decision).as_slice(),
        [BlockReason::PolicyMismatch { .. }]
    ));
}

#[test]
fn message_is_not_step_scoped() {
    // Messages are not step-scoped in this version: with no step
    // active, a message is still decided on audience and trust
    // alone (the elicitation path depends on this).
    let mut trajectory = Trajectory::new(policy());
    let action = ProposedAction::Message {
        destination: "external:world".to_string(),
        payload_label: None,
    };
    let decision = trajectory.propose(&action).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
}
