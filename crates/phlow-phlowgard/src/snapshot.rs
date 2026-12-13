//! Read-only trajectory snapshots: the hybrid (SemFW H1) export
//! format and the checkpointed fold (SemFW H3).
//!
//! Plain words: the runtime owns a trajectory; the MCP face needs
//! to *account* for that history without writing into the
//! runtime's log. A snapshot is the runtime's log, copied verbatim,
//! hash-pinned, and versioned. Importing a snapshot can only ever
//! *narrow* what the receiving trajectory may do, never widen it:
//! the label is a fold of joins, joins only shrink reader sets and
//! lower trust, and the imported log becomes a prefix of the
//! receiving log — every later local event joins on top of it. So
//! `decide()` over (snapshot prefix + local suffix) is at least as
//! strict as `decide()` over the runtime log alone at export time,
//! for every action whose requirements are monotone in the label
//! (audience coverage, trust floor, effect exclusion — the checks
//! this gate performs). The battery proves the claim on the cap
//! shape mechanically rather than asserting it.
//!
//! Freshness is logical, not wall-clock (the gate reads no clock):
//! a snapshot names its run, its policy fingerprint, and its event
//! count. A receiver accepts a snapshot only if the policy
//! fingerprint matches its own policy exactly, the content hash
//! verifies, the folded label recomputes to the stored label, and
//! the event count is strictly newer than any snapshot already
//! consumed for that binding. A stale, replayed, tampered, or
//! cross-policy snapshot is refused fail-closed — it never seeds
//! a partial or widened history.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::FlowError;
use crate::event::Event;
use crate::label::LabelSnapshot;
use crate::policy::Policy;
use crate::trajectory::{Fold, Trajectory, fold};

/// Snapshot format version. A receiver refuses any other version.
pub const SNAPSHOT_VERSION: u32 = 1;

/// A versioned, hash-pinned, read-only export of one trajectory.
///
/// The export is *data*: producing one never mutates the source
/// trajectory, and importing one never mutates the snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TrajectorySnapshot {
    /// Format version ([`SNAPSHOT_VERSION`]).
    pub version: u32,
    /// The run this trajectory belongs to (the binding key).
    pub run_id: String,
    /// Fingerprint of the policy the log was folded under.
    pub policy_fingerprint: String,
    /// Number of events in `events` (redundant with the vector;
    /// carried so staleness compares without deserialising trust).
    pub event_count: u64,
    /// The exported log, verbatim, oldest first.
    pub events: Vec<Event>,
    /// The folded label at export time, as a label snapshot.
    pub label: LabelSnapshot,
    /// The folded effect set at export time, sorted.
    pub effects: Vec<String>,
    /// SHA-256 over the canonical encoding of every field above.
    pub content_hash: String,
}

