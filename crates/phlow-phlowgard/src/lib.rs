//! Flow security for phlow, in the OpenAPPA style.
//!
//! Plain words: every unit of work (a *trajectory*) carries a security
//! label — who may receive what it has touched (its **audience**) and
//! how much that material can be relied on (its **trust**). Reading
//! restricted data narrows the audience; reading unvetted data lowers
//! trust. Labels only ever get *more* restrictive: the label is defined
//! as a fold over an append-only event log, and the only combining
//! operation is the join (intersect audiences, take the lower trust),
//! so a downgrade is not an operation this crate can express.
//!
//! Before every tool call and every inter-agent or external message, a
//! **deterministic gate** answers one question from the policy and the
//! log alone: is this data allowed to go to this destination? No model
//! is consulted, no clock is read, no ambient state leaks in — the same
//! log and the same action always produce the same decision, which is
//! what makes the decision replayable and auditable. The gate sits
//! outside the agent loop; nothing model-visible can address it.
//!
//! A policy may also declare **step scopes** (`[[steps]]` in the
//! policy text): the tools each named workflow step may call. The
//! host runtime records step transitions in the log as it advances
//! the workflow; the fold derives the one active step, and the gate
//! refuses a call no active step's scope covers — a grant another
//! step holds cannot be spent here, and no approval clears a step
//! refusal. Policies without a step table behave exactly as
//! before: the bounding is opt-in per policy. (The
//! stepwise-least-privilege model, adapted from SnapClaw; see the
//! step-scope design record.)
//! A policy may also opt into the **label plane** (`[labels]` in
//! the policy text): every trajectory then folds a
//! [`carried::CarriedLabel`] beside its label — provenance,
//! capability, and a conservative taint floor — and `decide()`
//! intersects the label leg with the policy and step legs for
//! message-derived actions (R-REQ). A policy that does not opt
//! in behaves exactly as before. (The AGENTGUARD design record.)
//!
//! A block is not a dead end: it carries a machine-readable
//! [`RemedyPlan`] — sanitize and retry, ask an authority to approve
//! this one action (approvals never change the label), or run the step
//! in a disposable sub-agent trajectory so the parent's label stays
//! clean.
//!
//! # Bounds
//!
//! - [`EVENTS_MAX`]: most events in one trajectory log.
//! - The provenance bounds in [`provenance`] (corpus size,
//!   match floor, map size).
//! - [`READER_TOKENS_MAX`]: most tokens in one audience declaration.
//! - [`POLICY_TOOLS_MAX`]: most tool contracts in one policy.
//! - [`POLICY_STEPS_MAX`]: most step scopes in one policy.
//! - [`VERIFIERS_MAX`]: most result verifiers on one contract.
//! - [`VERIFIER_FIELDS_MAX`]: most fields in one `fields` verifier.
//! - [`PROVENANCE_SOURCES_MAX`]: most provenance sources a carried
//!   label records before truncation.
//! - [`LABELS_MAP_MAX`]: most entries in one `[labels]` map.
//! - [`TOKEN_BYTES_MAX`]: longest accepted reader/group/token string.
//! - [`MOUNTS_MAX`]: most mounts declared on one surface.
//! - [`ALLOWLIST_MAX`]: most entries in one mount allowlist.
//! - [`MOUNT_PATH_BYTES_MAX`]: longest accepted mount source/target.
//!
//! # Unsafe policy
//!
//! This crate forbids unsafe code outright.

#![forbid(unsafe_code)]

pub mod carried;
pub mod error;
pub mod event;
pub mod gate;
pub mod interceptor;
pub mod label;
pub mod policy;
pub mod provenance;
pub mod snapshot;
pub mod surface;
pub mod trajectory;
pub mod triple_record;
pub mod verify;

pub use error::FlowError;
pub use event::{Event, JoinSpec, ProposedAction};
pub use gate::{Decision, RemedyOption, RemedyPlan, action_digest, apply_sanitizer, decide};
pub use interceptor::{
    GATE_INTERCEPTOR_NAME, INTERCEPTORS_EXTENSION_ID, InterceptorDescriptor, InterceptorKind,
    InterceptorMode, MESSAGE_EVENT, MutationResult, Phase, SHADOWED_SPEC_REVISION, Severity,
    Suggestion, TOOLS_CALL_EVENT, ValidationMessage, ValidationResult, gate_descriptor,
    interceptors_list, mutation_result, sanitizer_descriptor, validation_result,
};
pub use label::{Label, LabelDelta, LabelSnapshot, ReaderSet};
pub use policy::{ArgProvenanceReq, FieldKind, FieldShape, Policy, ResultVerifier, StepScope};
pub use provenance::{
    ArgValueProvenance, CorpusEntry, PROVENANCE_ATTENTION_MARK, ProvenanceMap, SourceKind,
    SourceMatch, ValueClass, attention_marks, compute_provenance, excision_candidates,
    provenance_cleared,
};
pub use snapshot::{
    FoldCheckpoint, TrajectorySnapshot, export_snapshot, fold_checkpointed, seeded_trajectory,
    verify_snapshot,
};
pub use surface::{
    MountFlow, MountOrigin, ProbeEvidence, ProbeOutcome, SurfaceBind, SurfaceBlock,
    SurfaceDecision, SurfaceObservation, SurfacePass, SurfaceReason, SurfaceSpec, check_surface,
};
pub use trajectory::Trajectory;
pub use verify::{VerificationFailure, VerifiedRecordError, content_digest, verify_result};

/// Most events in one trajectory log. A trajectory that needs more
/// history than this is a new trajectory, not a longer log.
pub const EVENTS_MAX: usize = 10_000;

/// Most tokens in one audience declaration (a delta, a destination's
/// reader list, a group's member list).
pub const READER_TOKENS_MAX: usize = 256;

/// Most tool contracts in one policy.
pub const POLICY_TOOLS_MAX: usize = 512;

/// Most step scopes in one policy. A workflow that needs more
/// steps than this is several trajectories, not a longer table.
pub const POLICY_STEPS_MAX: usize = 64;

/// Most provenance sources a carried label records before the
/// set truncates (the AGENTGUARD design's
/// PROVENANCE_SOURCES_MAX). Truncation is recorded on the label
/// and costs floor standing — losing lineage evidence never
/// saves enforcement standing.
pub const PROVENANCE_SOURCES_MAX: usize = 32;

/// Most entries in one `[labels]` map (ceilings or priors).
pub const LABELS_MAP_MAX: usize = 64;

/// Longest accepted reader id, group name, or token string, in bytes.
pub const TOKEN_BYTES_MAX: usize = 128;

/// Most result verifiers declared on one tool contract. A
/// contract that needs more checks is censused in parts, not
/// waved through.
pub const VERIFIERS_MAX: usize = 16;

/// Most fields named by one `fields` result verifier.
pub const VERIFIER_FIELDS_MAX: usize = 32;

/// Most bind mounts declared on one surface. A surface that needs
/// more mounts than this is censused in parts, not waved through.
pub const MOUNTS_MAX: usize = 64;

/// Most entries in one surface mount allowlist.
pub const ALLOWLIST_MAX: usize = 256;

/// Longest accepted mount source or target path, in bytes.
pub const MOUNT_PATH_BYTES_MAX: usize = 512;

/// The reserved attention mark that denies a call outright. No
/// authority may permit it and no remedy is offered for a contract
/// that requires it (OpenAPPA's rule, adopted verbatim).
pub const ATTENTION_BLOCKED: &str = "blocked";
