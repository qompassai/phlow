//! Validated configuration model.
//!
//! Every struct here is a *validated* value: fields are private, so the only
//! way to obtain one is through the constructors in [`crate::load`], which
//! enforce every bound below. Readers use the getters; nothing can mutate a
//! loaded config back into an invalid state.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::error::ConfigError;

// --- Named bounds (units in the name) --------------------------------------
// These mirror flow/config.py. The const assertions below are the Rust form
// of that module's module-level `assert`s: the limits must stay sane.

/// Maximum number of named checks.
pub const CHECKS_MAX: usize = 32;
/// Maximum argv elements per check.
pub const CHECK_ARGV_MAX: usize = 128;
/// Maximum check-name length, in characters.
pub const CHECK_NAME_CHARS_MAX: usize = 64;
/// Minimum check timeout, in milliseconds.
pub const CHECK_TIMEOUT_MS_MIN: u64 = 1;
/// Maximum check timeout, in milliseconds.
pub const CHECK_TIMEOUT_MS_MAX: u64 = 600_000;
/// Default check timeout, in milliseconds (mirrors Python's `timeout: int = 60000`).
pub const CHECK_TIMEOUT_MS_DEFAULT: u64 = 60_000;

const _: () = assert!(
    0 < CHECKS_MAX && CHECKS_MAX <= 256,
    "CHECKS_MAX out of range"
);
const _: () = assert!(0 < CHECK_ARGV_MAX, "CHECK_ARGV_MAX must be positive");
const _: () = assert!(
    0 < CHECK_NAME_CHARS_MAX,
    "CHECK_NAME_CHARS_MAX must be positive"
);
const _: () = assert!(
    0 < CHECK_TIMEOUT_MS_MAX,
    "CHECK_TIMEOUT_MS_MAX must be positive"
);
const _: () = assert!(
    CHECK_TIMEOUT_MS_MIN <= CHECK_TIMEOUT_MS_MAX,
    "check timeout range is empty"
);
const _: () = assert!(
    CHECK_TIMEOUT_MS_MIN <= CHECK_TIMEOUT_MS_DEFAULT
        && CHECK_TIMEOUT_MS_DEFAULT <= CHECK_TIMEOUT_MS_MAX,
    "CHECK_TIMEOUT_MS_DEFAULT outside [MIN, MAX]"
);

/// Supported check kinds, in canonical order.
pub const CHECK_KINDS: &[&str] = &["check", "test", "lint", "typecheck", "diagnostics", "build"];

/// Ollama numeric bounds, mirroring `flow/config.py::_number` calls.
pub const OLLAMA_TEMPERATURE_MIN: f64 = 0.0;
pub const OLLAMA_TEMPERATURE_MAX: f64 = 2.0;
pub const OLLAMA_TIMEOUT_SECS_MIN: f64 = 0.1;
pub const OLLAMA_TIMEOUT_SECS_MAX: f64 = 600.0;
pub const OLLAMA_CONTEXT_LENGTH_MIN: u32 = 1024;
pub const OLLAMA_CONTEXT_LENGTH_MAX: u32 = 131_072;

/// Agent numeric bounds, mirroring `flow/config.py`.
pub const AGENT_MAX_ITERATIONS_MIN: u32 = 1;
pub const AGENT_MAX_ITERATIONS_MAX: u32 = 32;
pub const AGENT_MAX_CYCLES_MIN: u32 = 1;
pub const AGENT_MAX_CYCLES_MAX: u32 = 5;
pub const AGENT_MAX_TOOL_CALLS_MIN: u32 = 1;
pub const AGENT_MAX_TOOL_CALLS_MAX: u32 = 256;
pub const AGENT_MAX_CONTEXT_CHARS_MIN: u32 = 4_096;
pub const AGENT_MAX_CONTEXT_CHARS_MAX: u32 = 1_000_000;
pub const AGENT_MAX_TASK_CHARS_MIN: u32 = 1;
pub const AGENT_MAX_TASK_CHARS_MAX: u32 = 100_000;
/// Longest `[agent] task_class` label, in characters. Classes are
/// labels (PH-6): they key the outcome record, the plan-divergence
/// record, and lesson-card retrieval, so they stay short.
pub const AGENT_TASK_CLASS_CHARS_MAX: usize = 128;

/// Utility pre-gate bounds (`[pregate]` section). Scores are integers,
/// never floats, so routing decisions carry no float-tolerance question.
pub const PREGATE_HIGH_THRESHOLD_DEFAULT: u32 = 70;
/// Default low threshold: at or below, the task returns to the queue.
pub const PREGATE_LOW_THRESHOLD_DEFAULT: u32 = 30;
/// Maximum length, in characters, of a pre-gate model name
/// (`scorer_model` / `cheap_model`).
pub const PREGATE_MODEL_CHARS_MAX: usize = 128;
/// Highest score the scorer may report.
pub const PREGATE_SCORE_MAX: u32 = 100;
/// Default scorer-call deadline, in milliseconds.
pub const PREGATE_TIMEOUT_MS_DEFAULT: u64 = 10_000;
/// Maximum scorer-call deadline, in milliseconds.
pub const PREGATE_TIMEOUT_MS_MAX: u64 = 60_000;
/// Minimum scorer-call deadline, in milliseconds.
pub const PREGATE_TIMEOUT_MS_MIN: u64 = 100;

