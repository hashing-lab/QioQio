//! Deterministic host-side epistemic & anti-false-disproof state machine.
//!
//! Enforces five domain-agnostic iron rules:
//! 1. **Anti-Self-Coronation**: Unverified agent writes are capped at `Observed`/`Hypothesis`
//!    unless backed by deterministic host-verified evidence or explicit human confirmation.
//! 2. **Anti-False-Disproof Gate**: `OutcomeClass::EnvError` / `Inconclusive` can never create a
//!    `NegativeFinding`; valid negative findings require non-empty `tested_scope` and non-truncated
//!    `untested_gap`, and default to `ClosureProofKind::BoundedSample`.
//! 3. **Anti-Echo-Chamber**: Independent reproduction requires `>= 2` distinct non-retired
//!    `Supports` evidence records across independent upstream lineages and sessions/bundles.
//! 4. **Coexisting Disputes**: Newcomer challenges never silently erase prior verified facts;
//!    unverified challenges trigger `DisputeState::Contested`, while deterministic same-scope
//!    refutations or human verdicts transition to `VerificationStatus::Refuted`.
//! 5. **Excerpt Ceiling**: Inline code/config excerpts are capped at 4 KiB; heavy artifacts stay
//!    lightweight `EvidenceRef` pointers.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::dto::NewFactInput;
use crate::error::{FactError, FactResult};
use crate::model::{
    ClosureProofKind, EvidenceRef, EvidenceRelation, FactKind, LifecycleState, OutcomeClass,
    ScopeSpec, VerificationStatus,
};

/// Maximum inline excerpt payload allowed on a fact record (4 KiB).
pub const MAX_EXCERPT_BYTES: usize = 4096;

/// Output of host-side epistemic gating prior to persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatedFactDecision {
    pub verification_status: VerificationStatus,
    pub lifecycle: LifecycleState,
    pub closure_proof: Option<ClosureProofKind>,
    pub notes: Vec<String>,
}

/// Validates and deterministically gates a [`NewFactInput`] before inserting it into storage.
pub fn enforce_record_gates(input: &NewFactInput) -> FactResult<GatedFactDecision> {
    if input.vault.trim().is_empty() {
        return Err(FactError::Validation("vault must not be empty".to_owned()));
    }
    if input.title.trim().is_empty() {
        return Err(FactError::Validation("title must not be empty".to_owned()));
    }
    if input.claim.trim().is_empty() {
        return Err(FactError::Validation("claim must not be empty".to_owned()));
    }
    if let Some(ex) = &input.excerpt
        && ex.len() > MAX_EXCERPT_BYTES
    {
        return Err(FactError::Validation(format!(
            "excerpt exceeds {} bytes ({} bytes); store large artifacts as EvidenceRef pointers instead",
            MAX_EXCERPT_BYTES,
            ex.len()
        )));
    }

    let mut notes = Vec::new();
    let has_supporting_evidence = input
        .evidence
        .iter()
        .any(|ev| ev.relation == EvidenceRelation::Supports && !ev.locator.trim().is_empty());

    // 1. NegativeFinding anti-false-disproof gate
    let closure_proof = if input.kind == FactKind::NegativeFinding {
        if matches!(
            input.outcome_class,
            OutcomeClass::EnvError | OutcomeClass::Inconclusive
        ) {
            return Err(FactError::EpistemicRejected(format!(
                "outcome_class={:?} cannot produce a NegativeFinding; environment/transport/inconclusive errors must not pollute negative boundaries",
                input.outcome_class
            )));
        }
        let tested = input
            .tested_scope
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        let gap = input
            .untested_gap
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if tested.is_empty() || gap.is_empty() {
            return Err(FactError::EpistemicRejected(
                "NegativeFinding requires non-empty tested_scope and untested_gap (untested_gap is never truncated)".to_owned(),
            ));
        }

        let requested_proof = input.closure_proof.unwrap_or(ClosureProofKind::BoundedSample);
        if requested_proof != ClosureProofKind::BoundedSample && !has_supporting_evidence {
            notes.push(format!(
                "downgraded closure_proof from {} to bounded_sample because no supporting EvidenceRef was attached",
                requested_proof.as_str()
            ));
            Some(ClosureProofKind::BoundedSample)
        } else {
            Some(requested_proof)
        }
    } else {
        input.closure_proof
    };

    // 2. Anti-self-coronation verification cap
    let can_verify = input.origin.is_human || (input.host_verified_evidence && has_supporting_evidence);
    let requested = input.requested_status.unwrap_or_else(|| {
        if input.kind == FactKind::Hypothesis {
            VerificationStatus::Hypothesis
        } else if can_verify && has_supporting_evidence {
            VerificationStatus::Verified
        } else if has_supporting_evidence {
            VerificationStatus::Observed
        } else {
            VerificationStatus::Hypothesis
        }
    });

    let verification_status = match requested {
        VerificationStatus::Verified | VerificationStatus::IndependentlyReproduced if !can_verify => {
            let capped = if has_supporting_evidence {
                VerificationStatus::Observed
            } else {
                VerificationStatus::Hypothesis
            };
            notes.push(format!(
                "capped verification_status from {} to {} (anti-self-coronation: deterministic verification or human confirmation required)",
                requested.as_str(),
                capped.as_str()
            ));
            capped
        }
        VerificationStatus::IndependentlyReproduced => {
            // Even human/verified single-write starts at Verified unless >=2 independent evidence lineages exist.
            let distinct = count_input_independent_lineages(&input.evidence, &input.origin.session_id);
            if distinct >= 2 {
                VerificationStatus::IndependentlyReproduced
            } else {
                notes.push(
                    "capped independently_reproduced to verified until >=2 independent evidence lineages exist"
                        .to_owned(),
                );
                VerificationStatus::Verified
            }
        }
        other => other,
    };

    let lifecycle = input.lifecycle.unwrap_or(LifecycleState::Active);

    Ok(GatedFactDecision {
        verification_status,
        lifecycle,
        closure_proof,
        notes,
    })
}

