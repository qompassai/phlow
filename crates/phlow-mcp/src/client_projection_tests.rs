use super::{CONTENT_LINES_MAX, MODEL_BYTES_MAX, REPORT_BYTES_MAX, error_views, project};
use crate::client_projection::ProjectionError;
use rmcp::model::{CallToolResult, ContentBlock, ImageContent};
use serde_json::json;

fn text(value: &str) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(value)])
}

#[test]
fn complete_text_has_honest_unverified_metadata_and_no_report_payload() {
    let views = project("theodolite", "diagnostics", text("one\ntwo"), 7, 1, 200).unwrap();
    assert_eq!(views.model()["complete"], true);
    assert_eq!(views.model()["truncated"], false);
    assert_eq!(views.model()["verification"], "unverified");
    assert_eq!(views.model()["preview"], "one\ntwo");
    assert_eq!(views.model()["original_lines"], 2);
    assert_eq!(views.model()["received_bytes"], 200);
    assert_eq!(views.report()["call_id"], 7);
    assert!(views.report().get("preview").is_none());
    assert!(serde_json::to_vec(views.report()).unwrap().len() <= REPORT_BYTES_MAX);
}

#[test]
fn exact_line_limit_preserves_the_complete_prefix() {
    let input = "line\n".repeat(CONTENT_LINES_MAX);
    let views = project("theodolite", "diagnostics", text(&input), 1, 1, 1000).unwrap();
    assert_eq!(views.model()["complete"], true);
    assert_eq!(views.model()["original_lines"], CONTENT_LINES_MAX);
    assert_eq!(views.model()["preview"], input);
}

#[test]
fn action_summary_keeps_titles_kinds_and_payload_presence_only() {
    let body = json!({"count":2,"actions":[{"title":"Fix","kind":"quickfix","has_edit":true,"has_command":false},
        {"title":"Inspect","kind":"","has_edit":false,"has_command":true}]});
    let views = project(
        "theodolite",
        "code_actions",
        text(&body.to_string()),
        2,
        1,
        500,
    )
    .unwrap();
    assert_eq!(views.model()["actions"].as_array().unwrap().len(), 2);
    assert_eq!(views.model()["complete"], true);
    assert_eq!(views.model()["omitted_count"], 0);
    assert_eq!(views.model()["actions"][0]["title"], "Fix");
    assert_eq!(views.model()["actions"][1]["has_command"], true);
    assert!(views.report().get("actions").is_none());
    let mut structured = text("ignored payload fields");
    structured.structured_content = Some(body);
    let structured = project("theodolite", "code_actions", structured, 2, 1, 500).unwrap();
    assert_eq!(structured.model()["actions"], views.model()["actions"]);
}

#[test]
fn error_views_carry_the_same_metadata_for_model_and_report() {
    let views = error_views("theodolite", "mcp_timeout", true);
    assert_eq!(views.model(), views.report());
    assert_eq!(views.model()["code"], "mcp_timeout");
    assert_eq!(views.model()["is_error"], true);
    assert_eq!(views.model()["complete"], false);
    assert_eq!(views.model()["outcome_unknown"], true);
}

#[test]
fn escaping_unicode_and_line_overflow_cannot_exceed_the_model_cap() {
    for input in [
        "\0\"🦀".repeat(1000),
        "line\n".repeat(CONTENT_LINES_MAX + 1),
    ] {
        let views = project("theodolite", "diagnostics", text(&input), 1, 1, 8192).unwrap();
        assert!(serde_json::to_vec(views.model()).unwrap().len() <= MODEL_BYTES_MAX);
        let retained = views.model()["preview"].as_str().unwrap();
        assert!(input.starts_with(retained));
        assert!(retained.lines().count() <= CONTENT_LINES_MAX);
        assert_eq!(views.model()["truncated"], true);
        assert_eq!(views.model()["complete"], false);
    }
}

#[test]
fn action_payload_handle_and_credential_canaries_never_escape() {
    let body = json!({"count":1,"actions":[{"title":"Fix sk-test-0123456789abcdefghij","kind":"quickfix",
        "edit":{"changes":"private-edit-canary"},"command":{"command":"private-command-canary"},
        "data":"private-data-canary","handle":"private-handle-canary"}]});
    let views = project(
        "theodolite",
        "code_actions",
        text(&body.to_string()),
        1,
        1,
        800,
    )
    .unwrap();
    let both = format!("{}{}", views.model(), views.report());
    for forbidden in [
        "private-edit-canary",
        "private-command-canary",
        "private-data-canary",
        "private-handle-canary",
        "sk-test-0123456789abcdefghij",
    ] {
        assert!(!both.contains(forbidden));
    }
    let ordinary = project(
        "theodolite",
        "diagnostics",
        text("sk-test-0123456789abcdefghij"),
        1,
        1,
        100,
    )
    .unwrap();
    assert_eq!(ordinary.model()["preview"], "[REDACTED]");
    assert_eq!(views.model()["actions"][0]["has_edit"], true);
    assert_eq!(views.model()["actions"][0]["has_command"], true);
    assert!(
        views.model()["actions"][0]["title"]
            .as_str()
            .unwrap()
            .contains("[REDACTED]")
    );
}

#[test]
fn unsupported_content_is_an_explicit_failure() {
    let input = CallToolResult::success(vec![ContentBlock::Image(ImageContent::new(
        "abc",
        "image/png",
    ))]);
    let error = project("theodolite", "diagnostics", input, 1, 1, 100).unwrap_err();
    assert_eq!(error, ProjectionError::Rejected);
    assert_eq!(
        project(
            "theodolite",
            "diagnostics",
            CallToolResult::error(vec![ContentBlock::text("server error")]),
            1,
            1,
            100
        )
        .unwrap_err(),
        ProjectionError::ToolError
    );
}

#[test]
fn malformed_actions_and_inconsistent_counts_fail_closed() {
    for body in [
        json!({"count":5,"actions":[]}),
        json!({"actions":[{"title":42}]}),
        json!({"actions":"not a list"}),
        json!({"actions":[{"title":"Fix","has_edit":"yes"}]}),
    ] {
        assert_eq!(
            project(
                "theodolite",
                "code_actions",
                text(&body.to_string()),
                1,
                1,
                100
            )
            .unwrap_err(),
            ProjectionError::Rejected
        );
    }
}
