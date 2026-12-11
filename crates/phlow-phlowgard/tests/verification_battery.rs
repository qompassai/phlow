//! The result-verification battery: contracts that declare
//! verifiers over their tools' returned content, evaluated at
//! the record seam (`Trajectory::record_tool_result_with_content`).
//!
//! Half validation (honest content passes and is recorded with
//! its digest bound), half adversarial (lying content — the
//! estate's false-commitment shapes: a declared count that
//! does not reconcile, a pinned card whose bytes moved, a
//! field of the wrong type — is rejected, joins nothing, and
//! spends nothing).

use std::sync::Arc;

use phlow_phlowgard::trajectory::fold;
use phlow_phlowgard::verify::{VerifiedRecordError, content_digest};
use phlow_phlowgard::{Event, Policy, ProposedAction, Trajectory};
use serde_json::{Value, json};

fn card_content() -> Value {
    json!({"name": "bloch", "tools": 19})
}

fn policy() -> Arc<Policy> {
    let text = format!(
        r#"
version = 1

[[tools]]
name = "census"
effects = ["census-read"]
verifies = [{{ kind = "count-matches", count = "member_count", items = "members" }}]

[[tools]]
name = "card"
verifies = [{{ kind = "content-digest", sha256 = "{}" }}]

[[tools]]
name = "status"
verifies = [{{ kind = "fields", fields = [
    {{ name = "status", type = "string" }},
    {{ name = "checks", type = "array" }},
    {{ name = "busy", type = "bool" }},
] }}]

[[tools]]
name = "release"
effects = ["released"]
requires = {{ attention = ["human-review"] }}
verifies = [{{ kind = "count-matches", count = "member_count", items = "members" }}]

[[tools]]
name = "plain"
effects = ["plain-read"]

[[authorities]]
name = "operator"
permits_tools = ["release"]
permits_attention = ["human-review"]
"#,
        content_digest(&card_content())
    );
    Arc::new(Policy::from_toml(&text).expect("battery policy loads"))
}

fn propose_ok(trajectory: &mut Trajectory, tool: &str) -> String {
    let action = ProposedAction::ToolCall {
        tool: tool.to_string(),
        args: json!({}),
    };
    let decision = trajectory.propose(&action).expect("propose");
    assert!(decision.is_allow(), "{decision:?}");
    decision.digest().to_string()
}

fn tool_results(trajectory: &Trajectory) -> Vec<&Event> {
    trajectory
        .events()
        .iter()
        .filter(|event| matches!(event, Event::ToolResult { .. }))
        .collect()
}

fn rejections(trajectory: &Trajectory) -> Vec<&Event> {
    trajectory
        .events()
        .iter()
        .filter(|event| matches!(event, Event::ToolResultRejected { .. }))
        .collect()
}

// ----------------------------------------------------------------
// Validation.

#[test]
fn count_matches_accepts_a_reconciled_census() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy.clone());
    let digest = propose_ok(&mut trajectory, "census");
    let content = json!({"member_count": 2, "members": ["bloch", "fathom"]});
    let recorded = trajectory
        .record_tool_result_with_content("census", &digest, &content)
        .expect("reconciled census records");
    assert_eq!(recorded, content_digest(&content));
    let results = tool_results(&trajectory);
    assert_eq!(results.len(), 1);
    let Event::ToolResult { content_digest, .. } = results[0] else {
        panic!("expected a ToolResult");
    };
    assert_eq!(content_digest.as_deref(), Some(recorded.as_str()));
    let folded = fold(&policy, trajectory.events()).expect("fold");
    assert!(folded.effects.contains("census-read"));
}

#[test]
fn digest_verifier_accepts_the_exact_content() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "card");
    let recorded = trajectory
        .record_tool_result_with_content("card", &digest, &card_content())
        .expect("the pinned card records");
    assert_eq!(recorded, content_digest(&card_content()));
    assert_eq!(tool_results(&trajectory).len(), 1);
    assert!(rejections(&trajectory).is_empty());
}

