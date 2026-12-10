//! SEP-2624 shadow-alignment scenarios: half validation (the
//! mapping carries what the gate decided), half adversarial (the
//! mapping invents nothing the gate did not decide — no phantom
//! suggestions, no fabricated mutation results, no softened
//! severities).

use phlow_phlowgard::LabelDelta;
use phlow_phlowgard::event::{Event, JoinSpec, ProposedAction};
use phlow_phlowgard::gate::Decision;
use phlow_phlowgard::interceptor::{
    InterceptorKind, Phase, Severity, gate_descriptor, interceptors_list, mutation_result,
    validation_result,
};
use phlow_phlowgard::{Policy, decide};
use serde_json::{Value, json};

const POLICY: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com", "dev@example.com"]

[[destinations]]
name = "external:world"
readers = ["public"]

[[tools]]
name = "send_email"
requires = { audience_contains = ["$recipient"] }

[[sanitizers]]
name = "redact"
tools = ["send_email"]
kind = "redact_fields"
fields = ["secret"]
result_delta = { audience = ["public"], trust = "trusted" }
"#;

fn policy() -> Policy {
    Policy::from_toml(POLICY).expect("fixture policy loads")
}

fn send_email(recipient: &str) -> ProposedAction {
    ProposedAction::ToolCall {
        tool: "send_email".to_string(),
        args: json!({ "recipient": recipient, "secret": "hunter2" }),
    }
}

/// A log whose received message joined the `self` audience into the
/// session label. An empty log decides from the top label (every
/// reader covered), so nothing audience-shaped can block against it;
/// after this join only op@example.com is covered, and a send to
/// dev@example.com blocks with the reader named.
fn narrowed_log() -> Vec<Event> {
    vec![Event::MessageReceived {
        from: "agent:a".to_string(),
        join: JoinSpec::Delta(LabelDelta::audience(&["self"])),
    }]
}

// ---------------------------------------------------------------------
// Validation: the mapping carries the gate's decisions faithfully.

#[test]
fn gate_descriptor_has_the_drafts_shape() {
    let descriptor = gate_descriptor();
    let wire = serde_json::to_value(&descriptor).expect("descriptor serializes");
    assert_eq!(wire["name"], "phlowgard");
    assert_eq!(wire["type"], "validation");
    assert_eq!(wire["failOpen"], false);
    assert_eq!(wire["mode"], "active");
    let hooks = wire["hooks"].as_array().expect("hooks is an array");
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0]["phase"], "request");
    let events: Vec<&str> = hooks[0]["events"]
        .as_array()
        .expect("events is an array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(events.contains(&"tools/call"), "events: {events:?}");
    assert!(events.contains(&"phlow/message"), "events: {events:?}");
}

#[test]
fn list_covers_gate_and_sanitizers_and_filters_by_event() {
    let policy = policy();
    let all = interceptors_list(&policy, None);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].kind, InterceptorKind::Validation);
    assert_eq!(all[1].name, "redact");
    assert_eq!(all[1].kind, InterceptorKind::Mutation);

    let on_tool_call = interceptors_list(&policy, Some("tools/call"));
    assert_eq!(on_tool_call.len(), 2);
    let on_resource_read = interceptors_list(&policy, Some("resources/read"));
    assert!(
        on_resource_read.is_empty(),
        "nothing in this policy hooks resources/read: {on_resource_read:?}"
    );
}

#[test]
fn allow_maps_to_valid_with_no_findings() {
    let policy = policy();
    let action = send_email("op@example.com");
    let decision = decide(&policy, &[], &action);
    assert!(matches!(decision, Decision::Allow(_)), "{decision:?}");
    let result = validation_result(&policy, &action, &decision);
    assert!(result.valid);
    assert_eq!(result.severity, None);
    assert!(result.messages.is_empty());
    assert!(result.suggestions.is_empty());
    assert_eq!(result.phase, Phase::Request);
    let info = result.info.expect("allow carries its digest");
    assert_eq!(info["digest"], decision.digest());
}

