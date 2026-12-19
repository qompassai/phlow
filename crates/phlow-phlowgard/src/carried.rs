//! The carried label: the label plane's message-carried state
//! (AGENTGUARD design §4.1), extending the trajectory
//! [`Label`](crate::label::Label) with the three components a
//! message needs when it crosses a boundary: where its content came
//! from, what it may still cause, and how tainted its lineage is.
//!
//! Plain words: the existing `Label` answers "who may receive this,
//! and how far can it be trusted" — the design's sensitivity leg.
//! A [`CarriedLabel`] adds:
//!
//! - **provenance** — the set of source ids whose content
//!   contributed. It is the one component that *grows* along a flow
//!   (union, plus the emitter): a longer lineage is more evidence,
//!   never more authority. Nothing ever removes a source.
//! - **caps** — the capability tokens the message may still trigger
//!   downstream. Relaying only ever narrows them: the join is the
//!   intersection of the inputs' caps with the emitter's static
//!   grant, so a relay can hand on no authority it did not itself
//!   hold (the paper's Eq. 10, kept verbatim).
//! - **floor** — the conservative taint floor, an ordered lattice
//!   ([`TaintFloor`]) whose join is `max`. Relaying, summarising,
//!   and paraphrasing never lower it; only a policy-listed
//!   sanitizer or an operator approval declassifies, and those act
//!   through the gate's recorded events, never by editing a label
//!   in place (there is deliberately no setter, widen, or reset
//!   operation in this module).
//!
//! Only the runtime/mediation layer mints provenance and floor, at
//! ingress, from the channel content arrived on; only policy mints
//! capability. Content never labels itself: a source id is a
//! namespaced string the *runtime* assigns (`operator`,
//! `user:<id>`, `agent:<id>`, `tool:<name>`, `file:<policy-source>`,
//! `peer:<a2a-agent-id>`, `mcp:<client-name>`, `external:<class>`),
//! never a string the content supplies about itself.
//!
//! Design source: "Towards a Zero-Trust Communication Plane for
//! Networked LLM Agent Systems" (Rashid & Siddique, arXiv:
//! 2612.17184, CC BY 4.0) — concepts used with attribution;
//! clean-room implementation. Estate deviations (the lattice floor
//! in place of float taint) are the design record's §6.1.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::PROVENANCE_SOURCES_MAX;
use crate::label::Label;

/// A source id: a namespaced string the runtime assigns at
/// ingress (`tool:phlow_check`, `peer:ext`, …). An alias, not a
/// wrapper: the fold inserts policy source names and sender names
/// verbatim, and a wrapper type would add conversion friction at
/// every minting point without adding a check.
pub type SourceId = String;

/// A capability token: policy-named — a tool name, or an effect
/// class (`read`, `write`, `dispatch`, `send:<destination>`).
pub type Capability = String;

/// Sources whose content contributed to a message, by id.
///
/// Bounded at [`PROVENANCE_SOURCES_MAX`] entries. On overflow the
/// set keeps the sources it already holds (in fold order: the
/// ingress-nearest), sets `truncated`, and the owning label's
/// floor is raised to at least [`TaintFloor::Suspect`] — losing
/// evidence must cost enforcement standing, never save it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProvenanceSet {
    /// The contributing source ids.
    pub sources: BTreeSet<SourceId>,
    /// True when the bound cut the set: lineage is incomplete.
    pub truncated: bool,
}

impl ProvenanceSet {
    /// The empty provenance: no recorded lineage.
    pub fn empty() -> Self {
        ProvenanceSet {
            sources: BTreeSet::new(),
            truncated: false,
        }
    }

    /// The union join: every source either side recorded. If the
    /// union exceeds the bound, the first
    /// [`PROVENANCE_SOURCES_MAX`] sources in sorted order are kept
    /// (deterministic, so the join is replay-stable) and the
    /// result is marked truncated.
    pub fn join(&self, other: &ProvenanceSet) -> ProvenanceSet {
        let mut sources: BTreeSet<SourceId> =
            self.sources.union(&other.sources).cloned().collect();
        let mut truncated = self.truncated || other.truncated;
        if sources.len() > PROVENANCE_SOURCES_MAX {
            sources = sources
                .into_iter()
                .take(PROVENANCE_SOURCES_MAX)
                .collect();
            truncated = true;
        }
        ProvenanceSet {
            sources,
            truncated,
        }
    }

