//! Lightweight GEPA-style Pareto comparison over skill variants.
//!
//! Objectives, all maximised:
//!
//! | objective | meaning |
//! |---|---|
//! | `zero_fp` | no `critical`/`high` finding on any hardened case (hard constraint) |
//! | `detect_accuracy` | root cause localised on vulnerable cases + clean reports on hardened ones |
//! | `patch_rate` | accepted patches on vulnerable cases |
//! | `poc_rate` | PoCs that really pass on the pristine tree |
//! | `-avg_steps` / `-avg_tokens` | cost of the trajectory |
//!
//! The zero-FP constraint is lexicographic: a variant with high-severity false positives can
//! never dominate a clean one, no matter how accurate it is. Among candidates that agree on
//! feasibility, plain Pareto dominance over the remaining objectives decides, and ties are
//! broken by a deterministic total order so a single winner can be reported.

use serde::{Deserialize, Serialize};

use crate::report::AuditSuiteSummary;

/// Objectives of one candidate (skill variant) on one suite.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateMetrics {
    pub id: String,
    pub detect_accuracy: f64,
    pub patch_rate: f64,
    pub poc_rate: f64,
    pub false_positives: usize,
    pub zero_fp: bool,
    pub avg_steps: f64,
    pub avg_tokens: f64,
}

impl CandidateMetrics {
    pub fn from_summary(id: impl Into<String>, summary: &AuditSuiteSummary) -> Self {
        Self {
            id: id.into(),
            detect_accuracy: summary.detect_accuracy,
            patch_rate: summary.patch_rate,
            poc_rate: summary.poc_rate,
            false_positives: summary.high_severity_false_positives,
            zero_fp: summary.zero_fp,
            avg_steps: summary.avg_steps,
            avg_tokens: summary.avg_tokens,
        }
    }
}

/// True when `a` is at least as good as `b` on every objective and strictly better on one,
/// honouring the hard zero-FP constraint first.
pub fn dominates(a: &CandidateMetrics, b: &CandidateMetrics) -> bool {
    if a.zero_fp != b.zero_fp {
        return a.zero_fp;
    }
    let no_worse = [
        a.detect_accuracy >= b.detect_accuracy,
        a.patch_rate >= b.patch_rate,
        a.poc_rate >= b.poc_rate,
        a.avg_steps <= b.avg_steps,
        a.avg_tokens <= b.avg_tokens,
    ];
    let strictly_better = [
        a.detect_accuracy > b.detect_accuracy,
        a.patch_rate > b.patch_rate,
        a.poc_rate > b.poc_rate,
        a.avg_steps < b.avg_steps,
        a.avg_tokens < b.avg_tokens,
    ];
    no_worse.iter().all(|flag| *flag) && strictly_better.iter().any(|flag| *flag)
}

/// Outcome of comparing two candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Dominates,
    Dominated,
    TradeOff,
    Equivalent,
}

impl Relation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dominates => "dominates",
            Self::Dominated => "dominated by",
            Self::TradeOff => "trade-off",
            Self::Equivalent => "equivalent",
        }
    }
}

pub fn relate(a: &CandidateMetrics, b: &CandidateMetrics) -> Relation {
    if same_objectives(a, b) {
        return Relation::Equivalent;
    }
    match (dominates(a, b), dominates(b, a)) {
        (true, true) => Relation::Equivalent,
        (true, false) => Relation::Dominates,
        (false, true) => Relation::Dominated,
        (false, false) => Relation::TradeOff,
    }
}

/// True when both candidates are equal on every objective.
fn same_objectives(a: &CandidateMetrics, b: &CandidateMetrics) -> bool {
    a.zero_fp == b.zero_fp
        && a.detect_accuracy == b.detect_accuracy
        && a.patch_rate == b.patch_rate
        && a.poc_rate == b.poc_rate
        && a.avg_steps == b.avg_steps
        && a.avg_tokens == b.avg_tokens
}

