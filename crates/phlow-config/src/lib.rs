//! Validated operator configuration for the phlow agent runtime.
//!
//! Plain words: the operator's TOML file says where the workspace is, which
//! Ollama server to talk to, how hard the agent may work, and which named
//! checks verify its output. This crate reads that file, rejects anything
//! the schema does not define (including `trusted` and the legacy
//! `shell`/`plugins`/`self_improve` keys), enforces every numeric bound, and
//! hands back a [`FlowConfig`] whose fields can only be read, never mutated
//! back into an invalid state.
//!
//! Port of `flow/config.py`. Project configuration is never auto-discovered:
//! only an explicit `--config` path or `$XDG_CONFIG_HOME/phlow/config.toml`
//! (with a migration fallback to the legacy
//! `$XDG_CONFIG_HOME/flow/config.toml`) is loaded, and workspace-local
//! `config.toml`/`.phlow.toml`/`.flow.toml` files produce
//! warnings instead of configuration.
//!
//! # Bounds
//!
//! - [`load::CONFIG_FILE_BYTES_MAX`]: largest config file accepted.
//! - [`model::CHECKS_MAX`], [`model::CHECK_ARGV_MAX`],
//!   [`model::CHECK_NAME_CHARS_MAX`], [`model::CHECK_TIMEOUT_MS_MAX`]: check
//!   table limits.
//!
//! # Unsafe policy
//!
//! This crate forbids unsafe code outright.

#![forbid(unsafe_code)]

mod error;
mod graph;
mod graph_store;
mod load;
mod mcp;
mod model;

pub use error::ConfigError;
pub use graph::{
    Admission, Cardinality, DIGEST_HEX_CHARS, Edge, FOREIGN_GRAPH_BYTES_MAX, FOREIGN_SLOT_MAX,
    ForeignGraph, ForeignLink, ForeignNode, GRAPH_EDGES_MAX, GRAPH_ID_CHARS_MAX, GRAPH_NODES_MAX,
    GRAPH_PARAM_KEY_CHARS_MAX, GRAPH_PARAM_VALUE_CHARS_MAX, GRAPH_PARAMS_PER_NODE_MAX,
    GRAPH_PORT_NAME_CHARS_MAX, GRAPH_PORTS_PER_NODE_MAX, GraphDoc, GraphError, GraphNode,
    NodeAccount, NodeKind, PlanStep, PortSpec, PublishState, PublishedGraph, StalePolicy,
    TRANSLATION_ENTRIES_MAX, TRANSLATION_KIND_CHARS_MAX, TRANSLATION_REASON_CHARS_MAX, Translation,
    TranslationOutcome, TranslationReport, TranslationTable, translate,
};
pub use graph_store::{
    GRAPH_FILE_BYTES_MAX, GRAPH_FORMAT, GRAPH_FORMAT_VERSION, GraphStoreError, LoadedGraph,
    bundle_digest, load_graph, load_graph_document, save_graph,
};
pub use load::{CONFIG_FILE_BYTES_MAX, LoadOptions, load_config};
pub use mcp::{McpConfig, McpServerConfig, McpToolPolicy};
pub use model::{
    AGENT_MAX_CONTEXT_CHARS_MAX, AGENT_MAX_CONTEXT_CHARS_MIN, AGENT_MAX_CYCLES_MAX,
    AGENT_MAX_CYCLES_MIN, AGENT_MAX_ITERATIONS_MAX, AGENT_MAX_ITERATIONS_MIN,
    AGENT_MAX_TASK_CHARS_MAX, AGENT_MAX_TASK_CHARS_MIN, AGENT_MAX_TOOL_CALLS_MAX,
    AGENT_MAX_TOOL_CALLS_MIN, AgentConfig, CHECK_ARGV_MAX, CHECK_KINDS, CHECK_NAME_CHARS_MAX,
    CHECK_TIMEOUT_MS_DEFAULT, CHECK_TIMEOUT_MS_MAX, CHECK_TIMEOUT_MS_MIN, CHECKS_MAX,
    COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT, COMPACTION_MIN_CANDIDATE_STEPS_MAX,
    COMPACTION_MIN_SAVINGS_BYTES_DEFAULT, COMPACTION_MIN_SAVINGS_BYTES_MAX,
    COMPACTION_PRESSURE_THRESHOLD_DEFAULT, COMPACTION_WINDOW_BYTES_DEFAULT,
    COMPACTION_WINDOW_BYTES_MAX, COMPACTION_WINDOW_BYTES_MIN, CheckConfig, CheckKind,
    CompactionConfig, ContextConfig, FlowConfig, ModelRole, ModelsConfig,
    OLLAMA_CONTEXT_LENGTH_MAX, OLLAMA_CONTEXT_LENGTH_MIN, OLLAMA_TEMPERATURE_MAX,
    OLLAMA_TEMPERATURE_MIN, OLLAMA_TIMEOUT_SECS_MAX, OLLAMA_TIMEOUT_SECS_MIN, OllamaConfig,
    PREGATE_HIGH_THRESHOLD_DEFAULT, PREGATE_LOW_THRESHOLD_DEFAULT, PREGATE_MODEL_CHARS_MAX,
    PREGATE_SCORE_MAX, PREGATE_TIMEOUT_MS_DEFAULT, PREGATE_TIMEOUT_MS_MAX, PREGATE_TIMEOUT_MS_MIN,
    PreGateConfig, SPECIALIST_SOURCE_DIR_CHARS_MAX, SpecialistConfig, SpecialistsConfig,
};