#[test]
fn fields_accepts_the_declared_shape() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "status");
    let content = json!({"status": "ok", "checks": [], "busy": false, "extra": 1});
    trajectory
        .record_tool_result_with_content("status", &digest, &content)
        .expect("a well-shaped status records");
    assert_eq!(tool_results(&trajectory).len(), 1);
}

#[test]
fn unverified_contract_records_as_before_but_binds_the_digest() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy.clone());
    let digest = propose_ok(&mut trajectory, "plain");
    let content = json!({"anything": [1, 2, 3]});
    trajectory
        .record_tool_result_with_content("plain", &digest, &content)
        .expect("an unverified contract records unchecked");
    let results = tool_results(&trajectory);
    let Event::ToolResult { content_digest, .. } = results[0] else {
        panic!("expected a ToolResult");
    };
    assert_eq!(
        content_digest.as_deref(),
        Some(content_digest_of(&content).as_str())
    );
    // The content-less recording is unchanged: no digest bound.
    let mut bare = Trajectory::new(policy);
    let digest = propose_ok(&mut bare, "plain");
    bare.record_tool_result("plain", &digest)
        .expect("content-less record");
    let results = tool_results(&bare);
    let Event::ToolResult { content_digest, .. } = results[0] else {
        panic!("expected a ToolResult");
    };
    assert_eq!(content_digest.as_deref(), None);
}

fn content_digest_of(content: &Value) -> String {
    content_digest(content)
}

#[test]
fn canonical_digest_ignores_key_order() {
    let a = json!({"a": 1, "b": {"x": [1, 2], "y": "s"}});
    let b = json!({"b": {"y": "s", "x": [1, 2]}, "a": 1});
    assert_eq!(content_digest(&a), content_digest(&b));
    let c = json!({"a": 1, "b": {"x": [1, 2], "y": "t"}});
    assert_ne!(content_digest(&a), content_digest(&c));
}

#[test]
fn policy_load_rejects_malformed_verifiers() {
    let cases = [
        // Digest too short.
        "verifies = [{ kind = \"content-digest\", sha256 = \"abc\" }]",
        // Digest not lowercase hex.
        "verifies = [{ kind = \"content-digest\", sha256 = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\" }]",
        // count and items the same field.
        "verifies = [{ kind = \"count-matches\", count = \"n\", items = \"n\" }]",
        // An empty fields list checks nothing; declaring it is a bug.
        "verifies = [{ kind = \"fields\", fields = [] }]",
        // A duplicate field name.
        "verifies = [{ kind = \"fields\", fields = [{ name = \"a\", type = \"string\" }, { name = \"a\", type = \"bool\" }] }]",
        // An unknown verifier kind.
        "verifies = [{ kind = \"vibes\" }]",
    ];
    for decl in cases {
        let text = format!("version = 1\n\n[[tools]]\nname = \"x\"\n{decl}\n");
        assert!(
            Policy::from_toml(&text).is_err(),
            "policy must refuse: {decl}"
        );
    }
}

// ----------------------------------------------------------------
// Adversarial.

#[test]
fn a_lying_count_is_rejected_and_joins_nothing() {
    // The gunsmith shape: a manifest whose declared count does
    // not reconcile with the collection it counts.
    let policy = policy();
    let mut trajectory = Trajectory::new(policy.clone());
    let digest = propose_ok(&mut trajectory, "census");
    let content = json!({"member_count": 45, "members": ["a", "b", "c"]});
    let error = trajectory
        .record_tool_result_with_content("census", &digest, &content)
        .expect_err("a lying count must not record");
    let VerifiedRecordError::Failed(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "count-matches");
    assert!(failure.expected.contains('3'), "{failure:?}");
    assert!(failure.received.contains("45"), "{failure:?}");
    assert_eq!(failure.content_digest, content_digest(&content));
    // Nothing joined, nothing recorded, one rejection attesting
    // the withheld content's digest.
    assert!(tool_results(&trajectory).is_empty());
    let folded = fold(&policy, trajectory.events()).expect("fold");
    assert!(!folded.effects.contains("census-read"));
    let rejected = rejections(&trajectory);
    assert_eq!(rejected.len(), 1);
    let Event::ToolResultRejected { content_digest, .. } = rejected[0] else {
        panic!("expected a ToolResultRejected");
    };
    assert_eq!(content_digest, &failure.content_digest);
}

