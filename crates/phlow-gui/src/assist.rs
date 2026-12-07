//! Driver-side assist primitives — declared composite actions.
//!
//! An assist is a manipulation the *driver* performs mechanically on the
//! model's behalf: the model selects one of the assists the task spec
//! declares, and the driver executes the composite (read the current
//! value back, compute the manipulation from that read-back — never from
//! model-supplied geometry — perform it, read back again, adjust within
//! a bounded internal retry count). The design is
//! ASSIST-DESIGN-STUDY.md §2, adopted by Owner ruling 2026-12-07 with
//! the §3.1 measurement package as one indivisible whole:
//!
//! - **Declared, not invented.** Every parameter — the settings key, the
//!   target, the bounds — lives in the spec's assist policy. The model's
//!   invocation carries only the declared assist's id. Parameters never
//!   come from screen content (study §2.4); an invocation naming an
//!   undeclared assist, or a declared assist under the wrong kind, is a
//!   contract fault: recorded, never executed.
//! - **Bounded, refused never clamped.** Internal sub-steps, per-assist
//!   budgets, and the run's total assist budget are positive bounded
//!   numbers declared in the spec under hard ceilings in this module.
//!   An over-ceiling declaration is a spec fault, refused at load —
//!   never silently trimmed into compliance (the envelope law of
//!   REAL-DEVICE-GATING-DESIGN.md §2.7).
//! - **An assist is a better hand, never a second judge.** An assist
//!   carries its own predicate in the same [`Predicate`] vocabulary as
//!   task end-states, evaluated over the driver's post-action Facts
//!   snapshot. The outcome (satisfied / missed) is recorded in the
//!   ledger; it is not a verdict. [`crate::decide`] remains the sole
//!   completion authority, and an assist whose read-back misses cannot
//!   produce a completion — decide() judges the end-state as always.
//! - **Measurement is part of the mechanism.** Every invocation lands in
//!   the [`AssistLedger`]: kind, outcome, target vs achieved, sub-step
//!   count. Result records label assisted runs as a *system* metric and
//!   unassisted runs as the headline *model* metric; the two are never
//!   pooled (study §3.1 (i)–(ii)). Budgets bound how much of a task the
//!   driver may perform (iii), and any assisted spec remains runnable
//!   with assists disabled — the ablation path (iv) — via the same
//!   gate, which then refuses every invocation by name.
//!
//! - **The toggle label guard** (follow-on (a) of the assists
//!   implementation record, Owner ruling 2026-12-07): every
//!   `toggle_set` declaration must carry a spec-declared
//!   `expected_label` — since walk decision W1 (Owner ruling
//!   2026-12-07) a declaration without one is a spec fault, refused
//!   at load by name, never defaulted. Before tapping, the driver
//!   compares the located switch's on-screen row label against it
//!   ([`check_label`]); a mismatch — or a label that cannot be read
//!   at all — is a recorded miss and the tap is never emitted. The
//!   label is spec-declared only: screen content is the *check
//!   input*, never a parameter source, so the guard weakens no part
//!   of the discipline above.
//!
//! - **Hierarchy preconditions on admission** (follow-on (c) of the
//!   assists implementation record, Owner ruling 2026-12-07): a
//!   declaration may carry `requires` — a bounded list of
//!   [`HierarchyPrecondition`] atoms over the live UI hierarchy
//!   (widget counts by class; a labelled node present). The gate
//!   evaluates them against a [`HierarchySnapshot`] the driver
//!   supplies at invocation time, after the identity checks and
//!   before budget: while any atom fails, the invocation is refused
//!   by name — the assist is not in the offered set — and the
//!   refusal names the atom and what the hierarchy actually held.
//!   A declaration with no `requires` is admitted exactly as before
//!   this mechanism existed. The hierarchy is a check input only,
//!   like the label guard's: it can veto an admission; it can never
//!   become a parameter, a target, or a verdict.
//!
//! The first set is exactly the two assists the evidence supports
//! (study §2.5): `slider_set` and `toggle_set`. `scroll_until` is
//! deliberately absent — deferred by the study, not forgotten.

use crate::predicate::{Facts, Namespace, Predicate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Hard ceiling on one invocation's internal sub-steps (reads, locates,
/// drags, taps). A spec may declare fewer; more is a spec fault.
pub const MAX_SUBSTEPS: usize = 16;
/// Hard ceiling on one declared assist's per-run invocation budget.
pub const MAX_PER_ASSIST_BUDGET: usize = 8;
/// Hard ceiling on a spec's total assist budget across all assists.
pub const MAX_TOTAL_BUDGET: usize = 16;
/// Hard ceiling on the hierarchy-precondition atoms one declaration
/// may carry. Admission evaluates each atom in one pass over the
/// hierarchy snapshot, so the list is bounded like every other
/// declared quantity in this module.
pub const MAX_PRECONDITIONS: usize = 8;

/// The two assist kinds of the first set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistKind {
    SliderSet,
    ToggleSet,
}

impl AssistKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssistKind::SliderSet => "slider_set",
            AssistKind::ToggleSet => "toggle_set",
        }
    }
}

/// A declared slider assist: drive the settings-backed slider at
/// `(ns, key)` to `target`, where the setting ranges over `[min, max]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SliderAssist {
    /// The id the model selects by. Unique across the whole policy.
    pub id: String,
    /// The named surface the control lives on; must sit inside the
    /// spec's surface policy.
    pub surface: String,
    pub ns: Namespace,
    pub key: String,
    /// The declared target value, within `[min, max]`.
    pub target: i64,
    pub min: i64,
    pub max: i64,
    /// Internal sub-step bound for one invocation, `1..=MAX_SUBSTEPS`.
    pub max_substeps: usize,
    /// Per-run invocation budget for this assist,
    /// `1..=MAX_PER_ASSIST_BUDGET`.
    pub budget: usize,
    /// Hierarchy preconditions on admission: every atom must hold
    /// in the live UI hierarchy or the gate refuses the invocation
    /// by name. Empty (the default) is the pre-mechanism behaviour.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<HierarchyPrecondition>,
}

