//! MCP (Model Context Protocol) server and client for phlow.
//!
//! Two halves, one shape of rigour:
//!
//! * **Server** — [`McpServer`] is the era-free domain dispatch
//!   over an [`McpRuntime`]; [`PhlowHandler`] adapts it to rmcp;
//!   [`serve_stdio`] runs the modern era (2026-07-28 only) behind
//!   the byte-level admission guard in [`guard`]. The SDK types
//!   every message, so malformed input fails in the guard, never
//!   inside a handler. The Tasks extension (SEP-2663) lives in
//!   [`tasks`]: advertised to every client, effective only for
//!   clients that declare it back. The task-progress
//!   convention ([`progress`], `ai.qompass/task-progress`)
//!   rides on that surface the same way: advertised beside it,
//!   effective only for clients that negotiate it.
//! * **Client** — [`McpClient`] spawns a configured MCP server
//!   over stdio and calls its tools, likewise modern-only, on
//!   rmcp's client. With a responder installed it also answers
//!   `elicitation/create` under phlowgard governance
//!   ([`elicit`]). The tool host ([`client_host`]) registers
//!   the operator-configured servers from phlow-config and
//!   exposes their tools only through admission
//!   ([`client_admission`]), read policy ([`client_policy`]),
//!   and bounded projection ([`client_projection`]).
//!
//! The shared rigour: one frame-size bound enforced at both
//! edges, errors that name what failed and nothing more, and a
//! per-tool JSON-Schema dialect ([`schema`]) whose strictness is
//! documented where it lives. Tool result *text* still uses the
//! phlow-canonical JSON spelling ([`dumps`]) so era-independent
//! bytes survive the migration unchanged. Stdout carries *only*
//! protocol JSON on the server side.

pub mod app;
pub mod client;
pub mod client_admission;
pub mod client_host;
pub mod client_policy;
pub mod client_projection;
pub mod elicit;
pub mod error;
pub mod guard;
pub mod handler;
pub mod hybrid;
pub mod json_ascii;
pub mod lease;
pub mod passport;
pub mod progress;
pub mod protocol;
pub mod receipt;
pub mod schema;
pub mod server;
pub mod tasks;
pub mod trajectory;

pub use client::{
    ClientError, FRAME_BYTES_MAX, McpClient, McpServerConfig, load_profile, parse_profile,
};
pub use client_admission::{AdmissionError, AdmittedTool, admit, check_schema, wire_arguments};
pub use client_host::{HostError, McpToolHost};
pub use client_policy::{ReadAdmission, ReadScope, classify_read};
pub use client_projection::{ProjectedResult, ProjectionError};
pub use elicit::{
    DeclineResponder, ElicitationAnswer, ElicitationPresenter, ElicitationPrompt,
    ElicitationResponder, FormElicitation, GovernedResponder, PresenterOutcome, UrlElicitation,
    validate_form_content,
};
pub use error::{McpError, RuntimeError};
pub use guard::{GuardAction, classify};
pub use handler::{PhlowHandler, serve_stdio, serve_stdio_with_task_approval};
pub use hybrid::HybridGate;
pub use json_ascii::{DumpsError, dumps};
pub use lease::LeaseExport;
pub use passport::{
    AdvisoryInspector, Annotation, Claims, LABEL_BUNDLES, META_PASSPORT, META_PASSPORT_NONCE,
    PassportCall, PassportCeiling, PassportGate, bundle_tools, issue_token, verify_token,
    verifying_key_b64, verifying_key_from_b64,
};
pub use phlow_phlowgard::triple_record;
pub use phlow_phlowgard::triple_record::TripleRecorder;
pub use protocol::{
    CACHE_SCOPE, CACHE_TTL_MS, INSTRUCTIONS, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST,
    MAX_FRAME_BYTES, META_CLIENT_CAPABILITIES, META_CLIENT_INFO, META_PROTOCOL_VERSION,
    META_SERVER_INFO, METHOD_NOT_FOUND, MODERN_PROTOCOL_VERSION, PARSE_ERROR, SERVER_NAME,
    SERVER_VERSION, ToolSpec, rmcp_tool, rmcp_tools, tool_spec, tool_specs,
};
pub use receipt::{
    EXTENSION_ID as RECEIPT_EXTENSION_ID, EXTENSION_REVISION as RECEIPT_EXTENSION_REVISION,
    ReceiptIssuer, ReceiptVerifyingKeys, verify_receipt,
};
pub use schema::validate_arguments;
pub use server::{CallOutcome, FakeRuntime, McpRuntime, McpServer};
pub use tasks::{
    APPROVAL_INPUT_KEY, HeldCall, TASK_CAPABLE_TOOL, TASK_TTL_MS, TASKS_MAX, TaskStore,
    UpdateOutcome,
};
pub use trajectory::{TRAJECTORIES_MAX, TrajectoryGate};
