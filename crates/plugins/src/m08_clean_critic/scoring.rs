use std::collections::BTreeMap;
use std::time::Instant;

use qioqio_core::{ChatMessage, CoreError, CoreResult, LlmRequest, ReasoningEffort};
use serde::Deserialize;

use super::anonymizer::AnonymizedCandidate;
use super::types::{
    CandidateScore, CriticPanelMember, DissentRecord, PLUGIN_ID, Rubric,
};

#[derive(Debug, Deserialize)]
struct CriticRawResponse {
    #[serde(default)]
    scores: BTreeMap<String, f64>,
    #[serde(default)]
    verdict: Option<String>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    dissent_notes: Option<String>,
    #[serde(default)]
    concerns: Option<String>,
}

const CLEAN_CRITIC_STATIC_PREFIX: &str = "You are an independent clean-context technical reviewer. Grade the anonymized submission strictly against the provided Rubric JSON schema. Respond ONLY with a single JSON object matching: {\"scores\": {<criterion_id>: <0..10 number>}, \"verdict\": \"pass\"|\"fail\", \"summary\": string, \"dissent_notes\": string|null}.";

pub(super) fn extract_json_block(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return rest[..end].trim();
        }
    }
    if let (Some(open), Some(close)) = (trimmed.find('{'), trimmed.rfind('}'))
        && close >= open
    {
        return &trimmed[open..=close];
    }
    trimmed
}

fn normalized_rubric_scales(rubric: &Rubric) -> (f64, bool) {
    let unit_threshold = rubric.pass_threshold > 0.0 && rubric.pass_threshold <= 1.0;
    let unit_floors = rubric
        .criteria
        .iter()
        .all(|c| c.min_score.is_none_or(|f| f <= 1.0));
    if unit_threshold && unit_floors {
        (rubric.pass_threshold * 10.0, true)
    } else {
        (rubric.pass_threshold, false)
    }
}

fn normalize_critic_scores(
    rubric: &Rubric,
    verdict: Option<&str>,
    scores: &BTreeMap<String, f64>,
) -> BTreeMap<String, f64> {
    let (effective_threshold, _) = normalized_rubric_scales(rubric);
    let is_explicit_pass = verdict.is_some_and(|v| v.trim().eq_ignore_ascii_case("pass"));
    let all_unit_scale = !scores.is_empty()
        && scores.values().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        && scores.values().any(|v| *v > 0.0);

    if effective_threshold > 1.0 && is_explicit_pass && all_unit_scale {
        scores
            .iter()
            .map(|(k, v)| (k.clone(), (v * 10.0).clamp(0.0, 10.0)))
            .collect()
    } else {
        scores.clone()
    }
}

pub(super) fn compute_weighted_score(
    rubric: &Rubric,
    scores: &BTreeMap<String, f64>,
) -> (f64, bool) {
    let (effective_threshold, rubric_is_unit_scale) = normalized_rubric_scales(rubric);
    let mut weight_sum = 0.0_f64;
    let mut weighted_acc = 0.0_f64;
    let mut floors_ok = true;

    for crit in &rubric.criteria {
        let val = scores
            .get(&crit.id)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 10.0);
        if let Some(raw_floor) = crit.min_score {
            let floor = if rubric_is_unit_scale {
                raw_floor * 10.0
            } else {
                raw_floor
            };
            if val < floor {
                floors_ok = false;
            }
        }
        weighted_acc += val * crit.weight;
        weight_sum += crit.weight;
    }

    let weighted = if weight_sum > 0.0 {
        weighted_acc / weight_sum
    } else if !scores.is_empty() {
        scores.values().copied().sum::<f64>() / (scores.len() as f64)
    } else {
        0.0
    };

    let passed = floors_ok && weighted >= effective_threshold;
    (weighted, passed)
}

