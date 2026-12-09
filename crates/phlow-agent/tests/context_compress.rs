//! Gates for reversible message-range compression (P3, 2026-12-08),
//! one per gate named in `docs/context-compression-design.md`. Each
//! test plants a positive control whose fate is known by construction.

use phlow_agent::solpi::context_compress::SUMMARY_BYTES_MAX;
use phlow_agent::{
    CompressibleMessage, CompressError, CompressMode, CompressPermission, CompressPolicy,
    CompressionStore, ItemKind, PressureLimit, PruneConfig, SolpiAgentConfig, SolpiFeature,
    Summariser,
};

fn msg(id: u64, turn: u32, kind: ItemKind, content: &str) -> CompressibleMessage {
    CompressibleMessage {
        id,
        turn,
        kind,
        tool: None,
        content: content.to_string(),
        pinned: false,
        tagged: false,
        file_refs: Vec::new(),
    }
}

fn enabled_cfg() -> SolpiAgentConfig {
    let mut c = SolpiAgentConfig::disabled();
    c.enable(SolpiFeature::RangeCompression);
    c
}

fn allow_policy() -> CompressPolicy {
    CompressPolicy {
        permission: CompressPermission::Allow,
        protection: PruneConfig {
            turn_protection: 0, // tests opt out of the recent window explicitly
            ..PruneConfig::default()
        },
        ..CompressPolicy::default()
    }
}

/// A store planted with five assistant messages, ids 1..=5, turns 1..=5,
/// contents "m1".."m5" padded to known sizes.
fn planted(policy: CompressPolicy) -> CompressionStore {
    let mut store = CompressionStore::new(enabled_cfg(), policy);
    for i in 1..=5u64 {
        store
            .push(msg(i, i as u32, ItemKind::Assistant, &format!("m{i}-{}", "x".repeat(90))))
            .expect("push");
    }
    store
}

fn contents(store: &CompressionStore) -> Vec<String> {
    store.messages().iter().map(|m| m.content.clone()).collect()
}

#[test]
fn gate1_round_trip_restores_byte_for_byte() {
    let mut store = planted(allow_policy());
    let before = contents(&store);
    // Positive control: ids 2..=4 are the planted compressible range.
    let receipt = store
        .compress(&[2, 3, 4], CompressMode::Range, "summary of 2-4", false, 10)
        .expect("allow policy compresses");
    assert_eq!(receipt.original_ids, vec![2, 3, 4]);
    assert_eq!(contents(&store).len(), 3);
    assert_eq!(contents(&store)[1], "summary of 2-4");
    let restored = store.decompress(receipt.range_id).expect("decompress");
    assert_eq!(restored, vec![2, 3, 4]);
    assert_eq!(contents(&store), before, "round trip must be byte-for-byte");
}

#[test]
fn gate2_recompress_swaps_summary_keeps_originals() {
    let mut store = planted(allow_policy());
    let before = contents(&store);
    let receipt = store
        .compress(&[1, 2], CompressMode::Range, "first summary", false, 10)
        .expect("compress");
    store
        .recompress(receipt.range_id, "second summary", false)
        .expect("recompress");
    assert_eq!(contents(&store)[0], "second summary");
    store.decompress(receipt.range_id).expect("decompress");
    assert_eq!(contents(&store), before, "originals unchanged by recompress");
}

#[test]
fn gate3_permission_tri_state() {
    // Deny refuses the planted range.
    let mut deny = CompressPolicy {
        permission: CompressPermission::Deny,
        ..allow_policy()
    };
    let mut store = planted(deny.clone());
    assert_eq!(
        store.compress(&[1, 2], CompressMode::Range, "s", true, 10),
        Err(CompressError::PermissionDenied)
    );
    // Ask without approval refuses; with approval succeeds.
    deny.permission = CompressPermission::Ask;
    let mut store = planted(deny);
    assert_eq!(
        store.compress(&[1, 2], CompressMode::Range, "s", false, 10),
        Err(CompressError::NeedsApproval)
    );
    assert!(store.compress(&[1, 2], CompressMode::Range, "s", true, 10).is_ok());
}

#[test]
fn gate4_protection_refuses_whole_range_no_partial() {
    let mut store = planted(allow_policy());
    // Plant a pinned message at id 3, inside the target range.
    let mut store2 = CompressionStore::new(enabled_cfg(), allow_policy());
    for i in 1..=5u64 {
        let mut m = msg(i, i as u32, ItemKind::Assistant, "body");
        if i == 3 {
            m.pinned = true;
        }
        store2.push(m).expect("push");
    }
    let before = contents(&store2);
    assert_eq!(
        store2.compress(&[2, 3, 4], CompressMode::Range, "s", false, 10),
        Err(CompressError::Protected(3))
    );
    assert_eq!(contents(&store2), before, "refused compress must be a no-op");
    // Tagged and user messages are protected too.
    let mut tagged = msg(9, 1, ItemKind::Assistant, "t");
    tagged.tagged = true;
    store.push(msg(8, 1, ItemKind::Assistant, "a")).expect("push");
    store.push(tagged).expect("push");
    assert_eq!(
        store.compress(&[8, 9], CompressMode::Range, "s", false, 10),
        Err(CompressError::Protected(9))
    );
}