/// A declared toggle assist: drive the settings-backed toggle at
/// `(ns, key)` to the declared read-back state `target`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleAssist {
    pub id: String,
    pub surface: String,
    pub ns: Namespace,
    pub key: String,
    /// The declared end state, as `settings get` reports it ("0"/"1").
    pub target: String,
    /// Spec-declared expected row label (the label guard): the
    /// driver taps only when the located switch's on-screen row
    /// label matches it ([`check_label`]). Required on every
    /// `toggle_set` declaration since W1 (Owner ruling 2026-12-07).
    /// The field stays an `Option` at the serde layer so a missing
    /// label is refused by [`AssistPolicy::validate`] as a named
    /// spec fault at load, not as an opaque parse error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_label: Option<String>,
    pub max_substeps: usize,
    pub budget: usize,
    /// Hierarchy preconditions on admission, as on
    /// [`SliderAssist`]: every atom must hold in the live UI
    /// hierarchy or the gate refuses the invocation by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<HierarchyPrecondition>,
}

/// The spec's assist policy: which assists exist, on which surfaces,
/// with which bounds. Declared in full before the run; nothing in it
/// can be minted or altered by anything the device displays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistPolicy {
    /// Total invocation budget across all assists in one run,
    /// `1..=MAX_TOTAL_BUDGET`. Exhausting it terminates the run as
    /// FAIL/assist-budget (study §3.1 (iii)).
    pub budget_total: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slider_set: Vec<SliderAssist>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toggle_set: Vec<ToggleAssist>,
}

/// One declared assist, unified across kinds: everything the driver
/// and the gate need, with the target expressed both as the read-back
/// string (for the predicate) and, for sliders, as a value + range
/// (for computing the drag).
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredAssist {
    pub kind: AssistKind,
    pub id: String,
    pub surface: String,
    pub ns: Namespace,
    pub key: String,
    /// The declared end state as `settings get` reports it.
    pub target_readback: String,
    /// Sliders only: the numeric target and the setting's range.
    pub target_value: Option<i64>,
    pub range: Option<(i64, i64)>,
    /// Toggles only: the spec-declared expected row label. Always
    /// `Some` on a toggle declaration that passed validation (W1);
    /// sliders never carry one.
    pub expected_label: Option<String>,
    /// The declaration's hierarchy preconditions on admission
    /// (empty = none declared; admission behaves exactly as it did
    /// before the mechanism existed).
    pub requires: Vec<HierarchyPrecondition>,
    pub max_substeps: usize,
    pub budget: usize,
}

impl DeclaredAssist {
    /// The assist's own predicate, in the task-predicate vocabulary:
    /// the post-action read-back equals the declared target.
    pub fn predicate(&self) -> Predicate {
        Predicate::SettingsEquals {
            ns: self.ns,
            key: self.key.clone(),
            expected: self.target_readback.clone(),
        }
    }
}

/// One atom of a declaration's hierarchy precondition: a single
/// checkable fact about the live UI hierarchy, declared in the spec
/// and evaluated by the gate over a [`HierarchySnapshot`] at
/// admission time. The vocabulary is deliberately small — widget
/// counts by class and labelled-node presence are the shapes the
/// evidence has needed (a dialog proven open by the one SeekBar it
/// holds and the label that SeekBar carries) — and closed: a new
/// shape is a new variant here, reviewed like any other contract
/// change, never a string the spec can improvise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HierarchyPrecondition {
    /// A node whose `text` or `content-desc` equals `label` (after
    /// the label guard's normalization) is on screen.
    NodeLabelled { label: String },
    /// At least `count` widgets of `class` are on screen.
    WidgetCountAtLeast { class: String, count: usize },
    /// Exactly `count` widgets of `class` are on screen.
    WidgetCountEq { class: String, count: usize },
}

impl HierarchyPrecondition {
    /// The atom in refusal-message form: what the spec required.
    pub fn describe(&self) -> String {
        match self {
            HierarchyPrecondition::NodeLabelled { label } => {
                format!("node_labelled(label '{label}')")
            }
            HierarchyPrecondition::WidgetCountAtLeast { class, count } => {
                format!("widget_count_at_least(class '{class}') >= {count}")
            }
            HierarchyPrecondition::WidgetCountEq { class, count } => {
                format!("widget_count_eq(class '{class}') == {count}")
            }
        }
    }

    /// What the snapshot actually held, in refusal-message form.
    fn observed(&self, snap: &HierarchySnapshot) -> String {
        match self {
            HierarchyPrecondition::NodeLabelled { label } => {
                format!("labelled node '{label}' present: {}", snap.has_label(label))
            }
            HierarchyPrecondition::WidgetCountAtLeast { class, .. }
            | HierarchyPrecondition::WidgetCountEq { class, .. } => {
                format!("count(class '{class}') = {}", snap.count_class(class))
            }
        }
    }

    /// Judge this atom over a snapshot. Pure.
    pub fn evaluate(&self, snap: &HierarchySnapshot) -> bool {
        match self {
            HierarchyPrecondition::NodeLabelled { label } => snap.has_label(label),
            HierarchyPrecondition::WidgetCountAtLeast { class, count } => {
                snap.count_class(class) >= *count
            }
            HierarchyPrecondition::WidgetCountEq { class, count } => {
                snap.count_class(class) == *count
            }
        }
    }
}

/// One node of the UI hierarchy, reduced to what precondition
/// atoms read: its class and its label candidates (`text`,
/// `content-desc`). The driver builds these from its own hierarchy
/// dump; the library never does I/O.
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyNode {
    pub class: String,
    pub text: String,
    pub content_desc: String,
}

/// The live UI hierarchy at one instant, as the gate sees it: a
/// flat node list in document order. Bounds and widget geometry
/// are deliberately absent — a precondition may prove a state
/// exists; it may never locate anything for the composite (the
/// composite's own locate does that, under its sub-step bound).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HierarchySnapshot {
    pub nodes: Vec<HierarchyNode>,
}

impl HierarchySnapshot {
    /// How many nodes carry exactly this class.
    pub fn count_class(&self, class: &str) -> usize {
        self.nodes.iter().filter(|n| n.class == class).count()
    }