const _: () = assert!(
    PREGATE_LOW_THRESHOLD_DEFAULT < PREGATE_HIGH_THRESHOLD_DEFAULT
        && PREGATE_HIGH_THRESHOLD_DEFAULT <= PREGATE_SCORE_MAX,
    "pregate default thresholds out of order"
);
const _: () = assert!(
    0 < PREGATE_MODEL_CHARS_MAX && PREGATE_MODEL_CHARS_MAX <= 1024,
    "PREGATE_MODEL_CHARS_MAX out of range"
);
const _: () = assert!(
    PREGATE_TIMEOUT_MS_MIN <= PREGATE_TIMEOUT_MS_DEFAULT
        && PREGATE_TIMEOUT_MS_DEFAULT <= PREGATE_TIMEOUT_MS_MAX,
    "PREGATE_TIMEOUT_MS_DEFAULT outside [MIN, MAX]"
);

/// Context compaction bounds (`[context.compaction]` section). The
/// defaults reproduce the compaction engine's built-in behaviour
/// exactly (the `phlow-agent` cost model's defaults): compaction is
/// opt-in, the window is 256 KiB of measured step content, and the
/// pressure threshold is three quarters of the window. The schema
/// stays independent of the engine crate; the conversion lives with
/// the engine (`policy_from_config` in `phlow-agent`).
pub const COMPACTION_WINDOW_BYTES_DEFAULT: u64 = 256 * 1024;
/// Smallest compaction window the schema accepts, in bytes.
pub const COMPACTION_WINDOW_BYTES_MIN: u64 = 1;
/// Largest compaction window the schema accepts, in bytes: 1 GiB. The
/// engine's own bounds (at most 4,096 events of at most 256 KiB) make
/// a larger window unreachable, so the schema refuses it up front.
pub const COMPACTION_WINDOW_BYTES_MAX: u64 = 1_073_741_824;
/// Default window-pressure threshold: compaction fires when the
/// measured fill reaches this fraction of the window.
pub const COMPACTION_PRESSURE_THRESHOLD_DEFAULT: f64 = 0.75;
/// Default minimum reclaimable bytes for a compaction to pay for
/// itself.
pub const COMPACTION_MIN_SAVINGS_BYTES_DEFAULT: u64 = 4_096;
/// Largest minimum-savings figure the schema accepts, in bytes.
pub const COMPACTION_MIN_SAVINGS_BYTES_MAX: u64 = COMPACTION_WINDOW_BYTES_MAX;
/// Default minimum candidate steps for a compaction to be worthwhile.
pub const COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT: u32 = 2;
/// Largest minimum-candidate-steps figure the schema accepts: the
/// engine holds at most 4,096 live events, so a larger minimum could
/// never be met.
pub const COMPACTION_MIN_CANDIDATE_STEPS_MAX: u32 = 4_096;

const _: () = assert!(
    COMPACTION_WINDOW_BYTES_MIN <= COMPACTION_WINDOW_BYTES_DEFAULT
        && COMPACTION_WINDOW_BYTES_DEFAULT <= COMPACTION_WINDOW_BYTES_MAX,
    "COMPACTION_WINDOW_BYTES_DEFAULT outside [MIN, MAX]"
);
const _: () = assert!(
    COMPACTION_PRESSURE_THRESHOLD_DEFAULT > 0.0 && COMPACTION_PRESSURE_THRESHOLD_DEFAULT <= 1.0,
    "COMPACTION_PRESSURE_THRESHOLD_DEFAULT outside (0, 1]"
);
const _: () = assert!(
    COMPACTION_MIN_SAVINGS_BYTES_DEFAULT <= COMPACTION_MIN_SAVINGS_BYTES_MAX,
    "COMPACTION_MIN_SAVINGS_BYTES_DEFAULT above MAX"
);
const _: () = assert!(
    COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT >= 1
        && COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT <= COMPACTION_MIN_CANDIDATE_STEPS_MAX,
    "COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT outside [1, MAX]"
);

/// Maximum length, in characters, of a specialist's `source_dir` path.
/// A local model directory path is short; the cap exists so a malformed
/// config cannot smuggle an unbounded string into the validated model.
pub const SPECIALIST_SOURCE_DIR_CHARS_MAX: usize = 1024;

const _: () = assert!(
    0 < SPECIALIST_SOURCE_DIR_CHARS_MAX && SPECIALIST_SOURCE_DIR_CHARS_MAX <= 4096,
    "SPECIALIST_SOURCE_DIR_CHARS_MAX out of range"
);

