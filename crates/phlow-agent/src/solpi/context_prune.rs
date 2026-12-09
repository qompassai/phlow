//! Transcript pruning strategies: deduplication and stale-error purge.
//!
//! Landed 2026-12-08 (decision walk item #17, proposal P2) from the
//! estate's clean-room intake crate `context-prune` (opencode plugin
//! intake 2026-12-07, `~/workspace/opencode-plugin-intake-20261207`).
//! The strategy shapes were derived by reading the installed
//! `opencode-dcp` 3.2.2 package's configuration and type declarations.
//! That package is AGPL-3.0-or-later: **no code was read beyond
//! declarations and none was copied** — this module implements the two
//! automatic strategies from their behavioural description only.
//! Mechanism crosses; no third-party content enters this tree.
//!
//! - **Deduplication**: when the same tool produces byte-identical
//!   output more than once, every occurrence but the most recent is
//!   replaced by a back-reference to the surviving copy.
//! - **Purge-errors**: tool outputs that are errors stop carrying
//!   information once superseded; outputs older than a configured turn
//!   horizon are dropped.
//!
//! Both strategies run under a protection model: pinned items,
//! protected tool names, items referencing protected file patterns,
//! user messages (when configured), and the most recent turns are
//! never pruned. Like [`super::context_compact`], this pass only
//! *decides*: it returns a [`PrunePlan`] naming item ids, and the
//! caller performs the rewrite ([`apply_prune`] is the reference
//! rewrite the composed pass uses).
//!
//! # Configuration contract
//!
//! The pass is **disabled by default**. It runs only when the caller
//! enables [`super::SolpiFeature::ContextPrune`] through the existing
//! policy route ([`super::SolpiAgentConfig::enable`]) — see
//! [`evaluate_prune_then_compact`], the composed entry point the agent
//! loop uses. [`plan_prune`] itself is the pure strategy evaluator,
//! kept ungated so tests and tooling can ask "what would prune do"
//! without enabling it in a live loop.

use std::collections::BTreeSet;
use std::collections::HashMap;

use super::context_compact::{CompactStep, CompactionPlan, CompactionPolicy, PolicyError, evaluate_compaction};
use super::{SolpiAgentConfig, SolpiFeature};

/// Maximum item ids named in one plan.
pub const PLAN_IDS_MAX: usize = 1024;
/// Maximum characters of a plan's reason string.
pub const REASON_CHARS_MAX: usize = 512;
/// Default turn horizon for the error purge.
pub const PURGE_TURNS_DEFAULT: u32 = 4;
/// Default number of most-recent turns protected from all pruning.
pub const TURN_PROTECTION_DEFAULT: u32 = 2;

/// What a transcript item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// A message from the user.
    User,
    /// A message from the assistant.
    Assistant,
    /// The output of a tool call.
    ToolOutput,
    /// Model reasoning content.
    Reasoning,
}

/// One transcript item, as seen by the pruning pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptItem {
    /// Stable item identifier, carried into the plan.
    pub id: u64,
    /// Turn the item belongs to (monotonic).
    pub turn: u32,
    /// Item kind.
    pub kind: ItemKind,
    /// Producing tool name, for tool outputs.
    pub tool: Option<String>,
    /// Item content; this pass measures `content.len()` itself.
    pub content: String,
    /// True when this tool output was an error.
    pub is_error: bool,
    /// Pinned items are never pruned, regardless of strategy.
    pub pinned: bool,
    /// Files this item's call or output references (for protection).
    pub file_refs: Vec<String>,
}

/// Strategy configuration. Both strategies are independently gated.
/// This configures the strategies only; whether the pass runs at all
/// is governed by [`super::SolpiAgentConfig`] (disabled by default).
#[derive(Debug, Clone)]
pub struct PruneConfig {
    /// Enable the deduplication strategy.
    pub dedup_enabled: bool,
    /// Enable the stale-error purge.
    pub purge_errors_enabled: bool,
    /// Errors strictly older than this many turns are purge candidates.
    pub purge_after_turns: u32,
    /// Tool names whose outputs are never pruned.
    pub protected_tools: BTreeSet<String>,
    /// Glob patterns (`*` and `?`) over file paths; items referencing a
    /// matching file are never pruned.
    pub protected_file_patterns: Vec<String>,
    /// When true, user messages are never pruned.
    pub protect_user_messages: bool,
    /// Items in the most recent this-many turns are never pruned.
    pub turn_protection: u32,
}

impl Default for PruneConfig {
    fn default() -> Self {
        Self {
            dedup_enabled: true,
            purge_errors_enabled: true,
            purge_after_turns: PURGE_TURNS_DEFAULT,
            protected_tools: BTreeSet::new(),
            protected_file_patterns: Vec::new(),
            protect_user_messages: true,
            turn_protection: TURN_PROTECTION_DEFAULT,
        }
    }
}