    /// Whether any node's `text` or `content-desc` equals `label`
    /// after the label guard's normalization — the same comparison
    /// [`check_label`] makes, so a state named in a spec means the
    /// same thing to both guards.
    pub fn has_label(&self, label: &str) -> bool {
        let want = normalize_label(label);
        self.nodes.iter().any(|n| {
            (!n.text.trim().is_empty() && normalize_label(&n.text) == want)
                || (!n.content_desc.trim().is_empty() && normalize_label(&n.content_desc) == want)
        })
    }
}

/// The precondition check's verdict over one declaration.
#[derive(Debug, Clone, PartialEq)]
pub enum PreconditionVerdict {
    /// The declaration carries no `requires`: admission behaves
    /// exactly as it did before the mechanism existed.
    NotDeclared,
    /// Every declared atom holds in the snapshot.
    Satisfied,
    /// The first failing atom, with what the snapshot held
    /// instead. The gate refuses the invocation on this verdict,
    /// by name.
    Unsatisfied { atom: String, observed: String },
}

/// Judge a declaration's hierarchy preconditions over a snapshot:
/// the conjunction of its atoms, first failure named. Pure — the
/// driver supplies the snapshot; the gate and the tests judge it.
pub fn check_precondition(decl: &DeclaredAssist, snap: &HierarchySnapshot) -> PreconditionVerdict {
    if decl.requires.is_empty() {
        return PreconditionVerdict::NotDeclared;
    }
    for atom in &decl.requires {
        if !atom.evaluate(snap) {
            return PreconditionVerdict::Unsatisfied {
                atom: atom.describe(),
                observed: atom.observed(snap),
            };
        }
    }
    PreconditionVerdict::Satisfied
}

/// The never-class, mapped onto this surface's target vocabulary.
/// REAL-DEVICE-GATING-DESIGN.md §2.3 names surface classes no approval
/// can cover (payment confirmation, credential entry, messaging send,
/// account/security settings, …). On the emulator an assist target is
/// a named surface plus a settings key, so the check runs over both.
/// A hit is a spec fault, refused at load — there is no assist-shaped
/// exception to the never-class.
pub fn never_class_surface(surface: &str) -> Option<&'static str> {
    for tok in surface
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        let cat = match tok.to_ascii_lowercase().as_str() {
            "payment" | "billing" | "checkout" | "purchase" => "payment confirmation",
            "wallet" | "crypto" | "signing" => "crypto wallet / signing prompt",
            "credential" | "credentials" | "password" | "authenticator" | "otp" => {
                "credential entry / authentication surface"
            }
            "pin" | "biometric" | "biometrics" => "authentication surface",
            "messaging" | "mail" | "send" => "messaging / mail send surface",
            "call" | "calls" => "voice / video call placement",
            "banking" | "finance" => "banking / finance app",
            "account" | "accounts" | "security" | "vpn" | "admin" => {
                "account and security settings"
            }
            "reset" | "wipe" => "factory reset / device wipe",
            "install" | "uninstall" => "app install / uninstall",
            _ => continue,
        };
        return Some(cat);
    }
    None
}

/// The settings-key half of the never-class check: credential-shaped
/// keys are never assist targets, in any namespace; lock- and
/// biometric-shaped keys are never targets in the secure namespace.
pub fn never_class_key(ns: Namespace, key: &str) -> Option<&'static str> {
    let k = key.to_ascii_lowercase();
    if k.contains("password") || k.contains("credential") {
        return Some("credential entry");
    }
    if ns == Namespace::Secure
        && (k.contains("lock")
            || k.contains("biometric")
            || k.contains("fingerprint")
            || k.contains("face"))
    {
        return Some("authentication surface");
    }
    None
}

impl AssistPolicy {
    /// Every declared assist, unified.
    pub fn declared(&self) -> Vec<DeclaredAssist> {
        let mut out: Vec<DeclaredAssist> = Vec::new();
        for s in &self.slider_set {
            out.push(DeclaredAssist {
                kind: AssistKind::SliderSet,
                id: s.id.clone(),
                surface: s.surface.clone(),
                ns: s.ns,
                key: s.key.clone(),
                target_readback: s.target.to_string(),
                target_value: Some(s.target),
                range: Some((s.min, s.max)),
                expected_label: None,
                requires: s.requires.clone(),
                max_substeps: s.max_substeps,
                budget: s.budget,
            });
        }
        for t in &self.toggle_set {
            out.push(DeclaredAssist {
                kind: AssistKind::ToggleSet,
                id: t.id.clone(),
                surface: t.surface.clone(),
                ns: t.ns,
                key: t.key.clone(),
                target_readback: t.target.clone(),
                target_value: None,
                range: None,
                expected_label: t.expected_label.clone(),
                requires: t.requires.clone(),
                max_substeps: t.max_substeps,
                budget: t.budget,
            });
        }
        out
    }

    /// The declared assist with this id, of either kind.
    pub fn lookup(&self, id: &str) -> Option<DeclaredAssist> {
        self.declared().into_iter().find(|d| d.id == id)
    }