/// A named check's kind. Closed enum: unknown kinds are rejected at load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    Check,
    Test,
    Lint,
    Typecheck,
    Diagnostics,
    Build,
}

impl CheckKind {
    /// Parse a kind name; `None` means the schema rejects it.
    pub fn parse(name: &str) -> Option<CheckKind> {
        match name {
            "check" => Some(CheckKind::Check),
            "test" => Some(CheckKind::Test),
            "lint" => Some(CheckKind::Lint),
            "typecheck" => Some(CheckKind::Typecheck),
            "diagnostics" => Some(CheckKind::Diagnostics),
            "build" => Some(CheckKind::Build),
            _ => None,
        }
    }

    /// Canonical wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            CheckKind::Check => "check",
            CheckKind::Test => "test",
            CheckKind::Lint => "lint",
            CheckKind::Typecheck => "typecheck",
            CheckKind::Diagnostics => "diagnostics",
            CheckKind::Build => "build",
        }
    }
}

/// One named check: exact argv, no shell, no model-chosen command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckConfig {
    cmd: Vec<String>,
    timeout_ms: u64,
    required: bool,
    filetypes: Vec<String>,
    kind: CheckKind,
}

impl CheckConfig {
    /// Build a check from already-validated parts. Callers inside this crate
    /// validate first; the constructor asserts the validated shape so a
    /// future caller cannot silently widen it.
    pub(crate) fn new(
        cmd: Vec<String>,
        timeout_ms: u64,
        required: bool,
        filetypes: Vec<String>,
        kind: CheckKind,
    ) -> CheckConfig {
        assert!(
            !cmd.is_empty() && cmd.len() <= CHECK_ARGV_MAX,
            "check argv must be 1..=CHECK_ARGV_MAX elements"
        );
        assert!(
            cmd.iter().all(|arg| !arg.is_empty() && !arg.contains('\0')),
            "check argv elements must be nonempty and NUL-free"
        );
        assert!(
            (CHECK_TIMEOUT_MS_MIN..=CHECK_TIMEOUT_MS_MAX).contains(&timeout_ms),
            "check timeout out of range"
        );
        CheckConfig {
            cmd,
            timeout_ms,
            required,
            filetypes,
            kind,
        }
    }

    /// Exact argv, executed without a shell.
    pub fn cmd(&self) -> &[String] {
        &self.cmd
    }
    /// Timeout in milliseconds.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }
    /// Whether verification fails when this check is missing or failing.
    pub fn required(&self) -> bool {
        self.required
    }
    /// Descriptive filetypes; never silently skips required checks.
    pub fn filetypes(&self) -> &[String] {
        &self.filetypes
    }
    /// What kind of verification this check performs.
    pub fn kind(&self) -> CheckKind {
        self.kind
    }
}

/// Ollama backend settings.
#[derive(Debug, Clone, PartialEq)]
pub struct OllamaConfig {
    base_url: String,
    model: String,
    temperature: f64,
    context_length: u32,
    timeout_secs: f64,
    allow_remote: bool,
}

impl Default for OllamaConfig {
    fn default() -> OllamaConfig {
        OllamaConfig {
            base_url: "http://127.0.0.1:11434".to_owned(),
            model: "qwen2.5-coder:7b".to_owned(),
            temperature: 0.2,
            context_length: 16384,
            timeout_secs: 120.0,
            allow_remote: false,
        }
    }
}

impl OllamaConfig {
    pub(crate) fn validated(
        base_url: String,
        model: String,
        temperature: f64,
        context_length: u32,
        timeout_secs: f64,
        allow_remote: bool,
    ) -> OllamaConfig {
        assert!(!model.trim().is_empty(), "ollama.model must be nonempty");
        assert!(
            (OLLAMA_TEMPERATURE_MIN..=OLLAMA_TEMPERATURE_MAX).contains(&temperature),
            "ollama.temperature out of range"
        );
        assert!(
            (OLLAMA_CONTEXT_LENGTH_MIN..=OLLAMA_CONTEXT_LENGTH_MAX).contains(&context_length),
            "ollama.context_length out of range"
        );
        assert!(
            (OLLAMA_TIMEOUT_SECS_MIN..=OLLAMA_TIMEOUT_SECS_MAX).contains(&timeout_secs),
            "ollama.timeout out of range"
        );
        OllamaConfig {
            base_url,
            model,
            temperature,
            context_length,
            timeout_secs,
            allow_remote,
        }
    }

    /// Return a copy with a different model.
    ///
    /// Used for the `--model` CLI override. The model must be nonempty; the
    /// caller validates CLI input first and this re-runs the constructor
    /// assertions, so the validated invariant cannot be bypassed.
    pub(crate) fn with_model(&self, model: String) -> OllamaConfig {
        OllamaConfig::validated(
            self.base_url.clone(),
            model,
            self.temperature,
            self.context_length,
            self.timeout_secs,
            self.allow_remote,
        )
    }