/// The pass's decision, fully observable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunePlan {
    /// Ids to replace with a back-reference to the surviving duplicate.
    pub dedup_replace: Vec<u64>,
    /// Ids of the surviving copies the replacements point at, parallel
    /// to `dedup_replace`.
    pub dedup_survivors: Vec<u64>,
    /// Ids to drop entirely (stale errors).
    pub purge: Vec<u64>,
    /// Bytes the plan would reclaim if executed.
    pub bytes_reclaimable: usize,
    /// Human-readable account of the decision, bounded to
    /// [`REASON_CHARS_MAX`] characters.
    pub reason: String,
}

impl PrunePlan {
    /// The empty plan: nothing replaced, nothing purged.
    pub fn empty(reason: &str) -> Self {
        let mut plan = Self {
            dedup_replace: Vec::new(),
            dedup_survivors: Vec::new(),
            purge: Vec::new(),
            bytes_reclaimable: 0,
            reason: String::new(),
        };
        plan.reason = reason.chars().take(REASON_CHARS_MAX).collect();
        plan
    }

    /// True when the plan changes nothing.
    pub fn is_empty(&self) -> bool {
        self.dedup_replace.is_empty() && self.purge.is_empty()
    }
}

/// Glob match supporting `*` (any run, including empty) and `?`
/// (exactly one character). Byte-oriented; patterns in this estate are
/// ASCII paths.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_rec(&p, &t)
}

fn glob_rec(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            for skip in 0..=t.len() {
                if glob_rec(&p[1..], &t[skip..]) {
                    return true;
                }
            }
            false
        }
        '?' => !t.is_empty() && glob_rec(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && glob_rec(&p[1..], &t[1..]),
    }
}

fn is_protected(item: &TranscriptItem, current_turn: u32, cfg: &PruneConfig) -> bool {
    if item.pinned {
        return true;
    }
    if cfg.protect_user_messages && item.kind == ItemKind::User {
        return true;
    }
    if item.turn > current_turn.saturating_sub(cfg.turn_protection) {
        return true; // inside the protected recent-turn window
    }
    if let Some(tool) = &item.tool {
        if cfg.protected_tools.contains(tool) {
            return true;
        }
    }
    item.file_refs.iter().any(|file| {
        cfg.protected_file_patterns
            .iter()
            .any(|pat| glob_match(pat, file))
    })
}

/// Evaluate a transcript snapshot and return the pruning decision.
///
/// `current_turn` is the transcript's latest turn. The plan is
/// deterministic: ids appear in first-seen order, and each plan list is
/// capped at [`PLAN_IDS_MAX`].
pub fn plan_prune(items: &[TranscriptItem], current_turn: u32, cfg: &PruneConfig) -> PrunePlan {
    let mut plan = PrunePlan {
        dedup_replace: Vec::new(),
        dedup_survivors: Vec::new(),
        purge: Vec::new(),
        bytes_reclaimable: 0,
        reason: String::new(),
    };

    if cfg.dedup_enabled {
        // Group tool outputs by (tool, content hash). The most recent
        // occurrence survives; earlier unprotected duplicates are
        // replaced by references to it.
        let mut groups: HashMap<(String, u64), Vec<usize>> = HashMap::new();
        for (idx, item) in items.iter().enumerate() {
            if item.kind != ItemKind::ToolOutput {
                continue;
            }
            let tool = item.tool.clone().unwrap_or_default();
            let hash = content_hash(&item.content);
            groups.entry((tool, hash)).or_default().push(idx);
        }
        let mut pairs: Vec<(usize, usize)> = Vec::new(); // (dup idx, survivor idx)
        for idxs in groups.values() {
            if idxs.len() < 2 {
                continue;
            }
            let survivor = *idxs.last().expect("group of >= 2");
            for &dup in &idxs[..idxs.len() - 1] {
                if !is_protected(&items[dup], current_turn, cfg) {
                    pairs.push((dup, survivor));
                }
            }
        }
        pairs.sort_by_key(|(dup, _)| *dup);
        for (dup, survivor) in pairs {
            if plan.dedup_replace.len() >= PLAN_IDS_MAX {
                break;
            }
            plan.bytes_reclaimable += items[dup].content.len();
            plan.dedup_replace.push(items[dup].id);
            plan.dedup_survivors.push(items[survivor].id);
        }
    }

    if cfg.purge_errors_enabled {
        let horizon = current_turn.saturating_sub(cfg.purge_after_turns);
        for item in items {
            if plan.purge.len() >= PLAN_IDS_MAX {
                break;
            }
            if item.kind == ItemKind::ToolOutput
                && item.is_error
                && item.turn < horizon
                && !is_protected(item, current_turn, cfg)
                && !plan.dedup_replace.contains(&item.id)
            {
                plan.bytes_reclaimable += item.content.len();
                plan.purge.push(item.id);
            }
        }
    }

    plan.reason = bounded_reason(&plan, cfg);
    plan
}