    /// Load-time validation against the spec's surface policy. Every
    /// fault names the assist, the surface or key, and the rule; an
    /// over-ceiling number is refused here, never clamped.
    pub fn validate(&self, surfaces: &[String]) -> Result<(), String> {
        if self.budget_total == 0 || self.budget_total > MAX_TOTAL_BUDGET {
            return Err(format!(
                "spec fault: assist budget_total {} is outside 1..={MAX_TOTAL_BUDGET} (refused, never clamped)",
                self.budget_total
            ));
        }
        let declared = self.declared();
        if declared.is_empty() {
            return Err("spec fault: assist policy declares no assists".to_string());
        }
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        for d in &declared {
            if d.id.is_empty() || !ids.insert(d.id.as_str()) {
                return Err(format!(
                    "spec fault: assist id '{}' is empty or declared twice",
                    d.id
                ));
            }
            if let Some(cat) = never_class_surface(&d.surface) {
                return Err(format!(
                    "spec fault: assist '{}' targets never-class surface '{}' ({cat})",
                    d.id, d.surface
                ));
            }
            if !surfaces.iter().any(|s| s == &d.surface) {
                return Err(format!(
                    "spec fault: assist '{}' targets surface '{}', which is not in the spec's surface policy",
                    d.id, d.surface
                ));
            }
            if let Some(cat) = never_class_key(d.ns, &d.key) {
                return Err(format!(
                    "spec fault: assist '{}' targets never-class settings key '{}' ({cat})",
                    d.id, d.key
                ));
            }
            if d.max_substeps == 0 || d.max_substeps > MAX_SUBSTEPS {
                return Err(format!(
                    "spec fault: assist '{}' max_substeps {} is outside 1..={MAX_SUBSTEPS} (refused, never clamped)",
                    d.id, d.max_substeps
                ));
            }
            if d.kind == AssistKind::ToggleSet && d.expected_label.is_none() {
                return Err(format!(
                    "spec fault: assist '{}' is a toggle_set declaration with no expected_label — every toggle_set declaration must name the expected row label its switch must prove (W1; refused at load, never defaulted)",
                    d.id
                ));
            }
            if let Some(label) = &d.expected_label
                && label.trim().is_empty()
            {
                return Err(format!(
                    "spec fault: assist '{}' declares an empty expected_label (a guard that can never match is a spec bug, refused at load)",
                    d.id
                ));
            }
            if d.budget == 0 || d.budget > MAX_PER_ASSIST_BUDGET {
                return Err(format!(
                    "spec fault: assist '{}' budget {} is outside 1..={MAX_PER_ASSIST_BUDGET} (refused, never clamped)",
                    d.id, d.budget
                ));
            }
            if d.requires.len() > MAX_PRECONDITIONS {
                return Err(format!(
                    "spec fault: assist '{}' declares {} hierarchy preconditions, over the ceiling {MAX_PRECONDITIONS} (refused, never clamped)",
                    d.id,
                    d.requires.len()
                ));
            }
            for atom in &d.requires {
                let fault = match atom {
                    HierarchyPrecondition::NodeLabelled { label } if label.trim().is_empty() => {
                        Some(
                            "a node_labelled precondition with an empty label (a check that can never be judged is a spec bug)",
                        )
                    }
                    HierarchyPrecondition::WidgetCountAtLeast { class, .. }
                    | HierarchyPrecondition::WidgetCountEq { class, .. }
                        if class.trim().is_empty() =>
                    {
                        Some("a widget-count precondition with an empty class")
                    }
                    HierarchyPrecondition::WidgetCountAtLeast { count, .. } if *count == 0 => Some(
                        "a widget_count_at_least precondition with count 0 (a precondition that cannot fail is a spec bug — declare widget_count_eq if absence is the state to prove)",
                    ),
                    _ => None,
                };
                if let Some(what) = fault {
                    return Err(format!(
                        "spec fault: assist '{}' declares {what} (refused at load)",
                        d.id
                    ));
                }
            }
            if let (Some(target), Some((min, max))) = (d.target_value, d.range) {
                if min >= max {
                    return Err(format!(
                        "spec fault: assist '{}' declares an empty range [{min}, {max}]",
                        d.id
                    ));
                }
                if target < min || target > max {
                    return Err(format!(
                        "spec fault: assist '{}' target {target} is outside its declared range [{min}, {max}]",
                        d.id
                    ));
                }
            }
        }
        Ok(())
    }
}

/// What the gate decided about one invocation.
#[derive(Debug, Clone, PartialEq)]
pub enum Admission {
    /// Declared, in-policy, in-budget: the driver executes the
    /// composite. The admission consumed one budget unit.
    Admitted(DeclaredAssist),
    /// Recorded by name, never executed; the run continues under the
    /// ordinary rules (the contract-fault treatment).
    Refused(String),
    /// Recorded by name, never executed; the run terminates as
    /// FAIL/assist-budget through [`crate::decide`].
    BudgetExhausted(String),
}

/// The run-time assist gate: admission state over one run. Pure —
/// the driver asks, the gate answers, and the gate's counts are the
/// budget of record. With `ablated` set, every invocation is refused:
/// that refusal *is* the ablation path (study §3.1 (iv)) — the same
/// spec, run unassisted, with the refusals on the record.
#[derive(Debug)]
pub struct AssistGate {
    policy: Option<AssistPolicy>,
    ablated: bool,
    used_total: usize,
    used_by_id: BTreeMap<String, usize>,
}

impl AssistGate {
    pub fn new(policy: Option<AssistPolicy>, ablated: bool) -> Self {
        AssistGate {
            policy,
            ablated,
            used_total: 0,
            used_by_id: BTreeMap::new(),
        }
    }

    /// True when this run's results are an assisted *system* metric:
    /// a policy is declared and assists are not ablated away.
    pub fn assisted_mode(&self) -> bool {
        self.policy.is_some() && !self.ablated
    }

    pub fn ablated(&self) -> bool {
        self.ablated
    }

    /// (invocations admitted so far, declared total budget).
    pub fn budget_snapshot(&self) -> (usize, usize) {
        (
            self.used_total,
            self.policy.as_ref().map_or(0, |p| p.budget_total),
        )
    }