    /// This set plus one ingress source, in fold order: an
    /// already-held source is kept (so the earliest — ingress-
    /// nearest — sources survive), a new source is added while
    /// there is room, and a new source past the bound only sets
    /// `truncated`.
    pub fn with_source(&self, source: &str) -> ProvenanceSet {
        let mut out = self.clone();
        if out.sources.contains(source) {
            return out;
        }
        if out.sources.len() >= PROVENANCE_SOURCES_MAX {
            out.truncated = true;
            return out;
        }
        out.sources.insert(source.to_string());
        out
    }

    /// Is `source` recorded in this set?
    pub fn contains(&self, source: &str) -> bool {
        self.sources.contains(source)
    }

    /// Is every source of `other` recorded in `self`?
    pub fn is_superset_of(&self, other: &ProvenanceSet) -> bool {
        other.sources.iter().all(|source| self.sources.contains(source))
    }
}

/// Capability tokens a message may still trigger downstream.
///
/// The set only ever narrows along a flow: the one combining
/// operation is intersection (with the inputs, and with the
/// emitter's static grant at the join).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CapabilitySet(pub BTreeSet<Capability>);

impl CapabilitySet {
    /// The empty set: the message may trigger nothing. This is
    /// the ingress default for external content.
    pub fn empty() -> Self {
        CapabilitySet(BTreeSet::new())
    }

    /// A set from token names (policy grant lists, requirement
    /// lists).
    pub fn from_names(names: &[String]) -> Self {
        CapabilitySet(names.iter().cloned().collect())
    }

    /// Set intersection. The capability half of the join.
    pub fn intersect(&self, other: &CapabilitySet) -> CapabilitySet {
        CapabilitySet(
            self.0
                .intersection(&other.0)
                .cloned()
                .collect(),
        )
    }

    /// Does this set carry every token in `req`?
    pub fn contains_all(&self, req: &CapabilitySet) -> bool {
        req.0.iter().all(|token| self.0.contains(token))
    }

    /// The tokens in `req` this set does not carry, sorted.
    pub fn missing(&self, req: &CapabilitySet) -> Vec<Capability> {
        req.0
            .iter()
            .filter(|token| !self.0.contains(*token))
            .cloned()
            .collect()
    }

    /// Is the set empty?
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The conservative taint floor. Ordered; the join is `max`.
///
/// Enforcement state — deterministic and replayable, no floats:
/// this lattice is the estate's image of the paper's conservative
/// track (the calibrated posterior track is advisory only and is
/// not gate state; no `decide()` path reads it).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaintFloor {
    /// No taint: operator/user instruction, or own-agent relays of
    /// clean material.
    Clean,
    /// Content from the deployment's own tools or files.
    Observed,
    /// Retrieved/external/peer content, or truncated lineage.
    Suspect,
    /// Content a detector or the gate has already flagged.
    Hostile,
}

impl TaintFloor {
    /// The floor's policy-text name.
    pub fn name(self) -> &'static str {
        match self {
            TaintFloor::Clean => "clean",
            TaintFloor::Observed => "observed",
            TaintFloor::Suspect => "suspect",
            TaintFloor::Hostile => "hostile",
        }
    }

    /// Parse a policy-text floor name.
    pub fn from_name(name: &str) -> Option<TaintFloor> {
        match name {
            "clean" => Some(TaintFloor::Clean),
            "observed" => Some(TaintFloor::Observed),
            "suspect" => Some(TaintFloor::Suspect),
            "hostile" => Some(TaintFloor::Hostile),
            _ => None,
        }
    }
}