fn canonical_hash(
    version: u32,
    run_id: &str,
    policy_fingerprint: &str,
    events: &[Event],
    label: &LabelSnapshot,
    effects: &[String],
) -> String {
    let payload = serde_json::json!({
        "version": version,
        "run_id": run_id,
        "policy_fingerprint": policy_fingerprint,
        "events": events,
        "label": label,
        "effects": effects,
    });
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Export `trajectory` as a snapshot bound to `run_id`.
///
/// # Errors
///
/// Propagates fold errors from the source trajectory.
pub fn export_snapshot(
    trajectory: &Trajectory,
    run_id: &str,
) -> Result<TrajectorySnapshot, FlowError> {
    let policy = trajectory.policy();
    let folded = fold(policy, trajectory.events())?;
    let label = policy.snapshot_of(&folded.label);
    let effects: Vec<String> = folded.effects.iter().cloned().collect();
    let events = trajectory.events().to_vec();
    let content_hash = canonical_hash(
        SNAPSHOT_VERSION,
        run_id,
        policy.fingerprint(),
        &events,
        &label,
        &effects,
    );
    Ok(TrajectorySnapshot {
        version: SNAPSHOT_VERSION,
        run_id: run_id.to_string(),
        policy_fingerprint: policy.fingerprint().to_string(),
        event_count: events.len() as u64,
        events,
        label,
        effects,
        content_hash,
    })
}

/// Verify a snapshot against `policy`: version, policy binding,
/// content hash, and a full re-fold whose label and effects must
/// recompute exactly. Any mismatch is an error (fail-closed).
///
/// # Errors
///
/// [`FlowError::Policy`] errors on any mismatch;
/// fold errors propagate.
pub fn verify_snapshot(snapshot: &TrajectorySnapshot, policy: &Policy) -> Result<Fold, FlowError> {
    if snapshot.version != SNAPSHOT_VERSION {
        return Err(FlowError::Policy(format!(
            "snapshot version {} is not supported (expected {SNAPSHOT_VERSION})",
            snapshot.version
        )));
    }
    if snapshot.policy_fingerprint != policy.fingerprint() {
        return Err(FlowError::Policy(
            "snapshot was exported under a different policy".to_string(),
        ));
    }
    if snapshot.event_count != snapshot.events.len() as u64 {
        return Err(FlowError::Policy(
            "snapshot event count does not match its log".to_string(),
        ));
    }
    let expect = canonical_hash(
        snapshot.version,
        &snapshot.run_id,
        &snapshot.policy_fingerprint,
        &snapshot.events,
        &snapshot.label,
        &snapshot.effects,
    );
    if expect != snapshot.content_hash {
        return Err(FlowError::Policy(
            "snapshot content hash does not verify (tampered or corrupt)".to_string(),
        ));
    }
    let folded = fold(policy, &snapshot.events)?;
    if policy.snapshot_of(&folded.label) != snapshot.label {
        return Err(FlowError::Policy(
            "snapshot label does not recompute from its log".to_string(),
        ));
    }
    let effects: Vec<String> = folded.effects.iter().cloned().collect();
    if effects != snapshot.effects {
        return Err(FlowError::Policy(
            "snapshot effects do not recompute from its log".to_string(),
        ));
    }
    Ok(folded)
}

/// Build a trajectory seeded from a verified snapshot: the new
/// trajectory's log *is* the snapshot's log, so its fold starts
/// exactly at the runtime's export-time label and can only narrow
/// from there as local events append.
///
/// # Errors
///
/// Propagates [`verify_snapshot`] errors; [`FlowError::LogFull`]
/// cannot occur (the log came from a bounded trajectory).
pub fn seeded_trajectory(
    policy: std::sync::Arc<Policy>,
    snapshot: &TrajectorySnapshot,
) -> Result<Trajectory, FlowError> {
    verify_snapshot(snapshot, &policy)?;
    Trajectory::from_events(policy, &snapshot.events)
}

/// A checkpointed fold (SemFW H3): remembers the fold of a log
/// prefix so re-folding after appends costs only the new suffix.
///
/// Correctness rule: the checkpoint is valid only for the exact
/// prefix it folded. Validity is checked by a prefix hash, never
/// by length alone — a mutated or replaced prefix invalidates the
/// checkpoint and the fold restarts from scratch (fail-safe, never
/// fail-open: a wrong fold would be a wrong label).
#[derive(Clone, Debug)]
pub struct FoldCheckpoint {
    /// Events folded so far.
    pub len: usize,
    /// SHA-256 of the canonical encoding of the folded prefix.
    pub prefix_hash: String,
    /// The fold of the prefix.
    pub fold: Fold,
}

fn prefix_hash(events: &[Event]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_string(events).unwrap_or_default().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Fold `log`, resuming from `checkpoint` when it is present and
/// its prefix still matches. Returns the fold and the new
/// checkpoint. The result is identical to [`fold`] on every input
/// (the battery checks this mechanically over growing logs).
///
/// # Errors
///
/// Propagates fold errors.
pub fn fold_checkpointed(
    policy: &Policy,
    log: &[Event],
    checkpoint: Option<&FoldCheckpoint>,
) -> Result<(Fold, FoldCheckpoint), FlowError> {
    if let Some(cp) = checkpoint
        && cp.len <= log.len()
        && prefix_hash(&log[..cp.len]) == cp.prefix_hash
    {
        // Resume: fold only the suffix onto the checkpoint label.
        let mut label = cp.fold.label.clone();
        let mut effects: BTreeSet<String> = cp.fold.effects.clone();
        let mut step: Option<String> = cp.fold.step.clone();
        let mut carried = cp.fold.carried.clone();
        for event in &log[cp.len..] {
            apply_event(policy, event, &mut label, &mut effects, &mut step, &mut carried)?;
        }
        let folded = Fold {
            label,
            effects,
            step,
            carried,
        };
        let new_cp = FoldCheckpoint {
            len: log.len(),
            prefix_hash: prefix_hash(log),
            fold: folded.clone(),
        };
        return Ok((folded, new_cp));
    }
    let folded = fold(policy, log)?;
    let new_cp = FoldCheckpoint {
        len: log.len(),
        prefix_hash: prefix_hash(log),
        fold: folded.clone(),
    };
    Ok((folded, new_cp))
}

fn apply_event(
    policy: &Policy,
    event: &Event,
    label: &mut crate::label::Label,
    effects: &mut BTreeSet<String>,
    step: &mut Option<String>,
    carried: &mut crate::carried::CarriedLabel,
) -> Result<(), FlowError> {
    use crate::event::JoinSpec;
    crate::trajectory::step_transition(policy, step, event)?;
    *carried = crate::trajectory::carried_transition(policy, carried, event);
    match event {
        Event::DataRead { delta, .. } => {
            *label = label.join(&policy.resolve_delta(delta)?);
        }
        Event::MessageReceived { join, .. } => {
            let contribution = match join {
                JoinSpec::Delta(delta) => policy.resolve_delta(delta)?,
                JoinSpec::Snapshot(snap) => policy.resolve_snapshot(snap)?,
            };
            *label = label.join(&contribution);
        }
        Event::ToolResult {
            delta,
            effects: recorded,
            ..
        } => {
            *label = label.join(&policy.resolve_delta(delta)?);
            effects.extend(recorded.iter().cloned());
        }
        Event::EffectRecorded { effect } => {
            effects.insert(effect.clone());
        }
        Event::SubagentResult {
            label: child_label, ..
        } => {
            *label = label.join(&policy.resolve_snapshot(child_label)?);
        }
        Event::Sanitized { result_delta, .. } => {
            *label = label.join(&policy.resolve_delta(result_delta)?);
        }
        _ => {}
    }
    Ok(())
}
