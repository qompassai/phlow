//! A trajectory: one agent's append-only event log under one
//! policy, with its label *derived* by folding the log.
//!
//! Plain words: there is no label field to set, patch, or forget to
//! update. [`fold`] walks the log from the start label and joins the
//! contribution of every label-carrying event; [`Trajectory::label`]
//! is that fold, recomputed on demand (cheap: logs are bounded by
//! [`EVENTS_MAX`]). Because the label is a pure function of the log,
//! two observers folding the same log under the same policy always
//! agree — the property the gate's replay-determinism rests on.
//!
//! A sub-agent's trajectory starts from an explicit inherited label
//! recorded in its first event. Nothing else is copied from the
//! parent — in particular, no approval events — so a child can never
//! spend a parent's approvals (the confused-deputy defence).

use std::collections::BTreeSet;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::EVENTS_MAX;
use crate::error::FlowError;
use crate::event::{Event, JoinSpec, ProposedAction};
use crate::gate::{Decision, action_digest, decide};
use crate::carried::{CapabilitySet, CarriedLabel, TaintFloor};
use crate::label::{Label, LabelSnapshot};
use crate::policy::Policy;
use crate::verify::{VerifiedRecordError, verify_result};

/// The result of folding a log: the current label and the set of
/// effects recorded so far.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fold {
    /// The trajectory's current label.
    pub label: Label,
    /// Every effect string recorded by results and explicit events.
    pub effects: BTreeSet<String>,
    /// The active workflow step, if any: the step named by the
    /// latest `StepStarted` not yet closed by its `StepEnded`.
    /// Derived, never stored — the same log always folds to the
    /// same active step.
    pub step: Option<String>,
    /// The carried label (AGENTGUARD label plane): provenance,
    /// capability, and taint floor, folded from the same log by
    /// the same rules in both folds.
    pub carried: CarriedLabel,
}

/// Fold a log under a policy.
///
/// The start label is the first event's recorded start snapshot for
/// sub-agent trajectories, else the policy start label. Every
/// label-carrying event joins its contribution; all other events are
/// label-neutral.
///
/// # Errors
///
/// Fails closed: an event naming something the policy no longer
/// declares returns [`FlowError`], and callers (the gate) must treat
/// that as a block, never as permission.
pub fn fold(policy: &Policy, log: &[Event]) -> Result<Fold, FlowError> {
    let mut label = match log.first() {
        Some(Event::SessionStarted {
            start: Some(snapshot),
            ..
        }) => policy.resolve_snapshot(snapshot)?,
        _ => policy.start_label(),
    };
    let mut effects = BTreeSet::new();
    let mut step: Option<String> = None;
    let mut carried = CarriedLabel::start(label.clone(), policy.labels_grant());
    for event in log {
        step_transition(policy, &mut step, event)?;
        carried = carried_transition(policy, &carried, event);
        match event {
            Event::DataRead { delta, .. } => {
                label = label.join(&policy.resolve_delta(delta)?);
            }
            Event::MessageReceived { join, .. } => {
                label = label.join(&resolve_join(policy, join)?);
            }
            Event::ToolResult {
                delta,
                effects: recorded,
                ..
            } => {
                label = label.join(&policy.resolve_delta(delta)?);
                effects.extend(recorded.iter().cloned());
            }
            Event::EffectRecorded { effect } => {
                effects.insert(effect.clone());
            }
            Event::SubagentResult {
                label: child_label, ..
            } => {
                label = label.join(&policy.resolve_snapshot(child_label)?);
            }
            Event::Sanitized { result_delta, .. } => {
                label = label.join(&policy.resolve_delta(result_delta)?);
            }
            _ => {}
        }
    }
    Ok(Fold {
        label,
        effects,
        step,
        carried,
    })
}

