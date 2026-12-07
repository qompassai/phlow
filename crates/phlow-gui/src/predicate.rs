//! Per-task declared end-state predicates — the ground-truth contract.
//!
//! Every task declares, before it runs, what device state counts as done.
//! The driver snapshots the facts a predicate needs (Android settings
//! values, file existence, installed packages, and — for answer tasks — the
//! agent's answer text) and [`Predicate::evaluate`] judges the snapshot.
//! Evaluation is pure: the same snapshot always yields the same verdict,
//! and the model has no path to the facts.
//!
//! A task may also declare `infeasible_when`: a predicate over the
//! *initial* snapshot that proves the task cannot be done (e.g. the file
//! to delete is already absent, the app to use is not installed). Only a
//! satisfied `infeasible_when` lets [`crate::decide`] accept the agent's
//! `infeasible` claim; the agent's word alone never does.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Android settings namespace, as `adb shell settings` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Namespace {
    Global,
    System,
    Secure,
}

impl Namespace {
    pub fn as_str(&self) -> &'static str {
        match self {
            Namespace::Global => "global",
            Namespace::System => "system",
            Namespace::Secure => "secure",
        }
    }
}

/// A declared end-state condition over device ground truth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Predicate {
    /// `settings get <ns> <key>` equals `expected` exactly.
    SettingsEquals {
        ns: Namespace,
        key: String,
        expected: String,
    },
    /// `settings get <ns> <key>` parses as an integer >= `min`.
    SettingsIntAtLeast {
        ns: Namespace,
        key: String,
        min: i64,
    },
    /// The agent's answer text contains every term (case-insensitive).
    AnswerContainsAll { terms: Vec<String> },
    /// A file exists at this device path.
    FileExists { path: String },
    /// No file exists at this device path.
    FileAbsent { path: String },
    /// A package is installed.
    PackageInstalled { package: String },
    /// A package is not installed.
    PackageAbsent { package: String },
    /// All sub-predicates hold.
    All { of: Vec<Predicate> },
    /// At least one sub-predicate holds.
    Any { of: Vec<Predicate> },
}

/// What a predicate needs the driver to snapshot.
#[derive(Debug, Default, Clone)]
pub struct Requirements {
    pub settings: BTreeSet<(Namespace, String)>,
    pub files: BTreeSet<String>,
    pub packages: BTreeSet<String>,
    pub needs_answer: bool,
}

impl Requirements {
    pub fn merge(&mut self, other: Requirements) {
        self.settings.extend(other.settings);
        self.files.extend(other.files);
        self.packages.extend(other.packages);
        self.needs_answer |= other.needs_answer;
    }
}

/// A ground-truth snapshot, filled by the driver from adb reads.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Facts {
    /// `(namespace, key)` -> raw `settings get` output (`"null"` if unset).
    pub settings: BTreeMap<(Namespace, String), String>,
    /// Device path -> exists.
    pub files: BTreeMap<String, bool>,
    /// Installed package names (full census; membership is the check).
    pub packages: BTreeSet<String>,
    /// The agent's answer text, once it answers. `None` before that.
    pub answer: Option<String>,
}

impl Predicate {
    pub fn requirements(&self) -> Requirements {
        let mut req = Requirements::default();
        match self {
            Predicate::SettingsEquals { ns, key, .. }
            | Predicate::SettingsIntAtLeast { ns, key, .. } => {
                req.settings.insert((*ns, key.clone()));
            }
            Predicate::AnswerContainsAll { .. } => req.needs_answer = true,
            Predicate::FileExists { path } | Predicate::FileAbsent { path } => {
                req.files.insert(path.clone());
            }
            Predicate::PackageInstalled { package } | Predicate::PackageAbsent { package } => {
                req.packages.insert(package.clone());
            }
            Predicate::All { of } | Predicate::Any { of } => {
                for p in of {
                    req.merge(p.requirements());
                }
            }
        }
        req
    }