pub(super) async fn score_anonymized_candidate(
    cand: &AnonymizedCandidate,
    rubric: &Rubric,
    rubric_json: &str,
    dissent_score_delta: f64,
    panel: &[CriticPanelMember],
    deadline: Option<Instant>,
) -> CoreResult<(CandidateScore, Vec<DissentRecord>)> {
    if panel.is_empty() {
        return Err(CoreError::plugin(
            PLUGIN_ID,
            "no CriticPanelMember configured for clean_critic review",
        ));
    }

    let prompt = format!(
        "Rubric:\n{rubric_json}\n\nSubmission Label: {}\nTask Prompt:\n{}\n\nSubmission:\n{}\n\nEvidence Excerpts:\n{}",
        cand.candidate_label,
        cand.task_prompt,
        cand.submission_text,
        if cand.evidence_excerpts.is_empty() {
            "(none)".to_owned()
        } else {
            cand.evidence_excerpts.join("\n---\n")
        }
    );

    struct MemberEval {
        critic_label: String,
        scores: BTreeMap<String, f64>,
        weighted: f64,
        verdict_pass: bool,
        summary: String,
        dissent_notes: Option<String>,
    }

    let mut evals = Vec::with_capacity(panel.len());
    for (idx, member) in panel.iter().enumerate() {
        let remaining = if let Some(dl) = deadline {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(CoreError::BudgetExceeded(
                    "wall_budget_exhausted_skipping_critic: wall-clock deadline reached before critic call"
                        .to_owned(),
                ));
            }
            Some(rem)
        } else {
            None
        };
        let timeout_ms = remaining
            .map(|rem| u64::try_from(rem.as_millis().max(1)).unwrap_or(u64::MAX));
        let req = LlmRequest {
            model: member.model.clone(),
            static_system_prefix: CLEAN_CRITIC_STATIC_PREFIX.to_owned(),
            messages: vec![ChatMessage::user(prompt.clone())],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: member.reasoning_effort.or(Some(ReasoningEffort::High)),
            cache_hint: None,
            temperature: Some(0.0),
            max_tokens: None,
            timeout_ms,
        };

        let resp = if let Some(rem) = remaining {
            tokio::time::timeout(rem, member.provider.complete(req))
                .await
                .map_err(|_| {
                    CoreError::BudgetExceeded(
                        "wall_budget_exhausted_skipping_critic: critic call timed out at wall-clock deadline"
                            .to_owned(),
                    )
                })??
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(120), member.provider.complete(req))
                .await
                .map_err(|_| {
                    CoreError::BudgetExceeded(
                        "critic call timed out after default 120s".to_owned(),
                    )
                })??
        };
        let json_slice = extract_json_block(&resp.content);
        let parsed: CriticRawResponse = serde_json::from_str(json_slice).map_err(|e| {
            CoreError::plugin(
                PLUGIN_ID,
                format!(
                    "critic '{}' returned invalid JSON review: {e}",
                    member.critic_id
                ),
            )
        })?;

        let normalized_scores =
            normalize_critic_scores(rubric, parsed.verdict.as_deref(), &parsed.scores);
        let (weighted, rubric_pass) = compute_weighted_score(rubric, &normalized_scores);
        let explicit_pass = match parsed.verdict.as_deref().map(str::to_lowercase).as_deref() {
            Some("pass") => true,
            Some("fail") => false,
            _ => rubric_pass,
        };
        let verdict_pass = rubric_pass && explicit_pass;

        let notes = parsed
            .dissent_notes
            .or(parsed.concerns)
            .filter(|s| !s.trim().is_empty());

        evals.push(MemberEval {
            critic_label: format!("Critic {}", idx + 1),
            scores: normalized_scores,
            weighted,
            verdict_pass,
            summary: parsed.summary,
            dissent_notes: notes,
        });
    }

    let (effective_threshold, _) = normalized_rubric_scales(rubric);
    let mean_weighted = evals.iter().map(|e| e.weighted).sum::<f64>() / (evals.len() as f64);
    let pass_votes = evals.iter().filter(|e| e.verdict_pass).count();
    let fail_votes = evals.len().saturating_sub(pass_votes);
    let majority_verdict_pass = pass_votes > fail_votes && mean_weighted >= effective_threshold;

    let mut per_criterion_avg = BTreeMap::new();
    for crit in &rubric.criteria {
        let sum = evals
            .iter()
            .map(|e| e.scores.get(&crit.id).copied().unwrap_or(0.0))
            .sum::<f64>();
        per_criterion_avg.insert(crit.id.clone(), sum / (evals.len() as f64));
    }

    let mut dissents = Vec::new();
    for ev in &evals {
        let verdict_disagrees = ev.verdict_pass != majority_verdict_pass;
        let score_deviates = (ev.weighted - mean_weighted).abs() > dissent_score_delta;
        let has_notes = ev.dissent_notes.is_some();
        let report_notes = has_notes && (evals.len() > 1 || !ev.verdict_pass);

        if verdict_disagrees || score_deviates || report_notes {
            let rationale = ev
                .dissent_notes
                .clone()
                .unwrap_or_else(|| ev.summary.clone());
            dissents.push(DissentRecord {
                critic_label: ev.critic_label.clone(),
                candidate_label: cand.candidate_label.clone(),
                verdict: if ev.verdict_pass {
                    "pass".to_owned()
                } else {
                    "fail".to_owned()
                },
                weighted_score: ev.weighted,
                rationale,
            });
        }
    }

    let combined_summary = evals
        .iter()
        .map(|e| format!("{}: {}", e.critic_label, e.summary))
        .collect::<Vec<_>>()
        .join(" | ");

    Ok((
        CandidateScore {
            candidate_label: cand.candidate_label.clone(),
            candidate_key: cand.candidate_key.clone(),
            weighted_score: mean_weighted,
            passed: majority_verdict_pass,
            per_criterion_avg,
            summary: combined_summary,
        },
        dissents,
    ))
}
