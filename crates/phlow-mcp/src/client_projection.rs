//! Bounded, redacted output for model insertion and report
//! retention (ported from the P1a boundary). Completeness
//! describes this projection, never verification of LSP
//! freshness. Raw SDK content, commands, action handles, edits
//! and metadata never escape.
//!
//! Adapted from the seat version in two named places: the
//! server name is a parameter (the seat hardcoded its one
//! theodolite registration), and the error view omits the
//! cleanup fields — those belonged to the seat's own process
//! supervisor, which main's [`crate::McpClient`] superseded
//! (the client owns teardown now).

use std::fmt;

use phlow_llm::redact_credentials;
use rmcp::model::{CallToolResult, ContentBlock, ResultType};
use serde_json::{Value, json};

/// Largest model-facing view, serialized.
const MODEL_BYTES_MAX: usize = 8 * 1024;
/// Largest report-facing view, serialized.
const REPORT_BYTES_MAX: usize = 1024;
/// Wrapper headroom reserved inside the model cap.
const WRAPPER_RESERVE_BYTES: usize = 1024;
/// Longest content preview, in lines.
const CONTENT_LINES_MAX: usize = 120;
/// Longest code-action summary list before popping to fit.
const ACTIONS_MAX: usize = 100;
/// Longest action title, in bytes.
const TITLE_BYTES_MAX: usize = 256;
/// Longest action kind, in bytes.
const KIND_BYTES_MAX: usize = 64;
/// Preview shrink attempts before refusing.
const FIT_ATTEMPTS_MAX: usize = 4;

/// Why a result was refused instead of projected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionError {
    /// The result is oversized, malformed, or wrongly shaped.
    Rejected,
    /// The server reported the tool call itself failed.
    ToolError,
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProjectionError::Rejected => write!(f, "MCP tool result refused by projection"),
            ProjectionError::ToolError => write!(f, "MCP tool call failed"),
        }
    }
}

impl std::error::Error for ProjectionError {}

/// Only these bounded views are public; no raw SDK result or
/// actionable payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedResult {
    model: Value,
    report: Value,
}

impl ProjectedResult {
    /// <=8 KiB including JSON escaping and wrapper; <=120
    /// preview content lines. `verification=unverified` is
    /// deliberate, even for a complete empty result.
    pub fn model(&self) -> &Value {
        &self.model
    }

    /// <=1 KiB of metadata only: no raw content, preview, edit
    /// or command.
    pub fn report(&self) -> &Value {
        &self.report
    }
}

/// Project one call result for the server named `server`.
pub(crate) fn project(
    server: &str,
    name: &str,
    result: CallToolResult,
    call_id: u16,
    generation: u8,
    received_bytes: usize,
) -> Result<ProjectedResult, ProjectionError> {
    if received_bytes == 0 || received_bytes > MODEL_BYTES_MAX {
        return Err(ProjectionError::Rejected);
    }
    if result.is_error == Some(true) {
        return Err(ProjectionError::ToolError);
    }
    if result.result_type != Some(ResultType::COMPLETE) {
        return Err(ProjectionError::Rejected);
    }
    let text = content_text(&result)?;
    let mut model = json!({"server":server,"tool":name,"call_id":call_id,
        "generation":generation,"status":"ok","is_error":false,"outcome_unknown":false,"complete":true,
        "truncated":false,"verification":"unverified","received_bytes":received_bytes,
        "retained_bytes":0,"original_lines":text.lines().count(),"omitted_count":null});
    if name == "code_actions" {
        let body = match result.structured_content {
            Some(body) => body,
            None => serde_json::from_str(&text).map_err(|_| ProjectionError::Rejected)?,
        };
        actions(&mut model, &body)?;
    } else {
        let text = if let Some(body) = result.structured_content {
            serde_json::to_string(&body).map_err(|_| ProjectionError::Rejected)?
        } else {
            text
        };
        let text = redact_credentials(&text);
        let preview: String = text.split_inclusive('\n').take(CONTENT_LINES_MAX).collect();
        let retained = prefix(&preview, MODEL_BYTES_MAX - WRAPPER_RESERVE_BYTES);
        model["original_lines"] = json!(text.lines().count());
        model["preview_kind"] = json!("prefix_preview");
        model["preview"] = json!(retained);
        if retained.len() != text.len() {
            mark_truncated(&mut model);
        }
        fit_preview(&mut model)?;
    }
    let mut report = model.clone();
    let object = report.as_object_mut().expect("host-built object");
    object.remove("preview");
    object.remove("actions");
    if encoded_len(&model)? > MODEL_BYTES_MAX || encoded_len(&report)? > REPORT_BYTES_MAX {
        return Err(ProjectionError::Rejected);
    }
    Ok(ProjectedResult { model, report })
}

