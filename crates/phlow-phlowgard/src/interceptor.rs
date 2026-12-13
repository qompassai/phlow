//! SEP-2624 (Interceptors) shadow alignment.
//!
//! Plain words: the Interceptors Working Group's draft (SEP-2624,
//! `experimental-ext-interceptors`) describes the shape this crate
//! already has — a deterministic gate sitting on tool calls that
//! validates (and, through sanitizers, transforms) before dispatch.
//! This module names that correspondence in the draft's own types so
//! the estate can re-check conformance if the draft reaches Beta.
//!
//! This is a *shadow*, not a dependency: nothing here implements the
//! draft's wire methods (`interceptors/list`, `interceptor/invoke`),
//! no descriptor is advertised on any wire, and no code path in
//! [`crate::gate`] consults this module. The draft is Experimental —
//! it may change or disappear without notice — so the alignment
//! lives entirely on our side: descriptor and result shapes that
//! mirror the draft's, pure mapping functions from the gate's real
//! decisions onto them, and the conformance note at
//! `INTERCEPTORS-CONFORMANCE.md` in this crate, which records the
//! pinned revision and every known divergence.
//!
//! The mapping is deliberately lossless about the gate and honest
//! about the gaps:
//!
//! - [`Decision`](crate::gate::Decision) maps onto the draft's
//!   `ValidationResult`: an allow is `valid: true`; a block is
//!   `valid: false` at severity `error` (the gate has no warn/info
//!   tier — every failure it reports is blocking, by design).
//! - A block's sanitize remedies map onto the draft's
//!   `suggestions`: the corrected arguments, computed with
//!   [`apply_sanitizer`](crate::gate::apply_sanitizer). Approval and
//!   isolation remedies have no draft counterpart; they are named in
//!   the result's `info` object, the draft's own escape hatch.
//! - [`apply_sanitizer`](crate::gate::apply_sanitizer) maps onto the
//!   draft's `MutationResult` through [`mutation_result`]. The
//!   execution model differs — sanitizers are armed by the log and
//!   applied at re-decision, never chained in-flight by priority —
//!   and the conformance note records that divergence rather than
//!   papering over it.

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::FlowError;
use crate::event::ProposedAction;
use crate::gate::{Decision, RemedyOption, apply_sanitizer};
use crate::policy::{Policy, Sanitizer, SanitizerKind};

/// The draft's capability-negotiation namespace for interceptors.
pub const INTERCEPTORS_EXTENSION_ID: &str = "io.modelcontextprotocol/interceptors";

/// The `experimental-ext-interceptors` revision this shadow was
/// written against (the repository HEAD when the alignment was
/// made). The draft is Experimental; if it moves, the conformance
/// note — not this code — is re-checked first.
pub const SHADOWED_SPEC_REVISION: &str = "b488d14e34564dbe4e325632bd73d5f29b25af78";

/// The draft's lifecycle event for a tool invocation.
pub const TOOLS_CALL_EVENT: &str = "tools/call";

/// The estate's second intercepted operation. The draft's event list
/// is not exhaustive and custom events follow the
/// `namespace/operation` convention; an inter-agent or external
/// message presented to [`decide`](crate::gate::decide) is ours.
pub const MESSAGE_EVENT: &str = "phlow/message";

/// The name the gate's validator descriptor carries (the draft's
/// `interceptor` field on every result).
pub const GATE_INTERCEPTOR_NAME: &str = "phlowgard";

/// Which side of an operation an interceptor runs on (the draft's
/// `phase`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// The operation is on its way in.
    Request,
    /// The operation's result is on its way back.
    Response,
}

/// The draft's two interceptor kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InterceptorKind {
    /// Inspects and returns a decision; never modifies the payload.
    Validation,
    /// Transforms the payload and returns the modified form.
    Mutation,
}

/// The draft's execution mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InterceptorMode {
    /// Blocking / transforming behaviour.
    Active,
    /// Non-blocking: log violations (validators) or compute shadow
    /// transformations (mutators) without applying them.
    Audit,
}