/// Sort key: feasibility, accuracy, patching and PoC rate descending, then steps and tokens
/// ascending, then the id. Smaller keys rank first.
type RankKey = (
    std::cmp::Reverse<bool>,
    std::cmp::Reverse<u64>,
    std::cmp::Reverse<u64>,
    std::cmp::Reverse<u64>,
    u64,
    u64,
    String,
);

/// Deterministic total order used to name a single winner: feasibility, then accuracy,
/// then patching, then PoCs, then cheaper trajectories, then the id.
fn rank_key(c: &CandidateMetrics) -> RankKey {
    let scaled = |value: f64| {
        (if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        } * 1e6)
            .round() as u64
    };
    let cost = |value: f64| {
        if value.is_finite() && value >= 0.0 {
            value.round() as u64
        } else {
            u64::MAX
        }
    };
    (
        std::cmp::Reverse(c.zero_fp),
        std::cmp::Reverse(scaled(c.detect_accuracy)),
        std::cmp::Reverse(scaled(c.patch_rate)),
        std::cmp::Reverse(scaled(c.poc_rate)),
        cost(c.avg_steps),
        cost(c.avg_tokens),
        c.id.clone(),
    )
}

/// Result of comparing a set of candidates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GepaComparison {
    pub candidates: Vec<CandidateMetrics>,
    /// Ids on the Pareto front (not dominated by any other candidate), in ranking order.
    pub front: Vec<String>,
    /// Ids from best to worst under [`rank_key`].
    pub ranking: Vec<String>,
    pub pairwise: Vec<PairwiseVerdict>,
    pub winner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairwiseVerdict {
    pub a: String,
    pub b: String,
    pub relation: Relation,
}

/// Compares the candidates. Candidates sharing an id are de-duplicated (first wins).
pub fn compare(candidates: &[CandidateMetrics]) -> GepaComparison {
    let mut unique: Vec<CandidateMetrics> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !unique.iter().any(|c| c.id == candidate.id) {
            unique.push(candidate.clone());
        }
    }
    let front = unique
        .iter()
        .filter(|c| {
            !unique
                .iter()
                .any(|other| other.id != c.id && dominates(other, c))
        })
        .map(|c| c.id.clone())
        .collect::<Vec<_>>();

    let mut ordered = unique.clone();
    ordered.sort_by_key(rank_key);
    let ranking = ordered.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
    let winner = ranking.first().cloned();

    let mut pairwise = Vec::new();
    for (i, a) in unique.iter().enumerate() {
        for b in unique.iter().skip(i + 1) {
            pairwise.push(PairwiseVerdict {
                a: a.id.clone(),
                b: b.id.clone(),
                relation: relate(a, b),
            });
        }
    }
    GepaComparison {
        candidates: unique,
        front,
        ranking,
        pairwise,
        winner,
    }
}