/// Apply a [`PrunePlan`] to a transcript: purged items are removed and
/// dedup-replaced items become a short back-reference to the survivor.
/// This is the reference rewrite; the live loop may perform the same
/// rewrite against its own transcript representation.
pub fn apply_prune(items: &[TranscriptItem], plan: &PrunePlan) -> Vec<TranscriptItem> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if plan.purge.contains(&item.id) {
            continue;
        }
        if let Some(pos) = plan.dedup_replace.iter().position(|id| *id == item.id) {
            let mut replaced = item.clone();
            replaced.content = format!("[duplicate of item {}]", plan.dedup_survivors[pos]);
            out.push(replaced);
        } else {
            out.push(item.clone());
        }
    }
    out
}

/// The composed decision: prune over the transcript first, then
/// compaction over the plan steps that survive pruning.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposedPlan {
    /// The pruning decision (empty when the pass is not enabled).
    pub prune: PrunePlan,
    /// The compaction decision over the post-prune steps.
    pub compact: CompactionPlan,
    /// Ids of transcript items remaining after the prune rewrite.
    pub remaining_item_ids: Vec<u64>,
}

/// The companion-pass entry point for the agent loop.
///
/// Order is load-bearing: **prune first, then compact**. Pruning only
/// shrinks tool outputs (back-references and dropped stale errors), so
/// the compaction engine then measures the post-prune transcript:
/// purged steps are removed from its input, and dedup-replaced steps
/// are measured at their back-reference size, so no byte is counted
/// as reclaimable by both passes.
///
/// Gating: pruning runs only when `agent_cfg` enables
/// [`SolpiFeature::ContextPrune`] (disabled by default, like SoL-Pi
/// compaction); otherwise the prune plan is empty and compaction sees
/// the unpruned steps. Compaction keeps its own gate: a disabled
/// [`CompactionPolicy`] refuses with [`PolicyError::NotEnabled`].
pub fn evaluate_prune_then_compact(
    agent_cfg: &SolpiAgentConfig,
    prune_cfg: &PruneConfig,
    compact_policy: &CompactionPolicy,
    items: &[TranscriptItem],
    current_turn: u32,
    steps: &[CompactStep],
) -> Result<ComposedPlan, PolicyError> {
    let prune = if agent_cfg.is_enabled(SolpiFeature::ContextPrune) {
        plan_prune(items, current_turn, prune_cfg)
    } else {
        PrunePlan::empty("context prune not enabled; transcript unpruned")
    };
    let remaining = apply_prune(items, &prune);
    let remaining_item_ids: Vec<u64> = remaining.iter().map(|item| item.id).collect();

    let mut adjusted_steps: Vec<CompactStep> = Vec::with_capacity(steps.len());
    for step in steps {
        if prune.purge.contains(&step.id) {
            continue; // already gone; compaction must not count it again
        }
        if let Some(pos) = prune.dedup_replace.iter().position(|id| *id == step.id) {
            let mut shrunk = step.clone();
            shrunk.content = format!("[duplicate of item {}]", prune.dedup_survivors[pos]);
            adjusted_steps.push(shrunk);
        } else {
            adjusted_steps.push(step.clone());
        }
    }
    let compact = evaluate_compaction(compact_policy, &adjusted_steps)?;
    Ok(ComposedPlan {
        prune,
        compact,
        remaining_item_ids,
    })
}

fn bounded_reason(plan: &PrunePlan, cfg: &PruneConfig) -> String {
    let mut parts: Vec<String> = Vec::new();
    if cfg.dedup_enabled {
        parts.push(format!(
            "dedup: {} duplicate tool output(s) replaced by back-reference",
            plan.dedup_replace.len()
        ));
    }
    if cfg.purge_errors_enabled {
        parts.push(format!(
            "purge-errors: {} stale error output(s) dropped (horizon {} turn(s))",
            plan.purge.len(),
            cfg.purge_after_turns
        ));
    }
    if parts.is_empty() {
        parts.push("no strategies enabled".to_string());
    }
    parts.push(format!("{} byte(s) reclaimable", plan.bytes_reclaimable));
    let mut reason = parts.join("; ");
    reason.truncate(REASON_CHARS_MAX);
    reason
}

/// Stable content hash (FNV-1a 64) — collision risk is acceptable here
/// because a false duplicate still requires the same tool name and is
/// surfaced in the plan for the caller to see.
fn content_hash(content: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