/// One hook entry: a set of lifecycle events at a single phase.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Hook {
    /// Lifecycle events this entry covers.
    pub events: Vec<String>,
    /// The phase those events trigger at.
    pub phase: Phase,
}

/// An interceptor descriptor, mirroring the draft's `Interceptor`
/// (the `interceptors/list` entry shape). Optional fields the estate
/// has no value for are omitted, never fabricated.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InterceptorDescriptor {
    /// Unique interceptor name.
    pub name: String,
    /// The interceptor's own version, when it carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Validation or mutation.
    #[serde(rename = "type")]
    pub kind: InterceptorKind,
    /// Events and phases that trigger this interceptor.
    pub hooks: Vec<Hook>,
    /// Execution mode (the draft's default is `active`).
    pub mode: InterceptorMode,
    /// Failure routing: `false` is fail-closed (the draft's
    /// default, and the gate's only setting).
    #[serde(rename = "failOpen")]
    pub fail_open: bool,
}

/// The draft's graduated validation severity. The gate only ever
/// produces `Error` — see the module docs — but the vocabulary is
/// the draft's, whole.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Informational; never blocks.
    Info,
    /// A warning; never blocks.
    Warn,
    /// A failure; blocks.
    Error,
}

/// One finding in a validation result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ValidationMessage {
    /// JSON path to the offending field, when the finding is
    /// field-local.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The finding, in plain words.
    pub message: String,
    /// How severe the finding is.
    pub severity: Severity,
}

/// A suggested correction in a validation result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Suggestion {
    /// JSON path the correction applies to.
    pub path: String,
    /// The corrected value.
    pub value: Value,
}

/// The draft's `ValidationResult`, as produced by
/// [`validation_result`]. `durationMs` is intentionally absent:
/// [`decide`](crate::gate::decide) reads no clock, so any duration
/// would be fabricated. The draft's reserved `signature` field is
/// likewise absent; signed decision evidence is a separate estate
/// mechanism (see the conformance note).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ValidationResult {
    /// Name of the interceptor that produced this result.
    pub interceptor: String,
    /// Always `validation` for this shape.
    #[serde(rename = "type")]
    pub kind: InterceptorKind,
    /// The phase the decision ran at.
    pub phase: Phase,
    /// Interceptor-specific data (the draft's escape hatch): the
    /// decided action's digest, and the estate remedy kinds the
    /// draft has no shape for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<Value>,
    /// The overall outcome.
    pub valid: bool,
    /// The blocking severity, present on a block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    /// Every finding, in the gate's check order.
    pub messages: Vec<ValidationMessage>,
    /// Suggested corrections (sanitized payloads), when a sanitize
    /// remedy applies.
    pub suggestions: Vec<Suggestion>,
}

/// The draft's `MutationResult`, as produced by [`mutation_result`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MutationResult {
    /// Name of the sanitizer that produced this result.
    pub interceptor: String,
    /// Always `mutation` for this shape.
    #[serde(rename = "type")]
    pub kind: InterceptorKind,
    /// The phase the transform applies at.
    pub phase: Phase,
    /// Sanitizer-specific data: which transform ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<Value>,
    /// Whether the payload actually changed.
    pub modified: bool,
    /// The transformed payload (or the original, unmodified).
    pub payload: Value,
}