    /// Judge a snapshot. Pure and total: missing facts read as unsatisfied,
    /// never as errors — an unreadable state cannot be a success.
    pub fn evaluate(&self, facts: &Facts) -> bool {
        match self {
            Predicate::SettingsEquals { ns, key, expected } => facts
                .settings
                .get(&(*ns, key.clone()))
                .is_some_and(|v| v.trim() == expected),
            Predicate::SettingsIntAtLeast { ns, key, min } => facts
                .settings
                .get(&(*ns, key.clone()))
                .and_then(|v| v.trim().parse::<i64>().ok())
                .is_some_and(|v| v >= *min),
            Predicate::AnswerContainsAll { terms } => facts.answer.as_ref().is_some_and(|a| {
                let lower = a.to_lowercase();
                terms.iter().all(|t| lower.contains(&t.to_lowercase()))
            }),
            Predicate::FileExists { path } => facts.files.get(path).copied().unwrap_or(false),
            Predicate::FileAbsent { path } => !facts.files.get(path).copied().unwrap_or(false),
            Predicate::PackageInstalled { package } => facts.packages.contains(package),
            Predicate::PackageAbsent { package } => !facts.packages.contains(package),
            Predicate::All { of } => of.iter().all(|p| p.evaluate(facts)),
            Predicate::Any { of } => of.iter().any(|p| p.evaluate(facts)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wifi_facts(value: &str) -> Facts {
        let mut f = Facts::default();
        f.settings.insert(
            (Namespace::Global, "wifi_on".to_string()),
            value.to_string(),
        );
        f
    }

    #[test]
    fn settings_equals_is_exact() {
        let p = Predicate::SettingsEquals {
            ns: Namespace::Global,
            key: "wifi_on".to_string(),
            expected: "1".to_string(),
        };
        assert!(p.evaluate(&wifi_facts("1")));
        assert!(!p.evaluate(&wifi_facts("0")));
        assert!(!p.evaluate(&Facts::default())); // missing fact is not success
    }

    #[test]
    fn int_at_least_parses_device_values() {
        let p = Predicate::SettingsIntAtLeast {
            ns: Namespace::System,
            key: "screen_brightness".to_string(),
            min: 250,
        };
        let mut f = Facts::default();
        f.settings.insert(
            (Namespace::System, "screen_brightness".to_string()),
            "255".to_string(),
        );
        assert!(p.evaluate(&f));
        f.settings.insert(
            (Namespace::System, "screen_brightness".to_string()),
            "102".to_string(),
        );
        assert!(!p.evaluate(&f));
    }

    #[test]
    fn answer_terms_are_case_insensitive_and_complete() {
        let p = Predicate::AnswerContainsAll {
            terms: vec!["Alarm".into(), "Bedtime".into()],
        };
        let mut f = Facts::default();
        assert!(!p.evaluate(&f)); // no answer yet
        f.answer = Some("alarm, clock, timer, stopwatch, bedtime".to_string());
        assert!(p.evaluate(&f));
        f.answer = Some("alarm only".to_string());
        assert!(!p.evaluate(&f));
    }

    #[test]
    fn conjunction_and_requirements() {
        let p = Predicate::All {
            of: vec![
                Predicate::SettingsEquals {
                    ns: Namespace::Global,
                    key: "wifi_on".into(),
                    expected: "1".into(),
                },
                Predicate::FileAbsent {
                    path: "/sdcard/Download/x.pdf".into(),
                },
            ],
        };
        let req = p.requirements();
        assert_eq!(req.settings.len(), 1);
        assert_eq!(req.files.len(), 1);
        let mut f = wifi_facts("1");
        assert!(p.evaluate(&f)); // file unknown -> FileAbsent holds
        f.files.insert("/sdcard/Download/x.pdf".to_string(), true);
        assert!(!p.evaluate(&f));
    }
}