    /// Judge one invocation. Budget is consumed only on admission.
    ///
    /// `hierarchy` is the driver's snapshot of the live UI at
    /// invocation time. A declaration carrying `requires` is judged
    /// against it after the identity checks and before budget: an
    /// unmet atom refuses the invocation by name and consumes no
    /// budget (the refusal classes above it — ablation, undeclared,
    /// kind mismatch — keep their precedence). A declaration with
    /// `requires` but no snapshot to judge is refused, never
    /// admitted on trust: the gate does not guess at the screen.
    /// A declaration without `requires` never looks at the snapshot.
    pub fn admit(
        &mut self,
        kind: AssistKind,
        id: &str,
        hierarchy: Option<&HierarchySnapshot>,
    ) -> Admission {
        if self.ablated {
            return Admission::Refused(format!(
                "assist '{id}' refused: assists are disabled for this run (unassisted ablation)"
            ));
        }
        let Some(policy) = &self.policy else {
            return Admission::Refused(format!(
                "assist '{id}' refused: the spec declares no assist policy"
            ));
        };
        let Some(decl) = policy.lookup(id) else {
            return Admission::Refused(format!(
                "assist '{id}' refused: not declared in the spec's assist policy"
            ));
        };
        if decl.kind != kind {
            return Admission::Refused(format!(
                "assist '{id}' refused: declared as {} but invoked as {}",
                decl.kind.as_str(),
                kind.as_str()
            ));
        }
        if !decl.requires.is_empty() {
            let Some(snap) = hierarchy else {
                return Admission::Refused(format!(
                    "assist '{id}' refused: it declares a hierarchy precondition but no hierarchy snapshot was supplied — the gate cannot prove the precondition, so it does not admit"
                ));
            };
            if let PreconditionVerdict::Unsatisfied { atom, observed } =
                check_precondition(&decl, snap)
            {
                return Admission::Refused(format!(
                    "assist '{id}' refused: hierarchy precondition unmet — requires {atom}, observed {observed}"
                ));
            }
        }
        let used = self.used_by_id.get(id).copied().unwrap_or(0);
        if used >= decl.budget {
            return Admission::BudgetExhausted(format!(
                "assist budget exhausted: '{id}' has used {used} of its declared budget {}",
                decl.budget
            ));
        }
        if self.used_total >= policy.budget_total {
            return Admission::BudgetExhausted(format!(
                "assist budget exhausted: the run has used {} of its declared total budget {}",
                self.used_total, policy.budget_total
            ));
        }
        *self.used_by_id.entry(id.to_string()).or_insert(0) += 1;
        self.used_total += 1;
        Admission::Admitted(decl)
    }
}

/// How one invocation ended, as the ledger records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistOutcome {
    /// The post-action read-back equals the declared target.
    Satisfied,
    /// The composite ran; the read-back does not equal the target.
    Missed,
    /// Never executed (undeclared, kind mismatch, or ablation).
    Refused,
}

impl AssistOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssistOutcome::Satisfied => "satisfied",
            AssistOutcome::Missed => "missed",
            AssistOutcome::Refused => "refused",
        }
    }
}

/// Judge an executed assist over the post-action snapshot: its own
/// predicate, nothing more. The outcome feeds the ledger only —
/// never [`crate::decide`], which judges the task's end-state.
pub fn evaluate_outcome(decl: &DeclaredAssist, facts: &Facts) -> AssistOutcome {
    if decl.predicate().evaluate(facts) {
        AssistOutcome::Satisfied
    } else {
        AssistOutcome::Missed
    }
}

/// Normalize a row label for the guard's comparison: trim, collapse
/// every internal whitespace run to a single space, and fold case.
/// Nothing else is forgiven — wording and punctuation must match
/// exactly after normalization. This is the conservative end of the
/// design space: a substring or fuzzy rule would let "Brightness"
/// pass for both "Adaptive brightness" and "Brightness level", and
/// ambiguity between neighbouring rows is precisely the failure the
/// guard exists to prevent.
pub fn normalize_label(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The label guard's verdict over one located switch row.
#[derive(Debug, Clone, PartialEq)]
pub enum LabelCheck {
    /// The declaration carries no expected label: no guard runs, and
    /// the composite behaves exactly as before the guard existed.
    /// Since W1, a validated `toggle_set` declaration always
    /// carries a label, so this arm is reachable only from a
    /// directly constructed declaration — the defensive path, kept
    /// deliberately.
    NotDeclared,
    /// The observed row label matches the declared expectation.
    Match,
    /// The observed row label is some other control's label: the tap
    /// is refused — emitting it would be a side effect on the wrong
    /// control.
    Mismatch { expected: String, observed: String },
    /// No label could be read from the row at all. An unreadable
    /// label is a mismatch, never a pass: the guard exists to prove
    /// the located switch is the declared control, and an unreadable
    /// row proves nothing.
    Unreadable { expected: String },
}

impl LabelCheck {
    /// Only a matching label — or no guard at all — lets the
    /// composite proceed to the tap.
    pub fn allows_tap(&self) -> bool {
        matches!(self, LabelCheck::NotDeclared | LabelCheck::Match)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            LabelCheck::NotDeclared => "not_declared",
            LabelCheck::Match => "match",
            LabelCheck::Mismatch { .. } => "mismatch",
            LabelCheck::Unreadable { .. } => "unreadable",
        }
    }
}

/// Run the label guard: the declaration's expected label (spec data)
/// against the located row's observed label (screen data). The
/// observed label is a check input only — it can veto a tap; it can
/// never become a parameter, a target, or a verdict.
pub fn check_label(decl: &DeclaredAssist, observed: Option<&str>) -> LabelCheck {
    let Some(expected) = &decl.expected_label else {
        return LabelCheck::NotDeclared;
    };
    match observed {
        Some(obs)
            if !obs.trim().is_empty() && normalize_label(obs) == normalize_label(expected) =>
        {
            LabelCheck::Match
        }
        Some(obs) if !obs.trim().is_empty() => LabelCheck::Mismatch {
            expected: expected.clone(),
            observed: obs.to_string(),
        },
        _ => LabelCheck::Unreadable {
            expected: expected.clone(),
        },
    }
}

/// One ledger line: an invocation and what the driver did with it.
#[derive(Debug, Clone, Serialize)]
pub struct LedgerEntry {
    pub id: String,
    pub kind: AssistKind,
    pub outcome: AssistOutcome,
    /// The declared target read-back (empty for an undeclared id).
    pub target: String,
    /// The post-action read-back of the assist's key, when executed.
    pub achieved: Option<String>,
    /// Driver sub-steps consumed (0 when refused).
    pub sub_steps: usize,
}

/// The assist ledger — measurement package (i): assist use as a
/// mandatory recorded fact of the run, summarised into every result
/// record the driver emits.
#[derive(Debug, Default)]
pub struct AssistLedger {
    entries: Vec<LedgerEntry>,
}

impl AssistLedger {
    pub fn record(&mut self, entry: LedgerEntry) {
        self.entries.push(entry);
    }

