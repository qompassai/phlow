//! Contract tests for the landed context-prune pass (P2, 2026-12-08).
//! Ported from the intake crate's contract tests; each test plants a
//! positive control: an item whose fate is known by construction, so
//! the asserted plan cannot be produced by a no-op pass. The composed
//! tests add the P2 acceptance gate: both passes over one planted
//! transcript, prune first, then compact, with no double-counting.

use phlow_agent::{
    CompactStep, CompactionPolicy, ItemKind, PolicyError, PruneConfig, SolpiAgentConfig,
    SolpiFeature, TranscriptItem, apply_prune, evaluate_prune_then_compact, glob_match, plan_prune,
};

fn tool_output(id: u64, turn: u32, tool: &str, content: &str) -> TranscriptItem {
    TranscriptItem {
        id,
        turn,
        kind: ItemKind::ToolOutput,
        tool: Some(tool.to_string()),
        content: content.to_string(),
        is_error: false,
        pinned: false,
        file_refs: Vec::new(),
    }
}

fn cfg() -> PruneConfig {
    PruneConfig {
        turn_protection: 0, // tests opt items out of the recent window explicitly
        ..PruneConfig::default()
    }
}

#[test]
fn dedup_replaces_earlier_duplicates_keeps_latest() {
    let items = vec![
        tool_output(1, 1, "read", "FILE BODY"),
        tool_output(2, 2, "read", "other"),
        tool_output(3, 3, "read", "FILE BODY"),
    ];
    let plan = plan_prune(&items, 3, &cfg());
    // Positive control: id 1 is the known duplicate of surviving id 3.
    assert_eq!(plan.dedup_replace, vec![1]);
    assert_eq!(plan.dedup_survivors, vec![3]);
    assert_eq!(plan.bytes_reclaimable, "FILE BODY".len());
    assert!(plan.purge.is_empty());
}

#[test]
fn dedup_requires_same_tool() {
    let items = vec![
        tool_output(1, 1, "read", "SAME"),
        tool_output(2, 2, "grep", "SAME"),
    ];
    let plan = plan_prune(&items, 2, &cfg());
    assert!(plan.dedup_replace.is_empty());
}

#[test]
fn purge_drops_only_stale_errors() {
    let mut old_error = tool_output(1, 1, "bash", "boom");
    old_error.is_error = true;
    let mut fresh_error = tool_output(2, 9, "bash", "boom2");
    fresh_error.is_error = true;
    let old_ok = tool_output(3, 1, "bash", "fine");
    let items = vec![old_error, fresh_error, old_ok];
    let plan = plan_prune(&items, 10, &cfg()); // horizon = 10 - 4 = 6
    // Positive control: only id 1 is both an error and older than turn 6.
    assert_eq!(plan.purge, vec![1]);
}

#[test]
fn protections_hold() {
    let mut protected_tool = tool_output(1, 1, "decide", "VERDICT");
    protected_tool.is_error = true;
    let mut pinned = tool_output(2, 1, "read", "VERDICT");
    pinned.pinned = true;
    let mut file_protected = tool_output(3, 1, "read", "VERDICT");
    file_protected.file_refs = vec!["src/secret.key".to_string()];
    let dup_a = tool_output(4, 1, "read", "VERDICT");
    let survivor = tool_output(5, 2, "read", "VERDICT");
    let items = vec![protected_tool, pinned, file_protected, dup_a, survivor];
    let mut c = cfg();
    c.protected_tools.insert("decide".to_string());
    c.protected_file_patterns = vec!["*.key".to_string()];
    let plan = plan_prune(&items, 10, &c);
    // Only the unprotected duplicate (id 4) may be replaced; the stale
    // error from the protected tool must survive the purge.
    assert_eq!(plan.dedup_replace, vec![4]);
    assert!(plan.purge.is_empty(), "purge was {:?}", plan.purge);
}

#[test]
fn turn_protection_window_holds() {
    let items = vec![
        tool_output(1, 9, "read", "DUP"),
        tool_output(2, 10, "read", "DUP"),
    ];
    let mut c = cfg();
    c.turn_protection = 2; // turns 9..=10 protected at current_turn 10
    let plan = plan_prune(&items, 10, &c);
    assert!(plan.dedup_replace.is_empty());
}

#[test]
fn user_messages_never_deduped() {
    let user = TranscriptItem {
        id: 1,
        turn: 1,
        kind: ItemKind::User,
        tool: None,
        content: "same words".to_string(),
        is_error: false,
        pinned: false,
        file_refs: Vec::new(),
    };
    let items = vec![user.clone(), user];
    let plan = plan_prune(&items, 5, &cfg());
    assert!(plan.dedup_replace.is_empty());
    assert!(plan.purge.is_empty());
}