    /// HTTP(S) origin of the Ollama daemon; loopback unless `allow_remote`.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    /// Default model; roles with empty names inherit this.
    pub fn model(&self) -> &str {
        &self.model
    }
    /// Replace the default model, mirroring Python's `/model` assignment
    /// (`runtime.cfg.ollama.model = arg`). The name must be non-empty; the
    /// TUI rejects empty names before calling, so a failure here is an
    /// operator-input error, not an internal invariant violation.
    pub fn set_model(&mut self, model: String) -> Result<(), ConfigError> {
        if model.trim().is_empty() {
            return Err(ConfigError::InvalidValue {
                field: "ollama.model".to_owned(),
                reason: "must be a nonempty string".to_owned(),
            });
        }
        self.model = model;
        Ok(())
    }
    /// Sampling temperature, 0–2.
    pub fn temperature(&self) -> f64 {
        self.temperature
    }
    /// Model context window, 1024–131072 tokens.
    pub fn context_length(&self) -> u32 {
        self.context_length
    }
    /// HTTP timeout in seconds, 0.1–600.
    pub fn timeout_secs(&self) -> f64 {
        self.timeout_secs
    }
    /// Whether a non-loopback `base_url` is explicitly permitted.
    pub fn allow_remote(&self) -> bool {
        self.allow_remote
    }
}

/// Per-role model overrides. Empty strings inherit `ollama.model`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelsConfig {
    planner: String,
    coder: String,
    reviewer: String,
}

impl ModelsConfig {
    pub(crate) fn validated(planner: String, coder: String, reviewer: String) -> ModelsConfig {
        ModelsConfig {
            planner,
            coder,
            reviewer,
        }
    }

    /// Model for the planner role; empty means "inherit `ollama.model`".
    pub fn planner(&self) -> &str {
        &self.planner
    }
    /// Model for the coder role; empty means "inherit `ollama.model`".
    pub fn coder(&self) -> &str {
        &self.coder
    }
    /// Model for the reviewer role; empty means "inherit `ollama.model`".
    pub fn reviewer(&self) -> &str {
        &self.reviewer
    }
}

/// One role's specialist declaration: the local model directory the
/// operator provisioned for the model named in [`ModelsConfig`].
///
/// A specialist is *provisioned* state, unlike a plain role override: the
/// model only exists if the operator converted and registered it with the
/// Ollama daemon (see `docs/specialists.md`). The runtime therefore checks
/// availability before a run and falls back to `ollama.model` when a
/// declared specialist is not served; see
/// [`FlowConfig::specialist_for`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialistConfig {
    source_dir: PathBuf,
}

impl SpecialistConfig {
    pub(crate) fn validated(source_dir: PathBuf) -> SpecialistConfig {
        assert!(
            !source_dir.as_os_str().is_empty(),
            "specialist source_dir must be non-empty"
        );
        SpecialistConfig { source_dir }
    }

    /// Directory holding the local model files.
    pub fn source_dir(&self) -> &PathBuf {
        &self.source_dir
    }
}

/// Per-role specialist declarations. A role with no entry behaves exactly
/// as a plain [`ModelsConfig`] override: no availability check, no
/// fallback.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpecialistsConfig {
    planner: Option<SpecialistConfig>,
    coder: Option<SpecialistConfig>,
    reviewer: Option<SpecialistConfig>,
}

impl SpecialistsConfig {
    pub(crate) fn validated(
        planner: Option<SpecialistConfig>,
        coder: Option<SpecialistConfig>,
        reviewer: Option<SpecialistConfig>,
    ) -> SpecialistsConfig {
        SpecialistsConfig {
            planner,
            coder,
            reviewer,
        }
    }

    /// The specialist declared for `role`, if any.
    pub fn for_role(&self, role: ModelRole) -> Option<&SpecialistConfig> {
        match role {
            ModelRole::Planner => self.planner.as_ref(),
            ModelRole::Coder => self.coder.as_ref(),
            ModelRole::Reviewer => self.reviewer.as_ref(),
        }
    }

    /// True when no role declares a specialist.
    pub fn is_empty(&self) -> bool {
        self.planner.is_none() && self.coder.is_none() && self.reviewer.is_none()
    }
}

/// Agent loop budgets, plus the seat's task class (PH-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    max_iterations: u32,
    max_cycles: u32,
    max_tool_calls: u32,
    max_context_chars: u32,
    max_task_chars: u32,
    task_class: Option<String>,
}

impl Default for AgentConfig {
    fn default() -> AgentConfig {
        AgentConfig {
            max_iterations: 6,
            max_cycles: 2,
            max_tool_calls: 64,
            max_context_chars: 100_000,
            max_task_chars: 16_000,
            task_class: None,
        }
    }
}