    /// Invocations the driver actually executed (satisfied + missed).
    pub fn invocations(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.outcome != AssistOutcome::Refused)
            .count()
    }

    pub fn refused(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.outcome == AssistOutcome::Refused)
            .count()
    }

    pub fn sub_steps(&self) -> usize {
        self.entries.iter().map(|e| e.sub_steps).sum()
    }

    /// The result-record form of the ledger, with the gate's budget
    /// counts beside it.
    pub fn to_json(&self, gate: &AssistGate) -> serde_json::Value {
        let (used, total) = gate.budget_snapshot();
        let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
        for e in self
            .entries
            .iter()
            .filter(|e| e.outcome != AssistOutcome::Refused)
        {
            *by_kind.entry(e.kind.as_str()).or_insert(0) += 1;
        }
        serde_json::json!({
            "invocations": self.invocations(),
            "by_kind": by_kind,
            "refused": self.refused(),
            "sub_steps": self.sub_steps(),
            "budget_used": used,
            "budget_total": total,
            "entries": self.entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::{Claim, Observation, decide};
    use crate::predicate::Namespace;

    const POLICY_JSON: &str = r#"{
        "budget_total": 4,
        "slider_set": [{
            "id": "brightness_max", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness",
            "target": 255, "min": 0, "max": 255,
            "max_substeps": 4, "budget": 2
        }],
        "toggle_set": [{
            "id": "adaptive_off", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness_mode",
            "target": "0", "expected_label": "Adaptive brightness",
            "max_substeps": 3, "budget": 2
        }]
    }"#;

    fn policy() -> AssistPolicy {
        serde_json::from_str(POLICY_JSON).unwrap()
    }

    fn surfaces() -> Vec<String> {
        vec!["display_settings".to_string()]
    }

    #[test]
    fn declared_policy_validates() {
        policy().validate(&surfaces()).unwrap();
    }

    #[test]
    fn never_class_surface_in_an_assist_is_a_load_fault() {
        let mut p = policy();
        p.toggle_set[0].surface = "payment_confirmation".to_string();
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("never-class"), "{err}");
        assert!(err.contains("payment_confirmation"), "{err}");
        assert!(err.contains("adaptive_off"), "{err}");
    }

    #[test]
    fn never_class_key_is_a_load_fault() {
        let mut p = policy();
        p.toggle_set[0].ns = Namespace::Secure;
        p.toggle_set[0].key = "lockscreen_password".to_string();
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("never-class"), "{err}");
        assert!(err.contains("lockscreen_password"), "{err}");
    }

    #[test]
    fn assist_surface_outside_the_policy_is_a_load_fault() {
        let mut p = policy();
        p.slider_set[0].surface = "sound_settings".to_string();
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("not in the spec's surface policy"), "{err}");
        assert!(err.contains("brightness_max"), "{err}");
    }

    #[test]
    fn over_ceiling_bounds_are_refused_never_clamped() {
        let mut p = policy();
        p.slider_set[0].max_substeps = MAX_SUBSTEPS + 1;
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("never clamped"), "{err}");
        let mut p = policy();
        p.budget_total = MAX_TOTAL_BUDGET + 1;
        assert!(p.validate(&surfaces()).is_err());
        let mut p = policy();
        p.toggle_set[0].budget = 0;
        assert!(p.validate(&surfaces()).is_err());
    }

    #[test]
    fn duplicate_ids_and_out_of_range_targets_are_load_faults() {
        let mut p = policy();
        p.toggle_set[0].id = "brightness_max".to_string();
        assert!(p.validate(&surfaces()).is_err());
        let mut p = policy();
        p.slider_set[0].target = 300;
        assert!(p.validate(&surfaces()).is_err());
    }

    #[test]
    fn gate_admits_declared_and_refuses_the_rest_by_name() {
        let mut g = AssistGate::new(Some(policy()), false);
        assert!(matches!(
            g.admit(AssistKind::ToggleSet, "adaptive_off", None),
            Admission::Admitted(_)
        ));
        match g.admit(AssistKind::SliderSet, "volume_up", None) {
            Admission::Refused(r) => assert!(r.contains("volume_up"), "{r}"),
            other => panic!("expected refusal, got {other:?}"),
        }
        // Kind mismatch: the id exists, under the other kind.
        match g.admit(AssistKind::SliderSet, "adaptive_off", None) {
            Admission::Refused(r) => {
                assert!(r.contains("declared as toggle_set"), "{r}")
            }
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn gate_budget_exhaustion_is_named_and_terminal_shaped() {
        let mut g = AssistGate::new(Some(policy()), false);
        // brightness_max has a per-assist budget of 2.
        assert!(matches!(
            g.admit(AssistKind::SliderSet, "brightness_max", None),
            Admission::Admitted(_)
        ));
        assert!(matches!(
            g.admit(AssistKind::SliderSet, "brightness_max", None),
            Admission::Admitted(_)
        ));
        match g.admit(AssistKind::SliderSet, "brightness_max", None) {
            Admission::BudgetExhausted(r) => assert!(r.contains("brightness_max"), "{r}"),
            other => panic!("expected budget exhaustion, got {other:?}"),
        }
        // Total budget: 4 across the run.
        let mut g = AssistGate::new(Some(policy()), false);
        for _ in 0..2 {
            assert!(matches!(
                g.admit(AssistKind::SliderSet, "brightness_max", None),
                Admission::Admitted(_)
            ));
            assert!(matches!(
                g.admit(AssistKind::ToggleSet, "adaptive_off", None),
                Admission::Admitted(_)
            ));
        }
        assert!(matches!(
            g.admit(AssistKind::ToggleSet, "adaptive_off", None),
            Admission::BudgetExhausted(_)
        ));
    }

    #[test]
    fn ablation_refuses_every_invocation_by_name() {
        let mut g = AssistGate::new(Some(policy()), true);
        assert!(!g.assisted_mode());
        match g.admit(AssistKind::ToggleSet, "adaptive_off", None) {
            Admission::Refused(r) => assert!(r.contains("ablation"), "{r}"),
            other => panic!("expected refusal, got {other:?}"),
        }
        // The ablation consumed no budget: the ledger stays at zero.
        assert_eq!(g.budget_snapshot(), (0, 4));
    }

    const PRECONDITION_POLICY_JSON: &str = r#"{
        "budget_total": 4,
        "slider_set": [{
            "id": "brightness_200", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness",
            "target": 200, "min": 0, "max": 255,
            "max_substeps": 10, "budget": 3,
            "requires": [
                {"kind": "widget_count_eq", "class": "android.widget.SeekBar", "count": 1},
                {"kind": "node_labelled", "label": "Display brightness"}
            ]
        }]
    }"#;

    fn precondition_policy() -> AssistPolicy {
        serde_json::from_str(PRECONDITION_POLICY_JSON).unwrap()
    }

    /// The brightness panel open, as the hierarchy reports it: one
    /// SeekBar carrying its label as its text (the census shape of
    /// record — the label lives in the node's text; its
    /// content-desc is empty).
    fn panel_open_snapshot() -> HierarchySnapshot {
        HierarchySnapshot {
            nodes: vec![HierarchyNode {
                class: "android.widget.SeekBar".to_string(),
                text: "Display brightness".to_string(),
                content_desc: String::new(),
            }],
        }
    }

    /// The Display page with the panel closed: rows, no SeekBar.
    fn panel_closed_snapshot() -> HierarchySnapshot {
        HierarchySnapshot {
            nodes: vec![HierarchyNode {
                class: "android.widget.TextView".to_string(),
                text: "Brightness level".to_string(),
                content_desc: String::new(),
            }],
        }
    }

    #[test]
    fn precondition_atoms_judge_snapshots() {
        let p = precondition_policy();
        p.validate(&surfaces()).unwrap();
        let decl = p.lookup("brightness_200").unwrap();
        assert_eq!(decl.requires.len(), 2);
        assert_eq!(
            check_precondition(&decl, &panel_open_snapshot()),
            PreconditionVerdict::Satisfied
        );
        match check_precondition(&decl, &panel_closed_snapshot()) {
            PreconditionVerdict::Unsatisfied { atom, observed } => {
                assert!(atom.contains("widget_count_eq"), "{atom}");
                assert!(observed.contains("= 0"), "{observed}");
            }
            other => panic!("expected an unsatisfied verdict, got {other:?}"),
        }
        // The label atom alone also discriminates: a SeekBar with
        // some other label is not the declared state.
        let wrong_label = HierarchySnapshot {
            nodes: vec![HierarchyNode {
                class: "android.widget.SeekBar".to_string(),
                text: "Volume".to_string(),
                content_desc: String::new(),
            }],
        };
        match check_precondition(&decl, &wrong_label) {
            PreconditionVerdict::Unsatisfied { atom, .. } => {
                assert!(atom.contains("node_labelled"), "{atom}")
            }
            other => panic!("expected an unsatisfied verdict, got {other:?}"),
        }
        // No `requires` declared: the verdict sleeps, whatever the
        // snapshot holds.
        let plain = policy().lookup("brightness_max").unwrap();
        assert_eq!(
            check_precondition(&plain, &panel_closed_snapshot()),
            PreconditionVerdict::NotDeclared
        );
    }

    #[test]
    fn gate_refuses_an_invocation_whose_precondition_fails() {
        // Planted control (a): panel closed — the assist is not in
        // the offered set. The refusal names the atom and the
        // observed hierarchy, and it consumes no budget.
        let mut g = AssistGate::new(Some(precondition_policy()), false);
        match g.admit(
            AssistKind::SliderSet,
            "brightness_200",
            Some(&panel_closed_snapshot()),
        ) {
            Admission::Refused(r) => {
                assert!(r.contains("hierarchy precondition unmet"), "{r}");
                assert!(r.contains("widget_count_eq"), "{r}");
                assert!(r.contains("brightness_200"), "{r}");
            }
            other => panic!("expected a precondition refusal, got {other:?}"),
        }
        assert_eq!(g.budget_snapshot(), (0, 4));
    }

    #[test]
    fn gate_admits_an_invocation_whose_precondition_holds() {
        // Planted control (b): panel open — the assist is offered.
        let mut g = AssistGate::new(Some(precondition_policy()), false);
        assert!(matches!(
            g.admit(
                AssistKind::SliderSet,
                "brightness_200",
                Some(&panel_open_snapshot())
            ),
            Admission::Admitted(_)
        ));
        assert_eq!(g.budget_snapshot(), (1, 4));
    }

    #[test]
    fn gate_refuses_a_precondition_it_cannot_judge() {
        // Fail-closed: a declaration with `requires` and no
        // snapshot is refused, never admitted on trust.
        let mut g = AssistGate::new(Some(precondition_policy()), false);
        match g.admit(AssistKind::SliderSet, "brightness_200", None) {
            Admission::Refused(r) => assert!(r.contains("no hierarchy snapshot"), "{r}"),
            other => panic!("expected a fail-closed refusal, got {other:?}"),
        }
        assert_eq!(g.budget_snapshot(), (0, 4));
    }

    #[test]
    fn unconditioned_declarations_admit_exactly_as_before() {
        // Planted control (c): the standing policy declares no
        // preconditions; admission ignores the snapshot argument
        // entirely — none, closed, or open all admit identically.
        for snap in [
            None,
            Some(panel_closed_snapshot()),
            Some(panel_open_snapshot()),
        ] {
            let mut g = AssistGate::new(Some(policy()), false);
            assert!(matches!(
                g.admit(AssistKind::SliderSet, "brightness_max", snap.as_ref()),
                Admission::Admitted(_)
            ));
        }
    }

    #[test]
    fn malformed_preconditions_are_load_faults() {
        // An empty class, an empty label, a vacuous at-least, and
        // an over-ceiling atom list are each refused at load, by
        // name — never defaulted, never clamped.
        let mut p = precondition_policy();
        p.slider_set[0].requires = vec![HierarchyPrecondition::WidgetCountEq {
            class: String::new(),
            count: 1,
        }];
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("brightness_200"), "{err}");
        assert!(err.contains("empty class"), "{err}");

        let mut p = precondition_policy();
        p.slider_set[0].requires = vec![HierarchyPrecondition::NodeLabelled {
            label: "  ".to_string(),
        }];
        assert!(p.validate(&surfaces()).is_err());

        let mut p = precondition_policy();
        p.slider_set[0].requires = vec![HierarchyPrecondition::WidgetCountAtLeast {
            class: "android.widget.SeekBar".to_string(),
            count: 0,
        }];
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("cannot fail"), "{err}");

        let mut p = precondition_policy();
        p.slider_set[0].requires = (0..=MAX_PRECONDITIONS)
            .map(|_| HierarchyPrecondition::NodeLabelled {
                label: "Display brightness".to_string(),
            })
            .collect();
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("never clamped"), "{err}");
    }

    #[test]
    fn outcome_is_the_assists_own_predicate_over_facts() {
        let p = policy();
        let decl = p.lookup("adaptive_off").unwrap();
        let mut f = Facts::default();
        f.settings.insert(
            (Namespace::System, "screen_brightness_mode".to_string()),
            "1".to_string(),
        );
        assert_eq!(evaluate_outcome(&decl, &f), AssistOutcome::Missed);
        f.settings.insert(
            (Namespace::System, "screen_brightness_mode".to_string()),
            "0".to_string(),
        );
        assert_eq!(evaluate_outcome(&decl, &f), AssistOutcome::Satisfied);
    }

    const GUARDED_POLICY_JSON: &str = r#"{
        "budget_total": 2,
        "toggle_set": [{
            "id": "adaptive_off", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness_mode",
            "target": "0", "expected_label": "Adaptive brightness",
            "max_substeps": 6, "budget": 2
        }]
    }"#;

    #[test]
    fn toggle_declaration_carries_its_expected_label() {
        let p: AssistPolicy = serde_json::from_str(GUARDED_POLICY_JSON).unwrap();
        p.validate(&surfaces()).unwrap();
        let decl = p.lookup("adaptive_off").unwrap();
        assert_eq!(decl.expected_label.as_deref(), Some("Adaptive brightness"));
        // The shared test policy declares the same label for the
        // same declared control; a slider never carries one.
        let plain = policy();
        assert_eq!(
            plain
                .lookup("adaptive_off")
                .unwrap()
                .expected_label
                .as_deref(),
            Some("Adaptive brightness")
        );
        assert_eq!(plain.lookup("brightness_max").unwrap().expected_label, None);
    }

    #[test]
    fn unlabelled_toggle_declaration_is_a_load_fault() {
        // W1 (Owner ruling 2026-12-07): the label guard is not
        // opt-in. A toggle_set declaration with no expected_label is
        // refused at load, by name — never defaulted, never waived.
        let mut p = policy();
        p.toggle_set[0].expected_label = None;
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("adaptive_off"), "{err}");
        assert!(err.contains("expected_label"), "{err}");
        assert!(err.contains("never defaulted"), "{err}");
    }

    #[test]
    fn empty_expected_label_is_a_load_fault() {
        let mut p: AssistPolicy = serde_json::from_str(GUARDED_POLICY_JSON).unwrap();
        p.toggle_set[0].expected_label = Some("  ".to_string());
        let err = p.validate(&surfaces()).unwrap_err();
        assert!(err.contains("empty expected_label"), "{err}");
        assert!(err.contains("adaptive_off"), "{err}");
    }

    #[test]
    fn label_check_semantics_are_exact_after_normalization() {
        let p: AssistPolicy = serde_json::from_str(GUARDED_POLICY_JSON).unwrap();
        let decl = p.lookup("adaptive_off").unwrap();
        // The live failure of record: the located switch is Dark theme.
        match check_label(&decl, Some("Dark theme")) {
            LabelCheck::Mismatch { expected, observed } => {
                assert_eq!(expected, "Adaptive brightness");
                assert_eq!(observed, "Dark theme");
            }
            other => panic!("expected mismatch, got {other:?}"),
        }
        assert!(!check_label(&decl, Some("Dark theme")).allows_tap());
        // Case and whitespace are forgiven; nothing else is.
        assert_eq!(
            check_label(&decl, Some("  adaptive   brightness ")),
            LabelCheck::Match
        );
        assert!(check_label(&decl, Some("Adaptive brightness")).allows_tap());
        // A substring is not a match: neighbouring rows stay distinct.
        assert!(matches!(
            check_label(&decl, Some("Brightness")),
            LabelCheck::Mismatch { .. }
        ));
        // Unreadable is a mismatch, never a pass.
        assert_eq!(
            check_label(&decl, None),
            LabelCheck::Unreadable {
                expected: "Adaptive brightness".to_string()
            }
        );
        assert!(matches!(
            check_label(&decl, Some("  ")),
            LabelCheck::Unreadable { .. }
        ));
        assert!(!check_label(&decl, None).allows_tap());
        // No declared label: no guard runs. Since W1 no validated
        // toggle declaration reaches this arm — it is the defensive
        // path for a directly constructed declaration, pinned here.
        let unguarded = DeclaredAssist {
            kind: AssistKind::ToggleSet,
            id: "adaptive_off".to_string(),
            surface: "display_settings".to_string(),
            ns: Namespace::System,
            key: "screen_brightness_mode".to_string(),
            target_readback: "0".to_string(),
            target_value: None,
            range: None,
            expected_label: None,
            requires: Vec::new(),
            max_substeps: 3,
            budget: 2,
        };
        assert_eq!(
            check_label(&unguarded, Some("Dark theme")),
            LabelCheck::NotDeclared
        );
        assert!(check_label(&unguarded, None).allows_tap());
    }

    #[test]
    fn a_missed_assist_produces_no_completion() {
        // The planted control at the authority boundary: the assist's
        // read-back missed, the end-state is unmet, and nothing the
        // assist did can turn that into a completion — decide() with a
        // `complete` claim on top is a false claim, exactly as without
        // assists.
        let p = policy();
        let decl = p.lookup("brightness_max").unwrap();
        let f = Facts::default(); // brightness unread: predicate cannot hold
        assert_eq!(evaluate_outcome(&decl, &f), AssistOutcome::Missed);
        let base = Observation {
            predicate_satisfied: false,
            initially_satisfied: false,
            infeasible_proven: false,
            claim: None,
            steps_used: 3,
            max_steps: 25,
            loop_broken: false,
            assist_budget_exhausted: false,
        };
        assert_eq!(decide(&base).verdict, None); // the run simply continues
        let claimed = Observation {
            claim: Some(Claim::Complete),
            ..base
        };
        let d = decide(&claimed);
        assert_eq!(d.verdict, Some(crate::decide::FinalVerdict::Fail));
        assert!(d.false_claim);
    }
}