/// Advance the carried label over one event: the label plane's
/// fold rule, shared by [`fold`] and the checkpointed fold (in
/// `crate::snapshot`) exactly as [`step_transition`] is, so both
/// folds agree on the carried label for every log. Only
/// ingress-shaped events move it:
///
/// - a data read is content ingress: the source joins the
///   provenance, caps narrow to the empty content grant, the
///   floor rises to the source's ingress prior;
/// - a message received is ingress from its sender: same shape,
///   with the sender-class grant (agent-class senders relay
///   under the policy grant; every other class grants nothing);
/// - a tool result is content ingress from the tool;
/// - a sub-agent result adds the child to the provenance and
///   otherwise leaves the label's authority untouched (the
///   child's own components ride its snapshot from Phase 2 on;
///   Phase 1 folds the sensitivity leg from the snapshot as it
///   always has).
///
/// Everything else — proposals, decisions, approvals, steps,
/// sanitizer armings — leaves the carried label untouched:
/// approvals declassify through the gate's live-approval pass
/// for one action, never by editing lineage, and a sanitizer's
/// floor declassification arrives with the sanitizer surface
/// that declares it (a later phase; until then the fold is
/// stricter than the floor rule requires, never looser).
pub(crate) fn carried_transition(
    policy: &Policy,
    current: &CarriedLabel,
    event: &Event,
) -> CarriedLabel {
    match event {
        Event::DataRead { source, .. } => current.join_ingress(
            source,
            &CapabilitySet::empty(),
            policy.ingress_prior(source, false),
        ),
        Event::MessageReceived { from, .. } => current.join_ingress(
            from,
            &policy.sender_grant(from),
            policy.ingress_prior(from, true),
        ),
        Event::ToolResult { tool, .. } => current.join_ingress(
            &format!("tool:{tool}"),
            &CapabilitySet::empty(),
            TaintFloor::Observed,
        ),
        Event::SubagentResult { child, .. } => current.join_ingress(
            &format!("agent:{child}"),
            policy.labels_grant(),
            TaintFloor::Clean,
        ),
        _ => current.clone(),
    }
}

/// The step transition one event performs: `StepStarted`
/// activates its step, `StepEnded` deactivates it, every other
/// event is step-neutral. Shared by [`fold`] and the
/// checkpointed fold (in `crate::snapshot`) so both folds agree
/// on the active step for every log — the battery checks that
/// agreement mechanically.
///
/// The transition rules are the step lifecycle invariants,
/// enforced here so a violating log fails closed at every fold:
///
/// - revoke-before-activate: a step may start only when no step
///   is active (transitions pass through "no step active");
/// - an end must name the active step;
/// - when the policy declares a step table, a started step must
///   be declared in it.
///
/// # Errors
///
/// [`FlowError::Policy`] on any violation.
pub(crate) fn step_transition(
    policy: &Policy,
    current: &mut Option<String>,
    event: &Event,
) -> Result<(), FlowError> {
    match event {
        Event::StepStarted { step } => {
            if let Some(active) = current.as_deref() {
                return Err(FlowError::Policy(format!(
                    "step {step} started while step {active} is active"
                )));
            }
            if policy.has_steps() && policy.step(step).is_none() {
                return Err(FlowError::Policy(format!(
                    "step {step} is not declared in the policy step table"
                )));
            }
            *current = Some(step.clone());
        }
        Event::StepEnded { step } => match current.as_deref() {
            Some(active) if active == step.as_str() => *current = None,
            Some(active) => {
                return Err(FlowError::Policy(format!(
                    "step {step} ended while step {active} is active"
                )));
            }
            None => {
                return Err(FlowError::Policy(format!(
                    "step {step} ended with no step active"
                )));
            }
        },
        _ => {}
    }
    Ok(())
}

/// Resolve a [`JoinSpec`] to the label it contributes.
fn resolve_join(policy: &Policy, join: &JoinSpec) -> Result<Label, FlowError> {
    match join {
        JoinSpec::Delta(delta) => policy.resolve_delta(delta),
        JoinSpec::Snapshot(snapshot) => policy.resolve_snapshot(snapshot),
    }
}

/// One trajectory: a policy plus its append-only log.
#[derive(Debug)]
pub struct Trajectory {
    policy: Arc<Policy>,
    events: Vec<Event>,
}

impl Trajectory {
    /// Begin a top-level trajectory under `policy`.
    pub fn new(policy: Arc<Policy>) -> Trajectory {
        Trajectory {
            policy,
            events: vec![Event::SessionStarted {
                parent: None,
                start: None,
            }],
        }
    }

    /// Begin a sub-agent trajectory. `start` is the inherited label
    /// computed by the spawner (parent label ⊔ requested delta ⊔
    /// policy child restrictions) and is recorded verbatim in the
    /// first event, so the child's fold is self-contained.
    pub fn child(policy: Arc<Policy>, parent: &str, start: LabelSnapshot) -> Trajectory {
        Trajectory {
            policy,
            events: vec![Event::SessionStarted {
                parent: Some(parent.to_string()),
                start: Some(start),
            }],
        }
    }