/// A label as carried by a message: the sensitivity leg (the
/// existing [`Label`]) plus provenance, capability, and the taint
/// floor. Labels combine only through [`CarriedLabel::join`] and
/// [`CarriedLabel::join_ingress`]; both can only narrow authority.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CarriedLabel {
    /// Audience × trust (the design's sensitivity leg).
    pub label: Label,
    /// Where the content came from.
    pub provenance: ProvenanceSet,
    /// What the message may still trigger.
    pub caps: CapabilitySet,
    /// The conservative taint floor.
    pub floor: TaintFloor,
}

impl CarriedLabel {
    /// The start label of a flow: the given sensitivity label, no
    /// lineage yet, the policy's static grant as caps, floor
    /// `Clean`.
    pub fn start(label: Label, grant: &CapabilitySet) -> CarriedLabel {
        CarriedLabel {
            label,
            provenance: ProvenanceSet::empty(),
            caps: grant.clone(),
            floor: TaintFloor::Clean,
        }
    }

    /// The carried reading of a bare sensitivity label — what a
    /// pre-label-plane snapshot asserts: its audience and trust,
    /// and nothing about the new components. Provenance is empty,
    /// caps are empty (an unlabelled arrival carries no authority),
    /// floor is `Clean` only in the sense that nothing has been
    /// recorded against it — enforcement treats the empty caps as
    /// the operative fact.
    pub fn from_label(label: Label) -> CarriedLabel {
        CarriedLabel {
            label,
            provenance: ProvenanceSet::empty(),
            caps: CapabilitySet::empty(),
            floor: TaintFloor::Clean,
        }
    }

    /// The join (R-JOIN): provenance unions, audience intersects,
    /// trust lowers, caps intersect with each other *and* with the
    /// emitter's static grant, floor takes the max. If the joined
    /// provenance is truncated, the floor rises to at least
    /// `Suspect`. No component of the result is wider than the
    /// corresponding component of either input.
    pub fn join(&self, other: &CarriedLabel, emitter_grant: &CapabilitySet) -> CarriedLabel {
        let provenance = self.provenance.join(&other.provenance);
        let mut floor = self.floor.max(other.floor);
        if provenance.truncated {
            floor = floor.max(TaintFloor::Suspect);
        }
        CarriedLabel {
            label: self.label.join(&other.label),
            provenance,
            caps: self.caps.intersect(&other.caps).intersect(emitter_grant),
            floor,
        }
    }

    /// Join one ingress event into this label: the source is added
    /// to the provenance, caps are intersected with the ingress
    /// channel's grant (empty for content ingress — tool outputs,
    /// file reads, external material), and the floor rises to at
    /// least the channel's ingress prior. The sensitivity leg is
    /// untouched here: the fold joins the ingress event's declared
    /// delta into it separately, as it always has.
    pub fn join_ingress(
        &self,
        source: &str,
        grant: &CapabilitySet,
        prior: TaintFloor,
    ) -> CarriedLabel {
        let provenance = self.provenance.with_source(source);
        let mut floor = self.floor.max(prior);
        if provenance.truncated {
            floor = floor.max(TaintFloor::Suspect);
        }
        CarriedLabel {
            label: self.label.clone(),
            provenance,
            caps: self.caps.intersect(grant),
            floor,
        }
    }

    /// Does this label carry every capability in `req`?
    pub fn satisfies(&self, req: &CapabilitySet) -> bool {
        self.caps.contains_all(req)
    }