#[test]
fn empty_transcript_empty_plan() {
    let plan = plan_prune(&[], 0, &cfg());
    assert!(plan.dedup_replace.is_empty());
    assert!(plan.purge.is_empty());
    assert_eq!(plan.bytes_reclaimable, 0);
}

#[test]
fn glob_matcher() {
    assert!(glob_match("*.key", "src/secret.key"));
    assert!(glob_match("src/*", "src/main.rs"));
    assert!(glob_match("?.txt", "a.txt"));
    assert!(!glob_match("*.key", "src/secret.pem"));
    assert!(!glob_match("src/*", "lib/main.rs"));
    assert!(glob_match("*", "anything at all"));
}

#[test]
fn apply_prune_rewrites_as_planned() {
    let items = vec![
        tool_output(1, 1, "read", "FILE BODY"),
        tool_output(2, 2, "read", "FILE BODY"),
    ];
    let plan = plan_prune(&items, 2, &cfg());
    let out = apply_prune(&items, &plan);
    assert_eq!(out.len(), 2);
    // Positive control: item 1 is now exactly the back-reference.
    assert_eq!(out[0].content, "[duplicate of item 2]");
    assert_eq!(out[1].content, "FILE BODY");
}

// ---------- composed pass (P2 acceptance) ----------

fn planted_transcript() -> (Vec<TranscriptItem>, Vec<CompactStep>) {
    // One planted transcript serving both passes:
    // - item/step 1: duplicate tool output (prune dedups it)
    // - item/step 2: stale error (prune purges it)
    // - item/step 3: surviving duplicate
    // - item/step 4: ordinary completed step (compaction candidate)
    let big = "X".repeat(600);
    let mut stale_error = tool_output(2, 1, "bash", "boom");
    stale_error.is_error = true;
    let items = vec![
        tool_output(1, 1, "read", &big),
        stale_error,
        tool_output(3, 3, "read", &big),
        tool_output(4, 3, "read", &"Y".repeat(600)),
    ];
    let steps = items
        .iter()
        .map(|item| CompactStep {
            id: item.id,
            content: item.content.clone(),
            completed: true,
            pinned: false,
        })
        .collect();
    (items, steps)
}

fn enabled_cfg() -> SolpiAgentConfig {
    let mut c = SolpiAgentConfig::disabled();
    c.enable(SolpiFeature::ContextPrune);
    c
}

#[test]
fn composed_prune_first_then_compact_no_double_count() {
    let (items, steps) = planted_transcript();
    let policy = CompactionPolicy::with_thresholds(1000, 0.5, 10, 1).expect("valid thresholds");
    let composed = evaluate_prune_then_compact(&enabled_cfg(), &cfg(), &policy, &items, 10, &steps)
        .expect("both passes enabled");
    // Prune positive controls: id 1 deduped onto survivor 3; id 2 purged.
    assert_eq!(composed.prune.dedup_replace, vec![1]);
    assert_eq!(composed.prune.dedup_survivors, vec![3]);
    assert_eq!(composed.prune.purge, vec![2]);
    assert_eq!(composed.remaining_item_ids, vec![1, 3, 4]);
    // Compaction saw the post-prune steps: purged step 2 is not a
    // candidate, and deduped step 1 is measured at back-reference size,
    // so its 600 bytes are not counted a second time.
    assert!(!composed.compact.candidate_ids.contains(&2));
    assert_eq!(composed.compact.candidate_ids, vec![1, 3, 4]);
    let backref_len = "[duplicate of item 3]".len();
    assert_eq!(composed.compact.savings_bytes, backref_len + 600 + 600);
}

#[test]
fn composed_prune_disabled_by_default() {
    let (items, steps) = planted_transcript();
    let policy = CompactionPolicy::with_thresholds(1000, 0.5, 10, 1).expect("valid thresholds");
    // Positive control inverted: the planted duplicate exists, so an
    // empty prune plan here can only mean the default gate held.
    let composed = evaluate_prune_then_compact(
        &SolpiAgentConfig::default(),
        &cfg(),
        &policy,
        &items,
        10,
        &steps,
    )
    .expect("compaction enabled");
    assert!(composed.prune.is_empty());
    assert_eq!(composed.remaining_item_ids, vec![1, 2, 3, 4]);
    assert_eq!(composed.compact.savings_bytes, 600 + 4 + 600 + 600);
}

#[test]
fn composed_compaction_still_gated_by_its_own_policy() {
    let (items, steps) = planted_transcript();
    let result = evaluate_prune_then_compact(
        &enabled_cfg(),
        &cfg(),
        &CompactionPolicy::disabled(),
        &items,
        10,
        &steps,
    );
    assert_eq!(result, Err(PolicyError::NotEnabled));
}