    /// Build a trajectory whose log is exactly `events` (the
    /// snapshot-import path). The log is taken verbatim — its
    /// first event is the source trajectory's own
    /// `SessionStarted` — and must respect the log bound. No
    /// event is added, dropped, or rewritten: import is a copy,
    /// and the fold of the copy equals the fold of the original
    /// under the same policy (verified by the snapshot battery).
    ///
    /// # Errors
    ///
    /// [`FlowError::LogFull`] if `events` exceeds [`EVENTS_MAX`];
    /// [`FlowError::Policy`] if the log is empty (a trajectory
    /// must begin with its start event).
    pub fn from_events(policy: Arc<Policy>, events: &[Event]) -> Result<Trajectory, FlowError> {
        if events.is_empty() {
            return Err(FlowError::Policy(
                "a trajectory log cannot be empty".to_string(),
            ));
        }
        if events.len() > EVENTS_MAX {
            return Err(FlowError::LogFull);
        }
        Ok(Trajectory {
            policy,
            events: events.to_vec(),
        })
    }

    /// The policy this trajectory runs under.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// The log, oldest first.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// The current label: the fold of the log.
    ///
    /// # Errors
    ///
    /// Propagates fold errors (fail closed at call sites).
    pub fn label(&self) -> Result<Label, FlowError> {
        Ok(fold(&self.policy, &self.events)?.label)
    }

    /// The current label rendered as a snapshot, for handoffs.
    ///
    /// # Errors
    ///
    /// Propagates fold errors.
    pub fn snapshot(&self) -> Result<LabelSnapshot, FlowError> {
        Ok(self.policy.snapshot_of(&self.label()?))
    }

    /// Append a raw event, enforcing the log bound. Prefer the typed
    /// recorders below; this exists for embedders with their own
    /// event producers (focus events, spawn records).
    ///
    /// # Errors
    ///
    /// [`FlowError::LogFull`] past [`EVENTS_MAX`].
    pub fn record(&mut self, event: Event) -> Result<(), FlowError> {
        if self.events.len() >= EVENTS_MAX {
            return Err(FlowError::LogFull);
        }
        self.events.push(event);
        Ok(())
    }

