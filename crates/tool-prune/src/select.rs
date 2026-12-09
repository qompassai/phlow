//! Uncertainty-aware drop-off selection (paper §4,
//! `autoSelectCandidates`), re-authored on the raw-score scale.
//!
//! The filter sizes the candidate set dynamically: it abstains when
//! nothing clears the relevance floor, widens its thresholds in the
//! ambiguous regime, and cuts the tail at the first of four stopping
//! rules. It never returns more than `k_max` candidates.

use crate::retriever::ScoredTool;

/// Tunables for the drop-off filter. Defaults are the paper's §4
/// constants; `k_max` is the caller's (the session layer raises it —
/// a session needs its working set, not one query's Top-5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectConfig {
    /// Maximum candidates returned.
    pub k_max: usize,
    /// Minimum candidates returned when abstention is not allowed
    /// (the paper's minK). 0 = abstention allowed.
    pub min_k: usize,
}

impl Default for SelectConfig {
    fn default() -> Self {
        SelectConfig { k_max: 5, min_k: 0 }
    }
}

/// The outcome of one filter run, with the regime it ran in — the
/// session layer logs the widened flag because an ambiguous-regime
/// prune is a different risk object than a confident one.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    /// Selected tools, in descending score order.
    pub chosen: Vec<ScoredTool>,
    /// True when the top score fell in the ambiguous regime and the
    /// widened thresholds were used.
    pub widened: bool,
    /// True when the filter abstained (empty set, floor not cleared).
    pub abstained: bool,
}

/// Run the drop-off filter over candidates sorted by descending
/// score (the order [`crate::retriever::Catalog::score_all`] returns).
pub fn auto_select(candidates: &[ScoredTool], config: SelectConfig) -> Selection {
    if candidates.is_empty() || config.k_max == 0 {
        return Selection {
            chosen: Vec::new(),
            widened: false,
            abstained: true,
        };
    }
    let s1 = candidates[0].score;
    // Relevance floor / out-of-domain abstention.
    if s1 < 0.08 {
        let take = config.min_k.min(candidates.len()).min(config.k_max);
        return Selection {
            chosen: candidates[..take].to_vec(),
            widened: false,
            abstained: take == 0,
        };
    }
    // Ambiguous-regime widening.
    let widened = s1 < 0.34;
    let (rho_rel, rho_cliff, floor) = if widened {
        (0.48, 0.58, 0.05)
    } else {
        (0.68, 0.72, 0.08)
    };
    let mut chosen: Vec<ScoredTool> = vec![candidates[0].clone()];
    let limit = candidates.len().min(config.k_max);
    for i in 1..limit {
        let si = candidates[i].score;
        let prev = candidates[i - 1].score;
        // Rule 1 — floor.
        if si < floor {
            break;
        }
        // Rule 2 — dominant margin.
        if s1 >= 0.38 && (s1 - si) > 0.14 {
            break;
        }
        // Rule 3 — relative ratio.
        if si / s1.max(1e-6) < rho_rel {
            break;
        }
        // Rule 4 — adjacent cliff.
        if prev != 0.0 && si / prev < rho_cliff {
            break;
        }
        chosen.push(candidates[i].clone());
    }
    // minK floor: if the rules cut below min_k, top up in score order.
    if chosen.len() < config.min_k {
        for c in candidates.iter().skip(chosen.len()) {
            if chosen.len() >= config.min_k.min(config.k_max) {
                break;
            }
            chosen.push(c.clone());
        }
    }
    Selection {
        chosen,
        widened,
        abstained: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, score: f64) -> ScoredTool {
        ScoredTool {
            index: 0,
            name: name.to_string(),
            score,
            prob: crate::retriever::calibrate(score),
        }
    }

    #[test]
    fn validation_clear_winner_returns_singleton() {
        let cands = vec![cand("a", 0.90), cand("b", 0.30), cand("c", 0.28)];
        let sel = auto_select(&cands, SelectConfig::default());
        assert_eq!(sel.chosen.len(), 1);
        assert!(!sel.widened);
    }

    #[test]
    fn validation_ambiguous_widens() {
        let cands = vec![
            cand("a", 0.30),
            cand("b", 0.20),
            cand("c", 0.19),
            cand("d", 0.02),
        ];
        let sel = auto_select(&cands, SelectConfig::default());
        assert!(sel.widened);
        // b: ratio .67 >= .48 ok, cliff .67 >= .58 ok; c: ratio .63, cliff .95;
        // d: below widened floor .05.
        assert_eq!(sel.chosen.len(), 3);
    }

    #[test]
    fn validation_abstains_below_floor() {
        let cands = vec![cand("a", 0.05), cand("b", 0.04)];
        let sel = auto_select(&cands, SelectConfig::default());
        assert!(sel.abstained);
        assert!(sel.chosen.is_empty());
    }

    #[test]
    fn adversarial_empty_and_zero_k() {
        let sel = auto_select(&[], SelectConfig::default());
        assert!(sel.abstained);
        let sel = auto_select(&[cand("a", 0.9)], SelectConfig { k_max: 0, min_k: 0 });
        assert!(sel.abstained);
    }

    #[test]
    fn adversarial_k_max_is_a_hard_cap() {
        let cands: Vec<ScoredTool> = (0..50)
            .map(|i| cand(&format!("t{i}"), 0.90 - i as f64 * 0.001))
            .collect();
        let sel = auto_select(&cands, SelectConfig { k_max: 5, min_k: 0 });
        assert!(sel.chosen.len() <= 5);
    }
}