#[test]
fn mutation_result_reports_the_transform() {
    let policy = policy();
    let args = json!({ "recipient": "dev@example.com", "secret": "hunter2" });
    let result = mutation_result(&policy, "redact", &args).expect("sanitizer exists");
    assert!(result.modified);
    assert_eq!(result.payload["secret"], "[REDACTED]");
    assert_eq!(result.payload["recipient"], "dev@example.com");
    let wire = serde_json::to_value(&result).expect("result serializes");
    assert_eq!(wire["type"], "mutation");
    assert_eq!(wire["interceptor"], "redact");
}

// ---------------------------------------------------------------------
// Adversarial: the mapping invents nothing.

#[test]
fn block_maps_to_error_with_every_finding() {
    let policy = policy();
    let action = send_email("dev@example.com");
    let decision = decide(&policy, &narrowed_log(), &action);
    let Decision::Block(block) = &decision else {
        panic!("expected a block, got {decision:?}");
    };
    let result = validation_result(&policy, &action, &decision);
    assert!(!result.valid);
    assert_eq!(result.severity, Some(Severity::Error));
    assert_eq!(result.messages.len(), block.reasons.len());
    assert!(
        result
            .messages
            .iter()
            .all(|message| message.severity == Severity::Error),
        "no finding may be softened below error: {:?}",
        result.messages
    );
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.message.contains("dev@example.com")),
        "the uncovered reader is named: {:?}",
        result.messages
    );
    let wire = serde_json::to_value(&result).expect("result serializes");
    assert_eq!(wire["severity"], "error");
    assert_eq!(wire["valid"], false);
}

#[test]
fn block_suggestion_is_exactly_the_sanitized_payload() {
    let policy = policy();
    let action = send_email("dev@example.com");
    let ProposedAction::ToolCall { args, .. } = &action else {
        unreachable!();
    };
    let decision = decide(&policy, &narrowed_log(), &action);
    assert!(matches!(decision, Decision::Block(_)));
    let result = validation_result(&policy, &action, &decision);
    assert_eq!(result.suggestions.len(), 1);
    let suggestion = &result.suggestions[0];
    assert_eq!(suggestion.path, "params.arguments");
    let expected =
        phlow_phlowgard::apply_sanitizer(&policy, "redact", args).expect("sanitizer applies");
    assert_eq!(suggestion.value, expected);
    assert_eq!(suggestion.value["secret"], "[REDACTED]");
}

#[test]
fn block_without_a_sanitize_remedy_offers_no_suggestion() {
    let policy = policy();
    let action = ProposedAction::ToolCall {
        tool: "undeclared_tool".to_string(),
        args: json!({}),
    };
    let decision = decide(&policy, &[], &action);
    assert!(matches!(decision, Decision::Block(_)));
    let result = validation_result(&policy, &action, &decision);
    assert!(!result.valid);
    assert!(
        result.suggestions.is_empty(),
        "a block with no remedy must not grow a suggestion: {:?}",
        result.suggestions
    );
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.message.contains("undeclared_tool")),
        "the undeclared tool is named: {:?}",
        result.messages
    );
}

#[test]
fn mutation_result_for_an_unknown_sanitizer_fails_closed() {
    let policy = policy();
    let args = json!({ "secret": "hunter2" });
    assert!(
        mutation_result(&policy, "no_such_sanitizer", &args).is_err(),
        "an unknown sanitizer must error, never fabricate a result"
    );
}

#[test]
fn mutation_result_without_the_field_reports_unmodified() {
    let policy = policy();
    let args = json!({ "recipient": "dev@example.com" });
    let result = mutation_result(&policy, "redact", &args).expect("sanitizer exists");
    assert!(!result.modified);
    assert_eq!(result.payload, args);
}

#[test]
fn mapping_is_deterministic() {
    let policy = policy();
    let action = send_email("dev@example.com");
    let first = serde_json::to_string(&validation_result(
        &policy,
        &action,
        &decide(&policy, &[], &action),
    ))
    .expect("result serializes");
    let second = serde_json::to_string(&validation_result(
        &policy,
        &action,
        &decide(&policy, &[], &action),
    ))
    .expect("result serializes");
    assert_eq!(first, second);
}