/// Build the two views for a call that failed before projection.
/// Both views are the same metadata envelope; no payload.
pub(crate) fn error_views(
    server: &str,
    code: &str,
    outcome_unknown: bool,
) -> ProjectedResult {
    let metadata = json!({"server":server,"tool":null,"call_id":null,"generation":null,
        "status":"error","is_error":true,"code":code,"complete":false,
        "truncated":false,"verification":"unverified","received_bytes":null,
        "retained_bytes":0,"original_lines":null,"omitted_count":null,
        "outcome_unknown":outcome_unknown});
    ProjectedResult {
        model: metadata.clone(),
        report: metadata,
    }
}

fn content_text(result: &CallToolResult) -> Result<String, ProjectionError> {
    let mut text = String::new();
    for content in &result.content {
        let ContentBlock::Text(content) = content else {
            return Err(ProjectionError::Rejected);
        };
        let separator = usize::from(!text.is_empty());
        // The transport caps the whole incoming tool frame at
        // 8 KiB. Keep this check too, so future internal callers
        // cannot weaken allocation bounds.
        let remaining = MODEL_BYTES_MAX
            .checked_sub(text.len() + separator)
            .ok_or(ProjectionError::Rejected)?;
        if content.text.len() > remaining {
            return Err(ProjectionError::Rejected);
        }
        if separator != 0 {
            text.push('\n');
        }
        text.push_str(&content.text);
    }
    Ok(text)
}

fn actions(model: &mut Value, body: &Value) -> Result<(), ProjectionError> {
    let source = body["actions"]
        .as_array()
        .ok_or(ProjectionError::Rejected)?;
    if body
        .get("count")
        .is_some_and(|count| count.as_u64() != u64::try_from(source.len()).ok())
    {
        return Err(ProjectionError::Rejected);
    }
    let mut summaries = Vec::new();
    let mut clipped = false;
    for action in source.iter().take(ACTIONS_MAX) {
        if ["has_edit", "has_command"]
            .iter()
            .any(|key| action.get(key).is_some_and(|v| !v.is_boolean()))
        {
            return Err(ProjectionError::Rejected);
        }
        let title = action["title"].as_str().ok_or(ProjectionError::Rejected)?;
        let kind = action
            .get("kind")
            .map_or(Ok(""), |kind| kind.as_str().ok_or(ProjectionError::Rejected))?;
        let title = redact_credentials(title).replace(['\n', '\r'], " ");
        let kind = redact_credentials(kind).replace(['\n', '\r'], " ");
        let short_title = prefix(&title, TITLE_BYTES_MAX);
        let short_kind = prefix(&kind, KIND_BYTES_MAX);
        clipped |= short_title.len() != title.len() || short_kind.len() != kind.len();
        summaries.push(json!({"title":short_title,"kind":short_kind,
            "has_edit":action["has_edit"] == true || action.get("edit").is_some_and(|v| !v.is_null()),
            "has_command":action["has_command"] == true || action.get("command").is_some_and(|v| !v.is_null())}));
    }
    model["actions"] = json!(summaries);
    model["original_lines"] = Value::Null;
    model["summary_count"] = json!(source.len());
    for _ in 0..=ACTIONS_MAX {
        let retained = model["actions"].as_array().expect("host-built array").len();
        model["omitted_count"] = json!(source.len() - retained);
        model["retained_bytes"] = json!(encoded_len(&model["actions"])?);
        if clipped || retained != source.len() {
            mark_truncated(model);
        }
        if encoded_len(model)? <= MODEL_BYTES_MAX {
            return Ok(());
        }
        model["actions"]
            .as_array_mut()
            .expect("host-built array")
            .pop();
    }
    Err(ProjectionError::Rejected)
}

fn fit_preview(model: &mut Value) -> Result<(), ProjectionError> {
    for _ in 0..FIT_ATTEMPTS_MAX {
        let preview = model["preview"].as_str().expect("host-built text");
        model["retained_bytes"] = json!(preview.len());
        let bytes = encoded_len(model)?;
        if bytes <= MODEL_BYTES_MAX {
            return Ok(());
        }
        let preview = model["preview"].as_str().expect("host-built text");
        let end = preview
            .len()
            .saturating_sub(bytes - MODEL_BYTES_MAX + WRAPPER_RESERVE_BYTES);
        let shortened = prefix(preview, end).to_owned();
        model["preview"] = json!(shortened);
        mark_truncated(model);
    }
    Err(ProjectionError::Rejected)
}

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    // At most three steps: UTF-8 code points are at most four bytes.
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn mark_truncated(model: &mut Value) {
    model["truncated"] = json!(true);
    model["complete"] = json!(false);
    model["narrowing"] = json!("Narrow by path; omitted scope is unverified.");
}

fn encoded_len(value: &Value) -> Result<usize, ProjectionError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| ProjectionError::Rejected)
}

#[cfg(test)]
#[path = "client_projection_tests.rs"]
mod tests;