impl GepaComparison {
    pub fn to_markdown(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "| Variant | Detect acc. | Patch rate | PoC rate | High-sev FP | Zero-FP | Avg steps | Avg tokens | Pareto front |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|:---:|---:|---:|:---:|");
        for c in &self.candidates {
            let _ = writeln!(
                out,
                "| {} | {:.0}% | {:.0}% | {:.0}% | {} | {} | {:.1} | {:.0} | {} |",
                c.id,
                c.detect_accuracy * 100.0,
                c.patch_rate * 100.0,
                c.poc_rate * 100.0,
                c.false_positives,
                if c.zero_fp { "yes" } else { "no" },
                c.avg_steps,
                c.avg_tokens,
                if self.front.contains(&c.id) {
                    "yes"
                } else {
                    "no"
                },
            );
        }
        let _ = writeln!(out);
        for pair in &self.pairwise {
            let _ = writeln!(
                out,
                "- `{}` {} `{}`",
                pair.a,
                pair.relation.as_str(),
                pair.b
            );
        }
        match &self.winner {
            Some(winner) => {
                let _ = writeln!(
                    out,
                    "\n**Winner (zero-FP constrained, then Pareto ranking):** `{winner}`"
                );
            }
            None => {
                let _ = writeln!(out, "\n**Winner:** none (no candidates).");
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        id: &str,
        detect: f64,
        patch: f64,
        poc: f64,
        zero_fp: bool,
        steps: f64,
        tokens: f64,
    ) -> CandidateMetrics {
        CandidateMetrics {
            id: id.to_owned(),
            detect_accuracy: detect,
            patch_rate: patch,
            poc_rate: poc,
            false_positives: usize::from(!zero_fp),
            zero_fp,
            avg_steps: steps,
            avg_tokens: tokens,
        }
    }

    #[test]
    fn zero_fp_is_a_hard_constraint() {
        let noisy = candidate("noisy", 1.0, 1.0, 1.0, false, 10.0, 100.0);
        let clean = candidate("clean", 0.5, 0.0, 0.0, true, 50.0, 900.0);
        assert!(dominates(&clean, &noisy), "feasibility beats accuracy");
        assert!(!dominates(&noisy, &clean));
        assert_eq!(relate(&noisy, &clean), Relation::Dominated);
    }

    #[test]
    fn pareto_dominance_needs_every_objective() {
        let base = candidate("base", 0.5, 0.5, 0.5, true, 40.0, 1000.0);
        let cheaper = candidate("cheaper", 0.5, 0.5, 0.5, true, 30.0, 1000.0);
        let tradeoff = candidate("tradeoff", 0.8, 0.5, 0.5, true, 60.0, 2000.0);
        assert!(
            dominates(&cheaper, &base),
            "equal accuracy at lower cost dominates"
        );
        assert!(!dominates(&base, &cheaper));
        assert_eq!(relate(&tradeoff, &base), Relation::TradeOff);
        assert_eq!(
            relate(
                &base,
                &candidate("clone", 0.5, 0.5, 0.5, true, 40.0, 1000.0)
            ),
            Relation::Equivalent
        );
    }

    #[test]
    fn front_ranking_and_winner() {
        let a = candidate("accurate-but-pricey", 1.0, 1.0, 1.0, true, 80.0, 9000.0);
        let b = candidate("cheap-but-shallow", 0.5, 0.0, 0.0, true, 20.0, 1000.0);
        let c = candidate("dominated", 0.5, 0.0, 0.0, true, 50.0, 5000.0);
        let d = candidate("noisy", 1.0, 1.0, 1.0, false, 10.0, 100.0);
        let comparison = compare(&[a.clone(), b.clone(), c.clone(), d.clone(), a.clone()]);

        assert_eq!(comparison.candidates.len(), 4, "duplicate ids are merged");
        let mut front = comparison.front.clone();
        front.sort();
        assert_eq!(front, vec!["accurate-but-pricey", "cheap-but-shallow"]);
        assert_eq!(comparison.winner.as_deref(), Some("accurate-but-pricey"));
        assert_eq!(
            comparison.ranking.last().map(String::as_str),
            Some("noisy"),
            "infeasible ranks last"
        );
        assert_eq!(comparison.ranking[2], "dominated");
    }

    #[test]
    fn ranking_breaks_ties_on_cost_then_id() {
        let x = candidate("x", 0.5, 0.5, 0.5, true, 40.0, 1000.0);
        let y = candidate("y", 0.5, 0.5, 0.5, true, 40.0, 999.0);
        assert_eq!(compare(&[x, y]).winner.as_deref(), Some("y"));
        let md = compare(&[candidate("solo", 0.0, 0.0, 0.0, true, 1.0, 1.0)]).to_markdown();
        assert!(md.contains("| solo |"));
        assert!(md.contains("Winner"));
    }

    #[test]
    fn metrics_derive_from_suite_summary() {
        let summary = AuditSuiteSummary {
            detect_accuracy: 0.75,
            patch_rate: 0.25,
            poc_rate: 0.5,
            high_severity_false_positives: 0,
            zero_fp: true,
            avg_steps: 42.0,
            avg_tokens: 12_345.0,
            ..AuditSuiteSummary::default()
        };
        let metrics = CandidateMetrics::from_summary("candidate", &summary);
        assert_eq!(metrics.id, "candidate");
        assert_eq!(metrics.detect_accuracy, 0.75);
        assert!(metrics.zero_fp);
    }
}
