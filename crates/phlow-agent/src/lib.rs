//! The agent layer: bounded conversation context, the orchestrator, and the
//! SQLite FTS5 memory store. Mirrors `flow/agent/`.
//!
//! The orchestrator drives [`phlow_runtime::Runtime`]; it never bypasses the
//! runtime's budgets, containment, or host verification.

#![forbid(unsafe_code)]

pub mod best_of_n;
pub mod context;
pub mod memory;
pub mod orchestrator;
pub mod solpi;
pub mod system1;

pub use best_of_n::{
    ScoredCandidate, SelectionError, SelectionReport, Trajectory, Verification, best_of_n,
    final_window_mean, verify,
};
pub use context::{ChatMessage, ConversationContext, DEFAULT_MAX_MESSAGES};
pub use memory::{
    HIT_QUERY_CHARS, HIT_RESPONSE_CHARS, MemoryEntry, MemoryError, MemoryStore, QUERY_CHARS_MAX,
    RECENT_MAX, RESPONSE_CHARS_MAX, SEARCH_TERM_CHARS_MAX, TAG_CHARS_MAX, TAGS_MAX, TOP_K_MAX,
};
pub use orchestrator::Orchestrator;
pub use solpi::{
    Admission, ArchiveEntry, ArchivedRange, CollapseReceipt, CompactReceipt, CompactStep,
    CompactionPlan, CompactionPolicy, ComposedPlan, CompressError, CompressMode,
    CompressPermission, CompressPolicy, CompressReceipt, CompressStats, CompressibleMessage,
    CompressionStore, ContextApiError, ContextEvent, ContextLedger, EventKind, EvidenceReducer,
    ExcisionReason, ExcisionReceipt, ExcisionRecord, HarnessCompactError, ItemKind, PolicyError,
    PressureLimit, PruneConfig, PrunePlan, ReducerError, ReductionOutcome, ReductionProposal,
    SolpiAgentConfig, SolpiFeature, Summariser, TallyAuthor, TallyEntry, TranscriptItem,
    UsageIndicator, admit_tool_results, apply_prune, evaluate_compaction,
    evaluate_prune_then_compact, glob_match, plan_prune,
};
pub use system1::{
    Answer, BuiltQuestion, Criteria, EmbedError, Embedded, Embedder, Question, QuestionError,
    QuestionKind, RankEntry, ScoringError, SystemOne, SystemOneError, SystemOneOutput, Usage,
    build_pairs, confidence, label_of, probabilities_of, rank_pairs, score_question, softmax,
};