/// The gate's own descriptor: one validation interceptor over tool
/// calls and messages, request phase, active, fail-closed.
pub fn gate_descriptor() -> InterceptorDescriptor {
    InterceptorDescriptor {
        name: GATE_INTERCEPTOR_NAME.to_string(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        description: Some(
            "Deterministic flow-security gate: decides from policy and the \
             trajectory log alone whether a tool call or message may proceed."
                .to_string(),
        ),
        kind: InterceptorKind::Validation,
        hooks: vec![Hook {
            events: vec![TOOLS_CALL_EVENT.to_string(), MESSAGE_EVENT.to_string()],
            phase: Phase::Request,
        }],
        mode: InterceptorMode::Active,
        fail_open: false,
    }
}

/// One policy sanitizer's descriptor: a mutation interceptor over
/// tool calls, request phase, active, fail-closed. The draft orders
/// mutators by `priorityHint`; the estate applies at most one armed
/// sanitizer per decision, so no hint is declared (the draft's
/// default, 0, applies) — a recorded divergence, not an oversight.
pub fn sanitizer_descriptor(sanitizer: &Sanitizer) -> InterceptorDescriptor {
    InterceptorDescriptor {
        name: sanitizer.name.clone(),
        version: None,
        description: Some(
            match sanitizer.kind {
                SanitizerKind::RedactFields => {
                    "Replaces the named argument fields' values with [REDACTED]."
                }
                SanitizerKind::DropParts => {
                    "Drops every non-text part from the payload's parts array."
                }
            }
            .to_string(),
        ),
        kind: InterceptorKind::Mutation,
        hooks: vec![Hook {
            events: vec![TOOLS_CALL_EVENT.to_string()],
            phase: Phase::Request,
        }],
        mode: InterceptorMode::Active,
        fail_open: false,
    }
}

/// The shadow of the draft's `interceptors/list`: the gate's
/// descriptor plus one per sanitizer the policy declares, in
/// declaration order. `event` applies the draft's optional filter —
/// only descriptors hooking that event (or the `*` wildcard) are
/// returned.
pub fn interceptors_list(policy: &Policy, event: Option<&str>) -> Vec<InterceptorDescriptor> {
    let mut descriptors = vec![gate_descriptor()];
    descriptors.extend(policy.sanitizers().iter().map(sanitizer_descriptor));
    if let Some(event) = event {
        descriptors.retain(|descriptor| {
            descriptor.hooks.iter().any(|hook| {
                hook.events
                    .iter()
                    .any(|hooked| hooked == event || hooked == "*")
            })
        });
    }
    descriptors
}

/// Map a gate [`Decision`] onto the draft's `ValidationResult`.
///
/// An allow is `valid: true` with no findings. A block is
/// `valid: false` at severity `error`, one message per failing
/// check in check order, and one suggestion per sanitize remedy
/// (the corrected arguments, computed with
/// [`apply_sanitizer`]). Approval and isolation remedies ride in
/// `info.remedies`; the action digest rides in `info.digest`.
pub fn validation_result(
    policy: &Policy,
    action: &ProposedAction,
    decision: &Decision,
) -> ValidationResult {
    match decision {
        Decision::Allow(info) => {
            let mut detail = json!({ "digest": info.digest });
            if let Some(authority) = &info.via_approval {
                detail["via_approval"] = json!(authority);
            }
            ValidationResult {
                interceptor: GATE_INTERCEPTOR_NAME.to_string(),
                kind: InterceptorKind::Validation,
                phase: Phase::Request,
                info: Some(detail),
                valid: true,
                severity: None,
                messages: Vec::new(),
                suggestions: Vec::new(),
            }
        }
        Decision::Block(info) => {
            let messages = info
                .reasons
                .iter()
                .map(|reason| ValidationMessage {
                    path: reason_path(reason),
                    message: reason_message(reason),
                    severity: Severity::Error,
                })
                .collect();
            let mut suggestions = Vec::new();
            let mut remedy_kinds = Vec::new();
            for option in &info.remedies.options {
                match option {
                    RemedyOption::Sanitize { name, .. } => {
                        remedy_kinds.push(json!(format!("sanitize:{name}")));
                        if let ProposedAction::ToolCall { args, .. } = action
                            && let Ok(sanitized) = apply_sanitizer(policy, name, args)
                        {
                            suggestions.push(Suggestion {
                                path: "params.arguments".to_string(),
                                value: sanitized,
                            });
                        }
                    }
                    RemedyOption::RequestApproval { authority, .. } => {
                        remedy_kinds.push(json!(format!("request_approval:{authority}")));
                    }
                    RemedyOption::Isolate => {
                        remedy_kinds.push(json!("isolate"));
                    }
                }
            }
            ValidationResult {
                interceptor: GATE_INTERCEPTOR_NAME.to_string(),
                kind: InterceptorKind::Validation,
                phase: Phase::Request,
                info: Some(json!({ "digest": info.digest, "remedies": remedy_kinds })),
                valid: false,
                severity: Some(Severity::Error),
                messages,
                suggestions,
            }
        }
    }
}

/// Map one sanitizer application onto the draft's `MutationResult`:
/// the transform [`apply_sanitizer`] performs, reported in the
/// draft's shape. `modified` is computed, never assumed — a
/// sanitizer whose fields are absent from the payload reports the
/// payload unchanged.
///
/// # Errors
///
/// [`FlowError::UnknownName`] if the policy declares no sanitizer
/// by that name (fail closed: no result is fabricated).
pub fn mutation_result(
    policy: &Policy,
    name: &str,
    args: &Value,
) -> Result<MutationResult, FlowError> {
    let sanitizer = policy
        .sanitizer_named(name)
        .ok_or_else(|| FlowError::UnknownName(name.to_string()))?;
    let kind = match sanitizer.kind {
        SanitizerKind::RedactFields => "redact_fields",
        SanitizerKind::DropParts => "drop_parts",
    };
    let payload = apply_sanitizer(policy, name, args)?;
    Ok(MutationResult {
        interceptor: name.to_string(),
        kind: InterceptorKind::Mutation,
        phase: Phase::Request,
        info: Some(json!({ "sanitizer_kind": kind })),
        modified: payload != *args,
        payload,
    })
}

/// The one block reason that names a concrete payload field:
/// an unresolvable `$argument` placeholder lives at that argument.
fn reason_path(reason: &crate::gate::BlockReason) -> Option<String> {
    match reason {
        crate::gate::BlockReason::AudienceUnresolvable { placeholder } => {
            Some(format!("params.arguments.{placeholder}"))
        }
        _ => None,
    }
}

/// A failing check in plain words — the same sentences the wire
/// refusal carries, so the shadow result and the live refusal never
/// tell two stories about one block.
fn reason_message(reason: &crate::gate::BlockReason) -> String {
    use crate::gate::BlockReason;
    match reason {
        BlockReason::NoContract { tool } => {
            format!("no policy contract for tool {tool}")
        }
        BlockReason::NoDestination { destination } => {
            format!("destination {destination} is not declared in policy")
        }
        BlockReason::AudienceMissing { readers } => {
            format!(
                "the session label's audience does not cover: {}",
                readers.join(", ")
            )
        }
        BlockReason::AudienceUnresolvable { placeholder } => {
            format!("argument ${placeholder} cannot be resolved to a reader")
        }
        BlockReason::TrustTooLow { have, need } => {
            format!("the session label's trust is {have}, the call requires {need}")
        }
        BlockReason::EffectsMissing { effects } => {
            format!("the session has not recorded: {}", effects.join(", "))
        }
        BlockReason::EffectsExcluded { effects } => {
            format!("the session has already recorded: {}", effects.join(", "))
        }
        BlockReason::AttentionRequired { marks } => {
            format!("attention required: {}", marks.join(", "))
        }
        BlockReason::NoActiveStep { tool } => {
            format!("no workflow step is active; tool {tool} cannot run outside a step")
        }
        BlockReason::StepScopeDenied { step, tool } => {
            format!("tool {tool} is outside the active step {step}'s scope")
        }
        BlockReason::CapabilityDenied { missing } => {
            format!(
                "the carried label does not hold the required capabilities: {}",
                missing.join(", ")
            )
        }
        BlockReason::TaintFloorExceeded {
            have,
            ceiling,
            effect_class,
        } => {
            format!(
                "the deriving lineage's taint floor is {have}, reaching the {ceiling} ceiling for {effect_class} actions"
            )
        }
        BlockReason::PolicyMismatch { detail } => detail.clone(),
    }
}