impl AgentConfig {
    pub(crate) fn validated(
        max_iterations: u32,
        max_cycles: u32,
        max_tool_calls: u32,
        max_context_chars: u32,
        max_task_chars: u32,
        task_class: Option<String>,
    ) -> AgentConfig {
        assert!(
            (AGENT_MAX_ITERATIONS_MIN..=AGENT_MAX_ITERATIONS_MAX).contains(&max_iterations),
            "agent.max_iterations out of range"
        );
        assert!(
            (AGENT_MAX_CYCLES_MIN..=AGENT_MAX_CYCLES_MAX).contains(&max_cycles),
            "agent.max_cycles out of range"
        );
        assert!(
            (AGENT_MAX_TOOL_CALLS_MIN..=AGENT_MAX_TOOL_CALLS_MAX).contains(&max_tool_calls),
            "agent.max_tool_calls out of range"
        );
        assert!(
            (AGENT_MAX_CONTEXT_CHARS_MIN..=AGENT_MAX_CONTEXT_CHARS_MAX)
                .contains(&max_context_chars),
            "agent.max_context_chars out of range"
        );
        assert!(
            (AGENT_MAX_TASK_CHARS_MIN..=AGENT_MAX_TASK_CHARS_MAX).contains(&max_task_chars),
            "agent.max_task_chars out of range"
        );
        if let Some(class) = &task_class {
            assert!(
                !class.trim().is_empty() && class.chars().count() <= AGENT_TASK_CLASS_CHARS_MAX,
                "agent.task_class out of range"
            );
        }
        AgentConfig {
            max_iterations,
            max_cycles,
            max_tool_calls,
            max_context_chars,
            max_task_chars,
            task_class,
        }
    }

    /// Model turns per role, per cycle, 1–32.
    pub fn max_iterations(&self) -> u32 {
        self.max_iterations
    }
    /// Planner→coder→reviewer cycles, 1–5.
    pub fn max_cycles(&self) -> u32 {
        self.max_cycles
    }
    /// Global tool-call budget across all roles and cycles, 1–256.
    pub fn max_tool_calls(&self) -> u32 {
        self.max_tool_calls
    }
    /// Context window cap in characters, 4096–1_000_000.
    pub fn max_context_chars(&self) -> u32 {
        self.max_context_chars
    }
    /// Task description cap in characters, 1–100_000.
    pub fn max_task_chars(&self) -> u32 {
        self.max_task_chars
    }
    /// The seat's task class (PH-6): the label recorded on every
    /// run's outcome and plan-divergence rows and used to retrieve
    /// that class's lesson card. `None` when the operator did not
    /// declare one — the runtime then records its surface name.
    pub fn task_class(&self) -> Option<&str> {
        self.task_class.as_deref()
    }
}

/// Joint-attention coordination settings (`[attention]` section).
///
/// When enabled, the runtime derives its focus from a shared workspace
/// saliency snapshot (crate `phlow-attention`), publishes it to the
/// coordination board, and defers dispatch when a partner agent holds
/// the contended top target. Disabled by default: a gate that can
/// refuse dispatch changes runtime behaviour and stays opt-in until
/// the coordination evidence justifies otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttentionConfig {
    enabled: bool,
}

impl AttentionConfig {
    pub(crate) fn validated(enabled: bool) -> AttentionConfig {
        AttentionConfig { enabled }
    }

    /// Whether the attention coordination gate is active.
    pub fn enabled(&self) -> bool {
        self.enabled
    }
}

/// Utility pre-gate settings (`[pregate]` section).
///
/// When enabled, the runtime scores each task with a cheap local model
/// (`scorer_model`) before dispatching it to the configured models:
/// a score at or above `high_threshold` dispatches as planned, a mid
/// score downgrades (to `cheap_model` when one is named, otherwise to
/// the planned models with the cycle budget narrowed to
/// `narrow_max_cycles`), and a score at or below `low_threshold`
/// returns the task to the caller's queue with the reasons recorded.
///
/// The gate only advises dispatch routing. It holds no permission
/// surface: it cannot allow, deny, or widen any action, and the
/// permission gates stay upstream and unchanged. Disabled by default:
/// a gate that can reroute dispatch changes runtime behaviour and
/// stays opt-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreGateConfig {
    enabled: bool,
    scorer_model: String,
    cheap_model: String,
    high_threshold: u32,
    low_threshold: u32,
    narrow_max_cycles: u32,
    timeout_ms: u64,
}

impl Default for PreGateConfig {
    fn default() -> PreGateConfig {
        PreGateConfig {
            enabled: false,
            scorer_model: String::new(),
            cheap_model: String::new(),
            high_threshold: PREGATE_HIGH_THRESHOLD_DEFAULT,
            low_threshold: PREGATE_LOW_THRESHOLD_DEFAULT,
            narrow_max_cycles: 1,
            timeout_ms: PREGATE_TIMEOUT_MS_DEFAULT,
        }
    }
}