#[test]
fn gate5_disabled_by_default() {
    // Positive control inverted: the planted range is compressible
    // under an enabled config (gate 1), so refusal here is the gate.
    let mut store = CompressionStore::new(SolpiAgentConfig::default(), allow_policy());
    for i in 1..=3u64 {
        store.push(msg(i, i as u32, ItemKind::Assistant, "body")).expect("push");
    }
    assert_eq!(
        store.compress(&[1, 2], CompressMode::Range, "s", true, 10),
        Err(CompressError::NotEnabled)
    );
}

#[test]
fn gate6_pressure_and_nudge_cadence() {
    let mut policy = allow_policy();
    policy.window_bytes = 1000;
    policy.min_limit = PressureLimit::Bytes(400);
    policy.max_limit = PressureLimit::Bytes(900);
    policy.nudge_cadence_turns = 3;
    let mut store = CompressionStore::new(enabled_cfg(), policy);
    store.push(msg(1, 1, ItemKind::Assistant, &"a".repeat(300))).expect("push");
    let stats = store.stats();
    assert_eq!(stats.live_bytes, 300);
    assert!(!stats.over_min);
    assert!(!store.poll_nudge(1, None), "below min limit: no nudge");
    store.push(msg(2, 2, ItemKind::Assistant, &"b".repeat(150))).expect("push");
    let stats = store.stats();
    assert_eq!(stats.live_bytes, 450);
    assert!(stats.over_min && !stats.over_max);
    assert!(store.poll_nudge(2, None), "crossing the min limit nudges");
    assert!(!store.poll_nudge(3, None), "cadence suppresses an early second nudge");
    assert!(store.poll_nudge(5, None), "cadence elapsed: nudge again");
    // Percent limits resolve against the window.
    assert_eq!(PressureLimit::PercentOfWindow(75).resolve(1000), Ok(750));
    assert_eq!(
        PressureLimit::PercentOfWindow(0).resolve(1000),
        Err(CompressError::InvalidLimit { pct: 0 })
    );
    // Per-model override: a model with a higher min limit does not nudge.
    let mut policy = allow_policy();
    policy.window_bytes = 1000;
    policy.min_limit = PressureLimit::Bytes(100);
    policy.model_min_overrides.insert("big".to_string(), PressureLimit::Bytes(10_000));
    let mut store = CompressionStore::new(enabled_cfg(), policy);
    store.push(msg(1, 1, ItemKind::Assistant, &"a".repeat(500))).expect("push");
    assert!(store.poll_nudge(1, None));
    let mut store2 = CompressionStore::new(enabled_cfg(), {
        let mut p = allow_policy();
        p.window_bytes = 1000;
        p.min_limit = PressureLimit::Bytes(100);
        p.model_min_overrides.insert("big".to_string(), PressureLimit::Bytes(10_000));
        p
    });
    store2.push(msg(1, 1, ItemKind::Assistant, &"a".repeat(500))).expect("push");
    assert!(!store2.poll_nudge(1, Some("big")), "per-model override raises the min limit");
}

#[test]
fn gate7_bounds_and_span_checks() {
    let mut store = planted(allow_policy());
    let big_summary = "s".repeat(SUMMARY_BYTES_MAX + 1);
    assert_eq!(
        store.compress(&[1, 2], CompressMode::Range, &big_summary, false, 10),
        Err(CompressError::SummaryTooLarge(SUMMARY_BYTES_MAX + 1))
    );
    // Message mode takes exactly one id; range mode at least two.
    assert_eq!(
        store.compress(&[1, 2], CompressMode::Message, "s", false, 10),
        Err(CompressError::ModeSpan)
    );
    assert_eq!(
        store.compress(&[1], CompressMode::Range, "s", false, 10),
        Err(CompressError::ModeSpan)
    );
    // Non-contiguous and unknown ids refuse distinctly.
    assert_eq!(
        store.compress(&[1, 3], CompressMode::Range, "s", false, 10),
        Err(CompressError::NonContiguous)
    );
    assert_eq!(
        store.compress(&[1, 99], CompressMode::Range, "s", false, 10),
        Err(CompressError::UnknownMessage(99))
    );
    // Single-message mode works and records its mode.
    let receipt = store
        .compress(&[5], CompressMode::Message, "only five", false, 10)
        .expect("message mode");
    assert_eq!(store.range_mode(receipt.range_id), Some(CompressMode::Message));
}

struct FixedSummariser;
impl Summariser for FixedSummariser {
    fn summarise(&self, messages: &[CompressibleMessage]) -> Result<String, CompressError> {
        Ok(format!("summarised {} message(s)", messages.len()))
    }
}

#[test]
fn summariser_seam_compresses_through_the_trait() {
    let mut store = planted(allow_policy());
    let receipt = store
        .compress_with_summariser(&[1, 2, 3], CompressMode::Range, &FixedSummariser, false, 10)
        .expect("summariser path");
    assert_eq!(receipt.bytes_after, "summarised 3 message(s)".len());
    assert_eq!(contents(&store)[0], "summarised 3 message(s)");
}