#[test]
fn a_single_flipped_field_fails_the_digest() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "card");
    let moved = json!({"name": "bloch", "tools": 20});
    let error = trajectory
        .record_tool_result_with_content("card", &digest, &moved)
        .expect_err("moved bytes must not record");
    let VerifiedRecordError::Failed(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "content-digest");
    assert!(tool_results(&trajectory).is_empty());
}

#[test]
fn a_field_of_the_wrong_type_is_rejected() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "status");
    let content = json!({"status": "ok", "checks": "none", "busy": false});
    let error = trajectory
        .record_tool_result_with_content("status", &digest, &content)
        .expect_err("a wrong-typed field must not record");
    let VerifiedRecordError::Failed(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "fields");
    assert!(failure.expected.contains("checks"), "{failure:?}");
    assert!(failure.received.contains("string"), "{failure:?}");
}

#[test]
fn a_missing_field_is_rejected() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "status");
    let content = json!({"status": "ok", "checks": []});
    let error = trajectory
        .record_tool_result_with_content("status", &digest, &content)
        .expect_err("a missing field must not record");
    let VerifiedRecordError::Failed(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "fields");
    assert!(failure.received.contains("busy"), "{failure:?}");
}

#[test]
fn a_count_of_the_wrong_type_is_rejected() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let digest = propose_ok(&mut trajectory, "census");
    let content = json!({"member_count": "2", "members": ["a", "b"]});
    let error = trajectory
        .record_tool_result_with_content("census", &digest, &content)
        .expect_err("a string count must not record");
    let VerifiedRecordError::Failed(failure) = error else {
        panic!("expected a verification failure, got {error:?}");
    };
    assert_eq!(failure.check, "count-matches");
}

#[test]
fn a_rejected_result_does_not_consume_the_approval() {
    let policy = policy();
    let mut trajectory = Trajectory::new(policy);
    let release = ProposedAction::ToolCall {
        tool: "release".to_string(),
        args: json!({}),
    };
    let decision = trajectory.propose(&release).expect("propose");
    assert!(!decision.is_allow(), "attention mark holds the call");
    let digest = decision.digest().to_string();
    trajectory
        .record(Event::ApprovalGranted {
            authority: "operator".to_string(),
            digest: digest.clone(),
            marks: vec!["human-review".to_string()],
        })
        .expect("approval recorded");
    let decision = trajectory.propose(&release).expect("propose");
    assert!(decision.is_allow(), "the approval allows the call");
    // The executed call brings back a lying result: rejected,
    // and the approval is still live for the retry.
    let lying = json!({"member_count": 9, "members": []});
    let error = trajectory
        .record_tool_result_with_content("release", &digest, &lying)
        .expect_err("the lying result is rejected");
    assert!(matches!(error, VerifiedRecordError::Failed(_)));
    let decision = trajectory.propose(&release).expect("propose");
    assert!(
        decision.is_allow(),
        "the approval survives a rejected result: {decision:?}"
    );
    // An honest result spends it, exactly once.
    let honest = json!({"member_count": 1, "members": ["x"]});
    trajectory
        .record_tool_result_with_content("release", &digest, &honest)
        .expect("the honest result records");
    let decision = trajectory.propose(&release).expect("propose");
    assert!(
        !decision.is_allow(),
        "the spent approval no longer allows: {decision:?}"
    );
}