impl PreGateConfig {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn validated(
        enabled: bool,
        scorer_model: String,
        cheap_model: String,
        high_threshold: u32,
        low_threshold: u32,
        narrow_max_cycles: u32,
        timeout_ms: u64,
    ) -> PreGateConfig {
        assert!(
            !scorer_model.is_empty() || !enabled,
            "pregate.scorer_model must be set when pregate is enabled"
        );
        assert!(
            scorer_model.chars().count() <= PREGATE_MODEL_CHARS_MAX,
            "pregate.scorer_model too long"
        );
        assert!(
            cheap_model.chars().count() <= PREGATE_MODEL_CHARS_MAX,
            "pregate.cheap_model too long"
        );
        assert!(
            (1..=PREGATE_SCORE_MAX).contains(&high_threshold),
            "pregate.high_threshold out of range"
        );
        assert!(
            low_threshold < high_threshold,
            "pregate.low_threshold must be below pregate.high_threshold"
        );
        assert!(
            (AGENT_MAX_CYCLES_MIN..=AGENT_MAX_CYCLES_MAX).contains(&narrow_max_cycles),
            "pregate.narrow_max_cycles out of range"
        );
        assert!(
            (PREGATE_TIMEOUT_MS_MIN..=PREGATE_TIMEOUT_MS_MAX).contains(&timeout_ms),
            "pregate.timeout_ms out of range"
        );
        PreGateConfig {
            enabled,
            scorer_model,
            cheap_model,
            high_threshold,
            low_threshold,
            narrow_max_cycles,
            timeout_ms,
        }
    }

    /// Whether the utility pre-gate is active.
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// The cheap local model that scores tasks before dispatch.
    /// Nonempty whenever the gate is enabled (validated at load).
    pub fn scorer_model(&self) -> &str {
        &self.scorer_model
    }
    /// The cheaper model mid-scoring runs are downgraded to; empty
    /// means mid runs keep the planned models and narrow cycles.
    pub fn cheap_model(&self) -> &str {
        &self.cheap_model
    }
    /// Score at or above which a task dispatches as planned, 1–100.
    pub fn high_threshold(&self) -> u32 {
        self.high_threshold
    }
    /// Score at or below which a task returns to the queue, 0–99 and
    /// always below `high_threshold`.
    pub fn low_threshold(&self) -> u32 {
        self.low_threshold
    }
    /// Cycle cap for mid-scoring runs that keep the planned models.
    pub fn narrow_max_cycles(&self) -> u32 {
        self.narrow_max_cycles
    }
    /// Deadline for one scorer call, in milliseconds. The scorer is a
    /// pre-dispatch courtesy, never a chokepoint: the runtime fails
    /// open (dispatches as planned) when the deadline expires.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }
}

/// Context compaction settings (`[context.compaction]` section).
///
/// These are the SoL-Pi online-compaction cost model's knobs, named
/// and inspectable: the byte window the engine measures step content
/// against, the pressure fraction at which compaction fires, and the
/// economic minima a compaction must clear to be worth doing. The
/// defaults reproduce the engine's historical behaviour exactly, and
/// compaction stays disabled until the operator opts in — a threshold
/// that can trigger work stays opt-in, like `[attention]` and
/// `[pregate]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactionConfig {
    enabled: bool,
    window_bytes: u64,
    pressure_threshold: f64,
    min_savings_bytes: u64,
    min_candidate_steps: u32,
}

impl Default for CompactionConfig {
    fn default() -> CompactionConfig {
        CompactionConfig {
            enabled: false,
            window_bytes: COMPACTION_WINDOW_BYTES_DEFAULT,
            pressure_threshold: COMPACTION_PRESSURE_THRESHOLD_DEFAULT,
            min_savings_bytes: COMPACTION_MIN_SAVINGS_BYTES_DEFAULT,
            min_candidate_steps: COMPACTION_MIN_CANDIDATE_STEPS_DEFAULT,
        }
    }
}

impl CompactionConfig {
    pub(crate) fn validated(
        enabled: bool,
        window_bytes: u64,
        pressure_threshold: f64,
        min_savings_bytes: u64,
        min_candidate_steps: u32,
    ) -> CompactionConfig {
        assert!(
            (COMPACTION_WINDOW_BYTES_MIN..=COMPACTION_WINDOW_BYTES_MAX).contains(&window_bytes),
            "context.compaction.window_bytes out of range"
        );
        assert!(
            pressure_threshold.is_finite() && pressure_threshold > 0.0 && pressure_threshold <= 1.0,
            "context.compaction.pressure_threshold outside (0, 1]"
        );
        assert!(
            min_savings_bytes <= COMPACTION_MIN_SAVINGS_BYTES_MAX,
            "context.compaction.min_savings_bytes out of range"
        );
        assert!(
            (1..=COMPACTION_MIN_CANDIDATE_STEPS_MAX).contains(&min_candidate_steps),
            "context.compaction.min_candidate_steps out of range"
        );
        CompactionConfig {
            enabled,
            window_bytes,
            pressure_threshold,
            min_savings_bytes,
            min_candidate_steps,
        }
    }