    /// Record reading from a named policy source; the source's
    /// declared delta is what gets recorded (and joined).
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownName`] if the policy declares no such
    /// source; [`FlowError::LogFull`] past the bound.
    pub fn record_read(&mut self, source: &str) -> Result<(), FlowError> {
        let delta = self
            .policy
            .source(source)
            .ok_or_else(|| FlowError::UnknownName(source.to_string()))?
            .delta
            .clone();
        self.record(Event::DataRead {
            source: source.to_string(),
            delta,
        })
    }

    /// Record a received message's contribution.
    ///
    /// # Errors
    ///
    /// [`FlowError::LogFull`] past the bound.
    pub fn record_message_received(&mut self, from: &str, join: JoinSpec) -> Result<(), FlowError> {
        self.record(Event::MessageReceived {
            from: from.to_string(),
            join,
        })
    }

    /// A commitment to the exact inputs `decide` will consume for
    /// `action` over the current log: SHA-256 over the canonical
    /// JSON of the policy fingerprint, the pre-decision log, and
    /// the action digest. The log and the action themselves are
    /// never exposed by this digest — it binds a decision to its
    /// inputs without carrying them, which is what an external
    /// receipt (the `ai.qompass/phlowgard-receipt` extension) needs:
    /// a holder who knows the inputs can recompute it, and nobody
    /// else learns anything from it. Call it *before*
    /// [`Trajectory::propose`]: the proposal and verdict events
    /// `propose` appends are outputs of the decision, not inputs.
    pub fn decision_inputs_digest(&self, action: &ProposedAction) -> String {
        let canonical = serde_json::json!({
            "policy": self.policy.fingerprint(),
            "log": self.events,
            "action_digest": action_digest(&self.policy, action),
        });
        let mut hasher = Sha256::new();
        hasher.update(canonical.to_string().as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Propose an action to the gate: decide over the current log,
    /// record the proposal and the verdict, and return the decision.
    /// The decision returned is the decision recorded — an embedder
    /// acts on exactly what the log shows.
    ///
    /// # Errors
    ///
    /// [`FlowError::LogFull`] past the bound.
    pub fn propose(&mut self, action: &ProposedAction) -> Result<Decision, FlowError> {
        let decision = decide(&self.policy, &self.events, action);
        let digest = decision.digest().to_string();
        match action {
            ProposedAction::ToolCall { tool, .. } => {
                self.record(Event::ToolProposed {
                    tool: tool.clone(),
                    digest: digest.clone(),
                })?;
                let verdict = match &decision {
                    Decision::Allow(_) => Event::ToolAllowed {
                        tool: tool.clone(),
                        digest,
                    },
                    Decision::Block(_) => Event::ToolBlocked {
                        tool: tool.clone(),
                        digest,
                    },
                };
                self.record(verdict)?;
            }
            ProposedAction::Message { destination, .. } => {
                self.record(Event::MessageProposed {
                    destination: destination.clone(),
                    digest: digest.clone(),
                })?;
                let verdict = match &decision {
                    Decision::Allow(_) => Event::MessageAllowed {
                        destination: destination.clone(),
                        digest,
                    },
                    Decision::Block(_) => Event::MessageBlocked {
                        destination: destination.clone(),
                        digest,
                    },
                };
                self.record(verdict)?;
            }
        }
        Ok(decision)
    }

    /// Record the start of a workflow step. Host-side only:
    /// the runtime records step transitions as it advances the
    /// workflow (at the runtime seam, the step is the
    /// dispatching role); the agent never asserts its own step.
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownName`] if the policy declares a step
    /// table and `step` is not in it; [`FlowError::LogFull`]
    /// past the bound.
    pub fn record_step_started(&mut self, step: &str) -> Result<(), FlowError> {
        if self.policy.has_steps() && self.policy.step(step).is_none() {
            return Err(FlowError::UnknownName(step.to_string()));
        }
        self.record(Event::StepStarted {
            step: step.to_string(),
        })
    }

    /// Record the end of the active workflow step. The fold
    /// requires the name to match the active step, so a
    /// mismatched end fails closed at the next decision.
    ///
    /// # Errors
    ///
    /// [`FlowError::LogFull`] past the bound.
    pub fn record_step_ended(&mut self, step: &str) -> Result<(), FlowError> {
        self.record(Event::StepEnded {
            step: step.to_string(),
        })
    }

    /// Record a tool result: the contract's delta joins the label
    /// and its effects are recorded. `digest` is the digest of the
    /// action that produced the result (it is what consumes an
    /// approval).
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownName`] if the tool has no contract;
    /// [`FlowError::LogFull`] past the bound.
    pub fn record_tool_result(&mut self, tool: &str, digest: &str) -> Result<(), FlowError> {
        let contract = self
            .policy
            .tool(tool)
            .ok_or_else(|| FlowError::UnknownName(tool.to_string()))?;
        let delta = contract.delta.clone().unwrap_or_default();
        let effects = contract.effects.clone();
        self.record(Event::ToolResult {
            tool: tool.to_string(),
            digest: digest.to_string(),
            delta,
            effects,
            content_digest: None,
        })
    }

    /// Record a tool result whose content this path has seen:
    /// the contract's declared result verifiers (see
    /// [`crate::verify`]) are evaluated over the content first.
    ///
    /// On success the result is recorded exactly as
    /// [`Trajectory::record_tool_result`] records it, plus the
    /// digest of the content actually returned, and that digest
    /// is returned. On verification failure an
    /// [`Event::ToolResultRejected`] is recorded instead — no
    /// delta joins, no effects are recorded, no approval is
    /// consumed — and the typed failure is returned; the caller
    /// withholds the content. A failure to record the rejection
    /// itself (a full log) does not change the verdict: the
    /// failure is returned either way, because releasing the
    /// content is the one outcome this path exists to prevent,
    /// and a full log refuses every later proposal regardless.
    ///
    /// # Errors
    ///
    /// [`VerifiedRecordError::Flow`] wrapping
    /// [`FlowError::UnknownName`] if the tool has no contract,
    /// or [`FlowError::LogFull`] past the bound;
    /// [`VerifiedRecordError::Failed`] on a verifier failure.
    pub fn record_tool_result_with_content(
        &mut self,
        tool: &str,
        digest: &str,
        content: &serde_json::Value,
    ) -> Result<String, VerifiedRecordError> {
        let contract = self
            .policy
            .tool(tool)
            .ok_or_else(|| FlowError::UnknownName(tool.to_string()))?;
        let verdict = verify_result(contract, content);
        let delta = contract.delta.clone().unwrap_or_default();
        let effects = contract.effects.clone();
        match verdict {
            Ok(content_digest) => {
                self.record(Event::ToolResult {
                    tool: tool.to_string(),
                    digest: digest.to_string(),
                    delta,
                    effects,
                    content_digest: Some(content_digest.clone()),
                })?;
                Ok(content_digest)
            }
            Err(failure) => {
                let _ = self.record(Event::ToolResultRejected {
                    tool: tool.to_string(),
                    digest: digest.to_string(),
                    content_digest: failure.content_digest.clone(),
                    check: failure.check.clone(),
                    detail: format!(
                        "expected {}; received {}",
                        failure.expected, failure.received
                    ),
                });
                Err(VerifiedRecordError::Failed(failure))
            }
        }
    }
}