fn count_input_independent_lineages(
    evidence: &[crate::dto::NewEvidenceInput],
    fallback_session: &str,
) -> usize {
    let mut lineages = BTreeSet::new();
    for ev in evidence {
        if ev.relation != EvidenceRelation::Supports || ev.locator.trim().is_empty() {
            continue;
        }
        let key = ev
            .upstream_lineage_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if !fallback_session.is_empty() {
                    format!("session:{fallback_session}")
                } else {
                    format!("locator:{}", ev.locator.trim())
                }
            });
        lineages.insert(key);
    }
    lineages.len()
}

/// Counts genuinely independent active supporting evidence lineages for an existing fact.
///
/// Two evidence items count as independent ONLY when both their `upstream_lineage_key` AND their
/// non-empty session/bundle origin differ (blocking echo-chamber self-citations).
pub fn count_independent_lineages(evidence: &[EvidenceRef]) -> usize {
    let mut seen_lineages = BTreeSet::new();
    let mut seen_sessions = BTreeSet::new();
    let mut count = 0usize;

    for ev in evidence {
        if ev.retired || ev.relation != EvidenceRelation::Supports {
            continue;
        }
        let lineage = ev.upstream_lineage_key.trim().to_ascii_lowercase();
        if lineage.is_empty() || !seen_lineages.insert(lineage) {
            continue;
        }
        let sess = ev.origin.session_id.trim();
        if !sess.is_empty() && !seen_sessions.insert(sess.to_ascii_lowercase()) {
            continue;
        }
        count += 1;
    }
    count
}

/// Outcome of evaluating a newcomer challenge against an existing fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeDisposition {
    /// Marks existing fact as `DisputeState::Contested` and attaches contradicting evidence.
    MarkContested,
    /// Deterministic same-scope refutation or human ruling transitions fact to `Refuted`.
    RefuteExisting,
}

/// Evaluates how a challenge transitions an existing fact's status.
pub fn evaluate_challenge_transition(
    existing_status: VerificationStatus,
    challenger_is_human: bool,
    host_verified: bool,
    same_scope_override: bool,
) -> ChallengeDisposition {
    if challenger_is_human && same_scope_override {
        return ChallengeDisposition::RefuteExisting;
    }
    if host_verified && same_scope_override {
        return ChallengeDisposition::RefuteExisting;
    }
    if !existing_status.is_verified_tier() && host_verified {
        return ChallengeDisposition::RefuteExisting;
    }
    ChallengeDisposition::MarkContested
}

/// Computes a deterministic canonical SHA-256 digest over a fact's semantic content.
#[allow(clippy::too_many_arguments)]
pub fn compute_content_sha256(
    vault: &str,
    kind: &FactKind,
    title: &str,
    claim: &str,
    excerpt: Option<&str>,
    surface: &str,
    scope: &ScopeSpec,
    tested_scope: Option<&str>,
    untested_gap: Option<&str>,
) -> String {
    let canonical = serde_json::json!({
        "vault": vault,
        "kind": kind.as_str(),
        "title": title,
        "claim": claim,
        "excerpt": excerpt,
        "surface": surface,
        "scope": scope,
        "tested_scope": tested_scope,
        "untested_gap": untested_gap,
    });
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Computes a deterministic SHA-256 hex digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