    /// Whether online context compaction is opted in.
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// The context window the engine measures against, in bytes.
    pub fn window_bytes(&self) -> u64 {
        self.window_bytes
    }
    /// Window-pressure fraction at which compaction fires, in (0, 1].
    pub fn pressure_threshold(&self) -> f64 {
        self.pressure_threshold
    }
    /// Minimum reclaimable bytes for a compaction to pay for itself.
    pub fn min_savings_bytes(&self) -> u64 {
        self.min_savings_bytes
    }
    /// Minimum candidate steps for a compaction to be worthwhile.
    pub fn min_candidate_steps(&self) -> u32 {
        self.min_candidate_steps
    }
}

/// Context settings (`[context]` section): how the agent layer's
/// context is measured, bounded, and compacted. Today the section
/// carries only the compaction cost model; the struct exists so the
/// section has one validated home as context knobs grow.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ContextConfig {
    compaction: CompactionConfig,
}

impl ContextConfig {
    pub(crate) fn validated(compaction: CompactionConfig) -> ContextConfig {
        ContextConfig { compaction }
    }

    /// Online-compaction cost-model settings.
    pub fn compaction(&self) -> &CompactionConfig {
        &self.compaction
    }
}

/// Agent roles that can carry a model override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRole {
    Planner,
    Coder,
    Reviewer,
}

/// The validated operator configuration.
///
/// Constructed only by [`crate::load::load_config`]. `trusted` is CLI/API
/// only: it is never read from TOML (a `trusted` key in TOML is rejected as
/// an unknown option).
#[derive(Debug, Clone, PartialEq)]
pub struct FlowConfig {
    ollama: OllamaConfig,
    models: ModelsConfig,
    specialists: SpecialistsConfig,
    agent: AgentConfig,
    attention: AttentionConfig,
    pregate: PreGateConfig,
    context: ContextConfig,
    checks: BTreeMap<String, CheckConfig>,
    mcp: crate::McpConfig,
    workspace_dir: PathBuf,
    trusted: bool,
    config_path: Option<PathBuf>,
    warnings: Vec<String>,
}

impl FlowConfig {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn validated(
        ollama: OllamaConfig,
        models: ModelsConfig,
        specialists: SpecialistsConfig,
        agent: AgentConfig,
        attention: AttentionConfig,
        pregate: PreGateConfig,
        context: ContextConfig,
        checks: BTreeMap<String, CheckConfig>,
        mcp: crate::McpConfig,
        workspace_dir: PathBuf,
        trusted: bool,
        config_path: Option<PathBuf>,
        warnings: Vec<String>,
    ) -> FlowConfig {
        assert!(
            workspace_dir.is_absolute(),
            "workspace_dir must be absolute"
        );
        assert!(checks.len() <= CHECKS_MAX, "too many checks");
        FlowConfig {
            ollama,
            models,
            specialists,
            agent,
            attention,
            pregate,
            context,
            checks,
            mcp,
            workspace_dir,
            trusted,
            config_path,
            warnings,
        }
    }

    /// Ollama backend settings.
    pub fn ollama(&self) -> &OllamaConfig {
        &self.ollama
    }
    /// Per-role model overrides.
    pub fn models(&self) -> &ModelsConfig {
        &self.models
    }
    /// Per-role specialist declarations.
    pub fn specialists(&self) -> &SpecialistsConfig {
        &self.specialists
    }

    /// The specialist declared for `role`, if any. A declared specialist
    /// is availability-checked by the runtime: when the model named for
    /// the role is not served by the backend, the role falls back to
    /// `ollama.model` for that run and the report records the fallback.
    pub fn specialist_for(&self, role: ModelRole) -> Option<&SpecialistConfig> {
        self.specialists.for_role(role)
    }
    /// Agent loop budgets.
    pub fn agent(&self) -> &AgentConfig {
        &self.agent
    }
    /// Joint-attention coordination settings.
    pub fn attention(&self) -> &AttentionConfig {
        &self.attention
    }
    /// Utility pre-gate settings.
    pub fn pregate(&self) -> &PreGateConfig {
        &self.pregate
    }
    /// Context measurement and compaction settings.
    pub fn context(&self) -> &ContextConfig {
        &self.context
    }
    /// Named checks, sorted by name for deterministic iteration.
    pub fn checks(&self) -> &BTreeMap<String, CheckConfig> {
        &self.checks
    }
    /// Frozen MCP registrations. No connection or process is created by loading.
    pub fn mcp(&self) -> &crate::McpConfig {
        &self.mcp
    }
    /// Resolved absolute workspace directory; guaranteed to exist.
    pub fn workspace_dir(&self) -> &PathBuf {
        &self.workspace_dir
    }
    /// Execution trust. Only ever set from the CLI/API, never from TOML.
    pub fn trusted(&self) -> bool {
        self.trusted
    }
    /// Config file that was loaded, if any.
    pub fn config_path(&self) -> Option<&PathBuf> {
        self.config_path.as_ref()
    }
    /// Non-fatal notices, e.g. ignored workspace-local config files.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Model for a role: the role's override, or `ollama.model` when empty.
    ///
    /// Mirrors `FlowConfig.model_for`.
    pub fn model_for(&self, role: ModelRole) -> &str {
        let named = match role {
            ModelRole::Planner => self.models.planner.as_str(),
            ModelRole::Coder => self.models.coder.as_str(),
            ModelRole::Reviewer => self.models.reviewer.as_str(),
        };
        if named.is_empty() {
            self.ollama.model.as_str()
        } else {
            named
        }
    }

