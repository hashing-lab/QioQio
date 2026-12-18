//! Explainable additive + multiplicative retrieval scoring and scope-drift detection.
//!
//! Scores are strictly retrieval ranking aids (`retrieval_rank_only_not_truth_probability`)
//! and never represent an objective probability that a claim is true.

use crate::dto::{
    AdditiveBreakdown, FactQuery, FactSearchHit, MultiplicativeBreakdown, ScoreBreakdown,
};
use crate::model::{DisputeState, FactRecord, LifecycleState, VerificationStatus};

/// Extension point reserved for future hybrid/semantic rerankers (e.g. OpenFact Cloud).
pub trait SearchReranker: Send + Sync {
    fn rerank(&self, _query: &FactQuery, _hits: &mut [FactSearchHit]) {}
}

/// Default zero-dependency local reranker (preserves deterministic `ScoreBreakdown` order).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopReranker;

impl SearchReranker for NoopReranker {}

/// Evaluates whether a fact's `ScopeSpec` drifts from the caller's target version or environment.
pub fn evaluate_scope_drift(fact: &FactRecord, query: &FactQuery) -> (f64, Option<String>) {
    let mut warnings = Vec::new();
    let mut factor: f64 = 1.0;

    if let Some(target_ver) = query
        .target_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fact_ver = fact.scope.version_range.trim();
        if !fact_ver.is_empty() && !version_roughly_matches(fact_ver, target_ver) {
            factor *= 0.65;
            warnings.push(format!(
                "[SCOPE DRIFT] fact version_range '{fact_ver}' differs from current target '{target_ver}' — treat as variant clue, do not assume direct applicability"
            ));
        }
    }

    if let Some(target_env) = query
        .target_environment
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fact_env = fact.scope.environment.trim();
        if !fact_env.is_empty() && !tokens_overlap(fact_env, target_env) {
            factor *= 0.80;
            warnings.push(format!(
                "[ENV DRIFT] fact environment '{fact_env}' differs from current target '{target_env}'"
            ));
        }
    }

    let warning = (!warnings.is_empty()).then(|| warnings.join(" | "));
    (factor, warning)
}

fn version_roughly_matches(fact_range: &str, target_ver: &str) -> bool {
    let fr = fact_range.to_ascii_lowercase();
    let tv = target_ver.to_ascii_lowercase();
    if fr == tv || fr.contains(&tv) || tv.contains(&fr) {
        return true;
    }
    // Check numeric range `A..B` (e.g. `M130..M132`, `16.2..16.4`, `22631..26100`).
    if let Some((lo_raw, hi_raw)) = fr.split_once("..")
        && let (Some(lo), Some(hi), Some(t)) = (
            extract_leading_number(lo_raw),
            extract_leading_number(hi_raw),
            extract_leading_number(&tv),
        )
    {
        return t >= lo && t <= hi;
    }
    false
}

fn extract_leading_number(raw: &str) -> Option<f64> {
    let mut buf = String::new();
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            buf.push(ch);
            seen_digit = true;
        } else if ch == '.' && seen_digit && !seen_dot {
            buf.push(ch);
            seen_dot = true;
        } else if seen_digit {
            break;
        }
    }
    buf.parse::<f64>().ok()
}

fn tokens_overlap(a: &str, b: &str) -> bool {
    let split = |s: &str| -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| t.len() >= 2)
            .map(ToOwned::to_owned)
            .collect()
    };
    let ta = split(a);
    let tb = split(b);
    ta.iter().any(|x| tb.iter().any(|y| x == y))
}

/// Computes an explainable additive + multiplicative [`ScoreBreakdown`] for a candidate fact.
pub fn compute_score_breakdown(
    fact: &FactRecord,
    query: &FactQuery,
    raw_bm25: Option<f64>,
    alias_matched: bool,
) -> (ScoreBreakdown, Option<String>) {
    // SQLite FTS5 `bm25()` returns negative numbers (closer to -inf is more relevant).
    let lexical_bm25 = match raw_bm25 {
        Some(v) => {
            let mag = (-v).max(0.0);
            round3((mag / (1.0 + mag * 0.35)).min(1.5))
        }
        None => 0.0,
    };

    let q_low = query.query.trim().to_ascii_lowercase();
    let surface_low = fact.surface.to_ascii_lowercase();
    let mut surface_anchor_match: f64 = 0.0;
    if alias_matched {
        surface_anchor_match += 0.25;
    }
    if !q_low.is_empty() && !surface_low.is_empty() {
        if surface_low == q_low {
            surface_anchor_match += 0.50;
        } else if surface_low.contains(&q_low)
            || q_low
                .split_whitespace()
                .any(|tok| tok.len() >= 3 && surface_low.contains(tok))
        {
            surface_anchor_match += 0.30;
        }
    }
    if !q_low.is_empty()
        && fact.sub_anchors.iter().any(|a| {
            let al = a.to_ascii_lowercase();
            q_low.contains(&al) || al.contains(&q_low)
        })
    {
        surface_anchor_match += 0.25;
    }
    surface_anchor_match = round3(surface_anchor_match.min(0.65));

    let mut scope_match: f64 = 0.0;
    if let Some(sub) = query.subject.as_deref().filter(|s| !s.trim().is_empty())
        && fact.scope.subject.eq_ignore_ascii_case(sub.trim())
    {
        scope_match += 0.20;
    }
    if let Some(comp) = query.component.as_deref().filter(|s| !s.trim().is_empty())
        && fact
            .scope
            .component
            .to_ascii_lowercase()
            .contains(&comp.trim().to_ascii_lowercase())
    {
        scope_match += 0.20;
    }
    scope_match = round3(scope_match);

    let evidence_tier_bonus = match fact.verification_status {
        VerificationStatus::IndependentlyReproduced => 0.30,
        VerificationStatus::Verified => 0.20,
        VerificationStatus::Observed => 0.08,
        VerificationStatus::Hypothesis => 0.0,
        VerificationStatus::Superseded => -0.15,
        VerificationStatus::Refuted => -0.35,
    };

    // Bounded reuse yield bonus (capped to prevent runaway Matthew effect).
    let net_yield = fact.positive_yield_cnt as f64 - 0.5 * fact.misdirection_cnt as f64;
    let reuse_yield_bonus = round3((net_yield * 0.04).clamp(-0.15, 0.20));

    let (scope_drift_factor, scope_warning) = evaluate_scope_drift(fact, query);
    let dispute_factor = match fact.dispute_state {
        DisputeState::Contested => 0.90,
        DisputeState::None | DisputeState::Resolved => 1.0,
    };
    let lifecycle_factor = match fact.lifecycle {
        LifecycleState::Active => 1.0,
        LifecycleState::LowPriority => 0.75,
        LifecycleState::Staged => 0.65,
        LifecycleState::Archived => 0.40,
    };

    let additive_sum =
        (lexical_bm25 + surface_anchor_match + scope_match + evidence_tier_bonus + reuse_yield_bonus)
            .max(0.01);
    let final_score = round3(additive_sum * scope_drift_factor * dispute_factor * lifecycle_factor);

    let breakdown = ScoreBreakdown {
        note: "retrieval_rank_only_not_truth_probability".to_owned(),
        final_score,
        additive: AdditiveBreakdown {
            lexical_bm25,
            surface_anchor_match,
            scope_match,
            evidence_tier_bonus,
            reuse_yield_bonus,
        },
        multiplicative: MultiplicativeBreakdown {
            scope_drift_factor: round3(scope_drift_factor),
            dispute_factor,
            lifecycle_factor,
        },
    };

    (breakdown, scope_warning)
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