    /// Is `self` at least as restrictive as `other` in every
    /// component (audience ⊆, trust ≤, provenance ⊇, caps ⊆,
    /// floor ≥)? The monotonicity predicate: a join's result must
    /// satisfy `joined.is_at_most(input)` for every input.
    pub fn is_at_most(&self, other: &CarriedLabel) -> bool {
        self.label.is_at_most(&other.label)
            && self.provenance.is_superset_of(&other.provenance)
            && other.caps.contains_all(&self.caps)
            && self.floor >= other.floor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::label::ReaderSet;

    fn label(readers: &[&str], trust: usize) -> Label {
        Label {
            readers: ReaderSet::Only(
                readers.iter().map(|name| (*name).to_string()).collect(),
            ),
            trust,
        }
    }

    fn caps(names: &[&str]) -> CapabilitySet {
        CapabilitySet::from_names(
            &names
                .iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<String>>(),
        )
    }

    fn carried(trust: usize, cap_names: &[&str], floor: TaintFloor) -> CarriedLabel {
        CarriedLabel {
            label: label(&["a@x", "b@x"], trust),
            provenance: ProvenanceSet::empty(),
            caps: caps(cap_names),
            floor,
        }
    }

    #[test]
    fn join_intersects_caps_and_grant_and_takes_max_floor() {
        let grant = caps(&["read", "dispatch"]);
        let left = carried(1, &["read", "dispatch", "write"], TaintFloor::Observed);
        let right = carried(0, &["read", "write"], TaintFloor::Suspect);
        let joined = left.join(&right, &grant);
        // ∩ of {read,dispatch,write}, {read,write}, grant {read,dispatch}.
        assert_eq!(joined.caps, caps(&["read"]));
        assert_eq!(joined.floor, TaintFloor::Suspect);
        assert_eq!(joined.label.trust, 0);
    }

    #[test]
    fn join_never_widens_any_component() {
        let grant = caps(&["read", "write", "dispatch"]);
        let mut left = carried(2, &["read", "write"], TaintFloor::Clean);
        left.provenance = left.provenance.with_source("operator");
        let mut right = carried(1, &["write", "dispatch"], TaintFloor::Observed);
        right.provenance = right.provenance.with_source("tool:checks");
        let joined = left.join(&right, &grant);
        assert!(joined.is_at_most(&left), "join widened vs left: {joined:?}");
        assert!(joined.is_at_most(&right), "join widened vs right: {joined:?}");
        assert!(joined.provenance.contains("operator"));
        assert!(joined.provenance.contains("tool:checks"));
    }

    #[test]
    fn ingress_with_empty_grant_clears_caps() {
        let start = CarriedLabel::start(label(&["a@x"], 1), &caps(&["read", "dispatch"]));
        let after = start.join_ingress("external:feed", &CapabilitySet::empty(), TaintFloor::Suspect);
        assert!(after.caps.is_empty());
        assert_eq!(after.floor, TaintFloor::Suspect);
        assert!(after.provenance.contains("external:feed"));
        // The sensitivity leg is not the ingress step's business.
        assert_eq!(after.label, start.label);
    }

    #[test]
    fn provenance_overflow_truncates_and_raises_floor() {
        let mut set = ProvenanceSet::empty();
        for index in 0..PROVENANCE_SOURCES_MAX {
            set = set.with_source(&format!("tool:t{index}"));
        }
        assert!(!set.truncated);
        assert_eq!(set.sources.len(), PROVENANCE_SOURCES_MAX);
        let overflow = set.with_source("tool:one-too-many");
        assert!(overflow.truncated);
        assert_eq!(overflow.sources.len(), PROVENANCE_SOURCES_MAX);
        assert!(!overflow.contains("tool:one-too-many"));
        // Through a label, truncation costs floor standing.
        let mut full = CarriedLabel::start(label(&["a@x"], 1), &caps(&["read"]));
        full.provenance = overflow;
        let joined = full.join_ingress("tool:another", &caps(&["read"]), TaintFloor::Clean);
        assert!(joined.provenance.truncated);
        assert!(joined.floor >= TaintFloor::Suspect);
    }

    #[test]
    fn floor_names_round_trip() {
        for floor in [
            TaintFloor::Clean,
            TaintFloor::Observed,
            TaintFloor::Suspect,
            TaintFloor::Hostile,
        ] {
            assert_eq!(TaintFloor::from_name(floor.name()), Some(floor));
        }
        assert_eq!(TaintFloor::from_name("murky"), None);
    }

    #[test]
    fn satisfies_reports_missing_tokens_sorted() {
        let label = carried(1, &["read"], TaintFloor::Clean);
        let req = caps(&["dispatch", "read", "send:ext"]);
        assert!(!label.satisfies(&req));
        assert_eq!(
            label.caps.missing(&req),
            vec!["dispatch".to_string(), "send:ext".to_string()]
        );
        assert!(label.satisfies(&caps(&["read"])));
    }
}