    /// Switch the active model, mirroring Python's `/model` command exactly:
    /// assign `ollama.model`, then reset every per-role override to defaults
    /// so all roles inherit the new default. Later runs resolve through
    /// [`FlowConfig::model_for`], so the change takes effect immediately.
    pub fn select_model(&mut self, model: String) -> Result<(), ConfigError> {
        self.ollama.set_model(model)?;
        self.models = ModelsConfig::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_kind_round_trips_all_spellings() {
        for name in CHECK_KINDS {
            let kind = CheckKind::parse(name).expect("known kind");
            assert_eq!(kind.as_str(), *name);
        }
        assert_eq!(CheckKind::parse("pretend"), None);
        assert_eq!(CheckKind::parse("CHECK"), None);
        assert_eq!(CheckKind::parse(""), None);
    }

    #[test]
    fn model_for_inherits_empty_roles() {
        let cfg = FlowConfig::validated(
            OllamaConfig::default(),
            ModelsConfig::validated("small".to_owned(), String::new(), String::new()),
            SpecialistsConfig::default(),
            AgentConfig::default(),
            AttentionConfig::default(),
            PreGateConfig::default(),
            ContextConfig::default(),
            BTreeMap::new(),
            crate::McpConfig::default(),
            PathBuf::from("/tmp"),
            false,
            None,
            Vec::new(),
        );
        assert_eq!(cfg.model_for(ModelRole::Planner), "small");
        assert_eq!(cfg.model_for(ModelRole::Coder), "qwen2.5-coder:7b");
        assert_eq!(cfg.model_for(ModelRole::Reviewer), "qwen2.5-coder:7b");
    }

    #[test]
    fn specialists_default_to_none_and_resolve_per_role() {
        let empty = SpecialistsConfig::default();
        assert!(empty.is_empty());
        for role in [ModelRole::Planner, ModelRole::Coder, ModelRole::Reviewer] {
            assert!(empty.for_role(role).is_none());
        }
        let coder_dir = PathBuf::from("/models/qwen3-coder-30b");
        let specialists = SpecialistsConfig::validated(
            None,
            Some(SpecialistConfig::validated(coder_dir.clone())),
            None,
        );
        assert!(!specialists.is_empty());
        assert!(specialists.for_role(ModelRole::Planner).is_none());
        assert!(specialists.for_role(ModelRole::Reviewer).is_none());
        let coder = specialists
            .for_role(ModelRole::Coder)
            .expect("coder specialist declared");
        assert_eq!(coder.source_dir(), &coder_dir);
    }

    #[test]
    fn defaults_match_the_python_dataclasses() {
        let ollama = OllamaConfig::default();
        assert_eq!(ollama.base_url(), "http://127.0.0.1:11434");
        assert_eq!(ollama.model(), "qwen2.5-coder:7b");
        assert_eq!(ollama.temperature(), 0.2);
        assert_eq!(ollama.context_length(), 16384);
        assert_eq!(ollama.timeout_secs(), 120.0);
        assert!(!ollama.allow_remote());

        let agent = AgentConfig::default();
        assert_eq!(agent.max_iterations(), 6);
        assert_eq!(agent.max_cycles(), 2);
        assert_eq!(agent.max_tool_calls(), 64);
        assert_eq!(agent.max_context_chars(), 100_000);
        assert_eq!(agent.max_task_chars(), 16_000);

        let models = ModelsConfig::default();
        assert_eq!(models.planner(), "");
        assert_eq!(models.coder(), "");
        assert_eq!(models.reviewer(), "");
    }

    #[test]
    fn pregate_defaults_are_off_with_sane_thresholds() {
        let pregate = PreGateConfig::default();
        assert!(!pregate.enabled(), "pregate defaults to off");
        assert_eq!(pregate.scorer_model(), "");
        assert_eq!(pregate.cheap_model(), "");
        assert_eq!(pregate.high_threshold(), PREGATE_HIGH_THRESHOLD_DEFAULT);
        assert_eq!(pregate.low_threshold(), PREGATE_LOW_THRESHOLD_DEFAULT);
        assert_eq!(pregate.narrow_max_cycles(), 1);
        assert_eq!(pregate.timeout_ms(), PREGATE_TIMEOUT_MS_DEFAULT);
    }
}
