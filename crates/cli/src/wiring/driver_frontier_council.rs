//! Domain-agnostic asymmetric multi-model consultation ("DeepReplan Council") for `FrontierDriver`.
//!
//! When configured (`QIOQIO_COUNCIL_MODELS` or `QIOQIO_COUNCIL_<1..4>_LLM_*`), `DeepReplan`
//! fans out asymmetric, role-differentiated snapshots to independent consultant models in parallel,
//! gathers their untruncated critiques and orthogonal models, and injects them into the single
//! authoritative Lead Synthesizer under Anti-Consensus & Anti-False-Rejection adjudication rules.
//!
//! Design guarantees:
//! - **Asymmetric de-anchoring**: at least one Clean-Room Constructor receives a stripped view
//!   containing ONLY `<mission_anchors>`, objective `verified_evidence`, and disproved-family
//!   summaries — physically masking the in-flight queue and prior hypotheses to break path bias.
//! - **Zero schema merge conflicts**: only the Lead Synthesizer emits the authoritative JSONL
//!   directive; consultants respond in concise structured plain text.
//! - **Anti-False-Rejection & Explore Quota**: Lead Synthesizer must evaluate proposals by
//!   consistency with observed evidence + premise novelty rather than consensus vote count.
//! - **Fault-tolerant & untruncated**: individual consultant timeouts/errors are skipped cleanly;
//!   all successful opinions are preserved verbatim.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{
    AgentId, CacheHint, CacheMode, ChatMessage, EventEnvelope, EventPayload, ExecutorKind,
    LlmProvider, LlmRequest, ReasoningEffort, SessionState, TokenUsage, ToolSpec,
};
use qioqio_plugins::LivenessTracker;
use qioqio_plugins::m14_frontier_ledger::{CouncilRoundSeatOutcome, CouncilSeatMeta};
use tokio::task::JoinSet;

use super::driver_frontier_helpers::complete_via_stream;

/// Configured external/peer consultant invoked in parallel during `SynthesizerGear::DeepReplan`.
#[derive(Clone)]
pub struct CouncilConsultant {
    pub label: String,
    pub model: String,
    pub llm: Arc<dyn LlmProvider>,
}

/// Asymmetric cognitive perspective assigned to each council seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CouncilRole {
    /// Sees full history + AST diversity telemetry; extracts shared unproven premises and causal
    /// disconnects. Forbidden from suggesting minor tweaks on the existing stalled direction.
    PremiseLoopAuditor,
    /// De-anchored blind view: strips in-flight frontier queue and prior next-entry hypotheses,
    /// retaining only `<mission_anchors>`, objective `verified_evidence`, and concise negative
    /// boundaries to construct genuinely orthogonal structural explanations from scratch.
    CleanRoomConstructor,
    /// Reasons strictly backward from target/deliverable output constraints & invariants.
    ReverseConstraintReasoner,
    /// Proposes method-level strategy pivots (e.g., tracing -> bounded synthesis / instrumentation).
    MethodSwitcher,
}

impl CouncilRole {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::PremiseLoopAuditor => "premise_loop_auditor",
            Self::CleanRoomConstructor => "clean_room_constructor",
            Self::ReverseConstraintReasoner => "reverse_constraint_reasoner",
            Self::MethodSwitcher => "method_switcher",
        }
    }

    pub(crate) fn temperature(self) -> f32 {
        match self {
            Self::PremiseLoopAuditor => 0.2,
            Self::CleanRoomConstructor => 0.45,
            Self::ReverseConstraintReasoner => 0.35,
            Self::MethodSwitcher => 0.4,
        }
    }

    /// Assigns roles deterministically across `total` seats. When only 1 consultant is configured,
    /// assigns `CleanRoomConstructor` (maximum de-anchored contrast against the full-history Lead).
    pub(crate) fn assign_for_seat(seat_idx: usize, total: usize) -> Self {
        if total <= 1 {
            return Self::CleanRoomConstructor;
        }
        match seat_idx % 4 {
            0 => Self::PremiseLoopAuditor,
            1 => Self::CleanRoomConstructor,
            2 => Self::ReverseConstraintReasoner,
            _ => Self::MethodSwitcher,
        }
    }
}

/// Verbatim peer-review response returned by a single council consultant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CouncilOpinion {
    pub label: String,
    pub role: CouncilRole,
    pub model: String,
    pub content: String,
}

/// Parameters for a single `DeepReplan` multi-model consultation round.
pub(crate) struct CouncilCallParams<'a> {
    pub static_system_prefix: &'a str,
    pub tools: Vec<ToolSpec>,
    pub base_synth_prompt: &'a str,
    pub timeout_ms: u64,
    pub liveness: Option<&'a Arc<LivenessTracker>>,
}

/// Splits a Synthesizer prompt into `(snapshot_body, output_contract_tail)` across both the new
/// Action-Tagged JSONL contract and the legacy single-object JSON contract.
fn split_output_contract(prompt: &str) -> (&str, Option<&str>) {
    for marker in [
        "\nReturn ONLY Action-Tagged JSONL",
        "\nReturn ONLY JSON matching:",
        "\ninstructions:",
    ] {
        if let Some((head, _tail)) = prompt.rsplit_once(marker) {
            return (head.trim_end(), Some(&prompt[head.len()..]));
        }
    }
    (prompt.trim_end(), None)
}

/// Builds a de-anchored clean-room view of `snapshot_body` for `CleanRoomConstructor`:
/// strips `existing_frontier_cells`, `carrier_briefs` narrative/next_entry_hypothesis, and
/// `recent_synth_curation`, retaining `<mission_anchors>`, `verified_evidence`, `active_invariants`,
/// and concise `disproved_boundaries` / `negative_claims_audit` lines.
pub(crate) fn build_clean_room_snapshot(snapshot_body: &str) -> String {
    let mut kept = Vec::new();
    let mut skipping_section = false;
    for line in snapshot_body.lines() {
        let trimmed = line.trim_start();
        let is_top_header = !line.starts_with(' ')
            && !line.starts_with('\t')
            && (trimmed.ends_with(':') || trimmed.starts_with("existing_frontier_cells "));

        if is_top_header {
            skipping_section = trimmed.starts_with("existing_frontier_cells")
                || trimmed.starts_with("carrier_briefs")
                || trimmed.starts_with("recent_curations")
                || trimmed.starts_with("instructions:");
            if !skipping_section {
                kept.push(line);
            }
            continue;
        }
        // Inside stripped sections, still preserve explicit `disproved_boundaries:` lines so
        // the blind constructor knows tested family bounds without inheriting old hypotheses.
        if skipping_section {
            if trimmed.starts_with("disproved_boundaries:") || trimmed.starts_with("- [") {
                kept.push(line);
            }
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// Builds the role-specialized domain-agnostic peer-review prompt sent to a council consultant.
pub(crate) fn render_council_review_prompt(base_synth_prompt: &str, role: CouncilRole) -> String {
    let (snapshot_body, _) = split_output_contract(base_synth_prompt);
    let effective_body = match role {
        CouncilRole::CleanRoomConstructor => build_clean_room_snapshot(snapshot_body),
        _ => snapshot_body.to_owned(),
    };

    let role_instructions = match role {
        CouncilRole::PremiseLoopAuditor => "\
Role: Premise & Loop Auditor (Full History View).\n\
You are FORBIDDEN from proposing minor parameter tweaks on already-stalled directions.\n\
Respond concisely in plain structured text covering ONLY:\n\
1. Shared Unproven Premises (2-3 items): Extract the implicit structural assumptions shared across prior failed attempts (cite keys/scopes/AST telemetry) and specify how to invert each premise.\n\
2. Object-to-Sink Causal Disconnects: Identify any confirmed data/state objects that cannot be explained by already-reversed control flow or observed outputs (indicating an unmodeled/eliminated stage or external dependency).\n\
3. Premise-Breaking Direction & Waste Warning: Name 1-2 strictly orthogonal experiments that violate a shared premise, plus any repeating loop to deprioritize.",

        CouncilRole::CleanRoomConstructor => "\
Role: Clean-Room Blind Constructor (De-Anchored View — prior queue & hypotheses intentionally withheld).\n\
Reasoning strictly from `<mission_anchors>` and objective `verified_evidence` above (without knowing what prior workers tried):\n\
1. Orthogonal Structural Models (2-3 mutually distinct items): Construct genuinely different causal mechanisms consistent with all observed facts. Explicitly consider non-closed models (e.g., logic eliminated/omitted by build optimization or external state) and multi-step composite transforms (composition depth 2-3, non-commutative cross-domain ops) where single-step models are insufficient.\n\
2. Minimal Falsifiable Experiment per Model: For each model, state a compact concrete experiment that cleanly verifies or falsifies it.\n\
Stay consistent with observed evidence (do NOT contradict verified facts); novelty is valued over familiarity.",

        CouncilRole::ReverseConstraintReasoner => "\
Role: Reverse-Constraint Reasoner.\n\
Work strictly BACKWARD from the required deliverable/output constraints and observed invariants:\n\
1. Feasibility Constraints: Derive exact structural/format/domain properties any valid solution must satisfy.\n\
2. Under-Explored Pre-Images (1-2 items): Identify input/transform/state families consistent with those backward constraints that have not yet been exhaustively covered.",

        CouncilRole::MethodSwitcher => "\
Role: Method Switcher.\n\
Do NOT guess individual parameters. Propose 1-2 method-level pivots (e.g., switching from manual single-point probing to bounded systematic synthesis over a complete operator basis, dynamic instrumentation, differential probing, or constraint solving) grounded in the current evidence and telemetry.",
    };

    format!(
        "{effective_body}\n\n\
        <multi_model_council_role role=\"{}\">\n\
        Do NOT emit a Frontier JSON/JSONL directive. Respond concisely in structured plain text.\n\
        {role_instructions}\n\
        </multi_model_council_role>",
        role.as_str()
    )
}

/// Full report from one parallel `DeepReplan` council fanout round, combining successful peer
/// opinions with per-seat availability, latency, and token telemetry for contribution scoring.
#[derive(Clone, Debug, Default)]
pub(crate) struct CouncilRoundReport {
    pub opinions: Vec<CouncilOpinion>,
    pub seat_outcomes: Vec<CouncilRoundSeatOutcome>,
    pub total_usage: TokenUsage,
}

impl CouncilRoundReport {
    pub(crate) fn active_seats(&self) -> Vec<CouncilSeatMeta> {
        self.seat_outcomes.iter().map(|o| o.seat.clone()).collect()
    }
}

/// Injects untruncated peer-review opinions into the Lead `DeepReplan` Synthesizer prompt under
/// Anti-Consensus, Anti-False-Rejection, and Explore Portfolio Quota adjudication rules.
pub(crate) fn inject_council_opinions_into_synth_prompt(
    base_synth_prompt: &str,
    opinions: &[CouncilOpinion],
) -> String {
    if opinions.is_empty() {
        return base_synth_prompt.to_owned();
    }
    let mut block = String::from(
        "\n\n<multi_model_council_opinions>\n\
        Independent asymmetric peer reviews on this DeepReplan snapshot.\n\
        Adjudication Discipline (MANDATORY):\n\
        - Anti-Consensus: Agreement across models on a familiar direction is a WEAK signal (often a shared high-prior trap). Prioritize orthogonal novelty over vote count.\n\
        - Anti-False-Rejection: Do NOT reject a novel explore proposal merely because it is not yet proven; rejecting an orthogonal proposal requires citing a directly contradicting `evidence_id` or an already-exhaustive `disproved_boundary`. Consistent-with-evidence hypotheses are admissible.\n\
        - Explore Portfolio Quota: Reserve at least 1-2 `critical`/`high` `slice` or `reopen` ops for premise-breaking orthogonal proposals (with explicit positive `hypothesis` contracts) rather than spending all slots refining already-stalled lines.\n\
        - Contribution Attribution: On any `slice`, `reopen`, or promoted (`high`/`critical`) `reprio` op adopted from a consultant, include `\"origin_consultant\":\"<label>\"` (e.g. `\"council-1\"`; omit for Lead-originated ops). Optionally emit at most one compact `{\"op\":\"council_eval\",\"seat\":\"<label>\",\"verdict\":\"adopted|rejected_duplicate|rejected_contradicts_evidence|noted\",\"reason\":\"<=120 chars\"}` per seat.\n\
        You remain the single authoritative Action-Tagged JSONL emitter.\n",
    );
    for op in opinions {
        block.push_str(&format!(
            "\n<consultant_opinion label=\"{}\" role=\"{}\" model=\"{}\">\n{}\n</consultant_opinion>\n",
            op.label,
            op.role.as_str(),
            op.model,
            op.content.trim()
        ));
    }
    block.push_str("</multi_model_council_opinions>\n");

    for marker in [
        "\nReturn ONLY Action-Tagged JSONL",
        "\nReturn ONLY JSON matching:",
    ] {
        if let Some((head, tail)) = base_synth_prompt.rsplit_once(marker) {
            return format!("{head}{block}{marker}{tail}");
        }
    }
    format!("{base_synth_prompt}{block}")
}

/// Fans out role-specialized `DeepReplan` snapshots to all configured council consultants concurrently.
///
/// Fault-tolerant by design: individual consultant failures or timeouts are skipped and logged,
/// returning all successful opinions in deterministic configuration order plus aggregated usage.
pub(crate) async fn run_deep_replan_council(
    consultants: &[CouncilConsultant],
    session: &dyn SessionState,
    params: CouncilCallParams<'_>,
) -> CouncilRoundReport {
    if consultants.is_empty() {
        return CouncilRoundReport::default();
    }

    let total = consultants.len();
    let static_prefix = Arc::new(params.static_system_prefix.to_owned());
    let tools = Arc::new(params.tools);
    let timeout_ms = params.timeout_ms.max(5_000);
    let wall_limit = Duration::from_millis(timeout_ms);

    let mut set = JoinSet::new();
    for (idx, consultant) in consultants.iter().cloned().enumerate() {
        let role = CouncilRole::assign_for_seat(idx, total);
        let prompt = render_council_review_prompt(params.base_synth_prompt, role);
        let prefix = Arc::clone(&static_prefix);
        let tools_clone = Arc::clone(&tools);
        let liveness = params.liveness.cloned();
        set.spawn(async move {
            let started = Instant::now();
            let req = LlmRequest {
                model: consultant.model.clone(),
                static_system_prefix: (*prefix).clone(),
                messages: vec![ChatMessage::user(prompt)],
                tools: (*tools_clone).clone(),
                visible_tool_mask: Some(BTreeSet::new()),
                reasoning_effort: Some(ReasoningEffort::Medium),
                cache_hint: Some(CacheHint {
                    mode: CacheMode::Ephemeral,
                    cache_key: None,
                }),
                temperature: Some(role.temperature()),
                max_tokens: None,
                timeout_ms: Some(timeout_ms),
            };
            let unbounded_limits = qioqio_llm::ReasoningPhaseLimits {
                max_reasoning_chars: 0,
                max_reasoning_secs: 0,
            };
            let outcome = tokio::time::timeout(
                wall_limit,
                complete_via_stream(
                    consultant.llm.as_ref(),
                    req,
                    None,
                    Some(unbounded_limits),
                    liveness.as_ref(),
                ),
            )
            .await;
            let elapsed_ms = started.elapsed().as_millis();
            (idx, role, consultant.label, consultant.model, elapsed_ms, outcome)
        });
    }

    let mut ordered: Vec<(usize, CouncilOpinion)> = Vec::new();
    let mut ordered_outcomes: Vec<(usize, CouncilRoundSeatOutcome)> = Vec::new();
    let mut total_usage = TokenUsage::default();
    let mut diagnostics: Vec<String> = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, role, label, model, elapsed_ms, Ok(Ok(resp)))) => {
                total_usage.accumulate(&resp.usage);
                let trimmed = resp.content.trim();
                let chars = trimmed.chars().count() as u64;
                let seat = CouncilSeatMeta::new(label.clone(), model.clone(), role.as_str());
                if trimmed.is_empty() {
                    diagnostics.push(format!(
                        "{label}[{}]({model}): empty ({elapsed_ms}ms)",
                        role.as_str()
                    ));
                    ordered_outcomes.push((
                        idx,
                        CouncilRoundSeatOutcome {
                            seat,
                            ok: false,
                            latency_ms: elapsed_ms as u64,
                            output_chars: 0,
                            input_tokens: resp.usage.input_tokens,
                            output_tokens: resp.usage.output_tokens,
                            cached_tokens: resp.usage.cached_tokens,
                            error_kind: Some("empty".to_owned()),
                        },
                    ));
                } else {
                    diagnostics.push(format!(
                        "{label}[{}]({model}): ok {chars} chars ({elapsed_ms}ms) | {trimmed}",
                        role.as_str()
                    ));
                    ordered_outcomes.push((
                        idx,
                        CouncilRoundSeatOutcome {
                            seat,
                            ok: true,
                            latency_ms: elapsed_ms as u64,
                            output_chars: chars,
                            input_tokens: resp.usage.input_tokens,
                            output_tokens: resp.usage.output_tokens,
                            cached_tokens: resp.usage.cached_tokens,
                            error_kind: None,
                        },
                    ));
                    ordered.push((
                        idx,
                        CouncilOpinion {
                            label,
                            role,
                            model,
                            content: trimmed.to_owned(),
                        },
                    ));
                }
            }
            Ok((idx, role, label, model, elapsed_ms, Ok(Err(err)))) => {
                let seat = CouncilSeatMeta::new(label.clone(), model.clone(), role.as_str());
                let err_lower = err.to_string().to_ascii_lowercase();
                let is_quota_or_auth = err_lower.contains("402")
                    || err_lower.contains("401")
                    || err_lower.contains("403")
                    || err_lower.contains("insufficient")
                    || err_lower.contains("quota")
                    || err_lower.contains("balance");
                let error_kind = if is_quota_or_auth {
                    "skipped_quota"
                } else {
                    "error"
                };
                ordered_outcomes.push((
                    idx,
                    CouncilRoundSeatOutcome {
                        seat,
                        ok: false,
                        latency_ms: elapsed_ms as u64,
                        output_chars: 0,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        error_kind: Some(error_kind.to_owned()),
                    },
                ));
                if is_quota_or_auth {
                    diagnostics.push(format!(
                        "{label}[{}]({model}): skipped_quota ({elapsed_ms}ms)",
                        role.as_str()
                    ));
                } else {
                    diagnostics.push(format!(
                        "{label}[{}]({model}): err ({elapsed_ms}ms): {err}",
                        role.as_str()
                    ));
                }
            }
            Ok((idx, role, label, model, elapsed_ms, Err(_))) => {
                let seat = CouncilSeatMeta::new(label.clone(), model.clone(), role.as_str());
                ordered_outcomes.push((
                    idx,
                    CouncilRoundSeatOutcome {
                        seat,
                        ok: false,
                        latency_ms: elapsed_ms as u64,
                        output_chars: 0,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        error_kind: Some("timeout".to_owned()),
                    },
                ));
                diagnostics.push(format!(
                    "{label}[{}]({model}): timeout ({elapsed_ms}ms)",
                    role.as_str()
                ));
            }
            Err(join_err) => {
                diagnostics.push(format!("council task join error: {join_err}"));
            }
        }
    }

    ordered.sort_by_key(|(idx, _)| *idx);
    ordered_outcomes.sort_by_key(|(idx, _)| *idx);
    let opinions: Vec<CouncilOpinion> = ordered.into_iter().map(|(_, op)| op).collect();
    let seat_outcomes: Vec<CouncilRoundSeatOutcome> =
        ordered_outcomes.into_iter().map(|(_, o)| o).collect();

    let council_agent = AgentId::from_string("frontier-council");
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            council_agent,
            ExecutorKind::Native,
            EventPayload::VerificationResult {
                verifier: "frontier_council".to_owned(),
                passed: !opinions.is_empty(),
                summary: format!(
                    "deep_replan council ok={}/{} ({}ms budget)",
                    opinions.len(),
                    consultants.len(),
                    timeout_ms
                ),
                diagnostics,
            },
        ))
        .await;

    CouncilRoundReport {
        opinions,
        seat_outcomes,
        total_usage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use qioqio_core::{
        BudgetLimits, CoreError, CoreResult, DefaultSessionState, FinishReason, InMemoryEventLog,
        LlmResponse, LlmStreamChunk, SessionId,
    };
    use tokio::sync::mpsc;

    struct StubLlm {
        reply: std::result::Result<String, String>,
    }

    #[async_trait]
    impl LlmProvider for StubLlm {
        fn provider_id(&self) -> &str {
            "stub-council"
        }

        async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
            match &self.reply {
                Ok(text) => Ok(LlmResponse {
                    model: "stub".to_owned(),
                    content: text.clone(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 100,
                        output_tokens: 40,
                        ..TokenUsage::default()
                    },
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                }),
                Err(msg) => Err(CoreError::plugin("stub-council", msg.clone())),
            }
        }

        async fn stream(
            &self,
            req: LlmRequest,
        ) -> CoreResult<mpsc::Receiver<CoreResult<LlmStreamChunk>>> {
            let (tx, rx) = mpsc::channel(2);
            let res = self.complete(req).await;
            let _ = tx.send(res.map(LlmStreamChunk::Done)).await;
            Ok(rx)
        }
    }

    #[test]
    fn clean_room_strips_prior_queue_and_adjudication_uses_anti_consensus_rules() {
        let base = "<mission_anchors>\nGoal: recover transform\n</mission_anchors>\n\
verified_evidence:\n  - [ev-1] static blob 31B observed\n\
existing_frontier_cells (gear=deep_replan):\n  - STALE_PRIOR_CELL_SHOULD_BE_STRIPPED\n\
carrier_briefs:\n  carrier=local\n  next_entry_hypothesis: STALE_NEXT_HYPOTHESIS\n  disproved_boundaries: [worker-scoped] single-byte XOR\n\
Return ONLY Action-Tagged JSONL (one flat JSON object per line):\n{\"op\":\"summary\",\"text\":\"ok\"}";

        let blind = render_council_review_prompt(base, CouncilRole::CleanRoomConstructor);
        assert!(blind.contains("Goal: recover transform"));
        assert!(blind.contains("[ev-1] static blob 31B observed"));
        assert!(blind.contains("disproved_boundaries: [worker-scoped] single-byte XOR"));
        assert!(!blind.contains("STALE_PRIOR_CELL_SHOULD_BE_STRIPPED"));
        assert!(!blind.contains("STALE_NEXT_HYPOTHESIS"));
        assert!(!blind.contains("Return ONLY Action-Tagged JSONL"));

        let long_tail = format!("{}END_MARKER_VERBATIM", "x".repeat(4_000));
        let injected = inject_council_opinions_into_synth_prompt(
            base,
            &[CouncilOpinion {
                label: "council-1".to_owned(),
                role: CouncilRole::CleanRoomConstructor,
                model: "glm-5.4".to_owned(),
                content: long_tail.clone(),
            }],
        );
        assert!(injected.contains(&long_tail), "opinion must not be truncated");
        assert!(injected.contains("Anti-Consensus"));
        assert!(injected.contains("Anti-False-Rejection"));
        assert!(injected.contains("Explore Portfolio Quota"));
        assert!(injected.contains("origin_consultant"));
        assert!(injected.contains("council_eval"));
        assert!(
            injected.ends_with(
                "\nReturn ONLY Action-Tagged JSONL (one flat JSON object per line):\n{\"op\":\"summary\",\"text\":\"ok\"}"
            ),
            "lead synthesizer JSONL contract must remain trailing"
        );
    }

    #[tokio::test]
    async fn council_fanout_assigns_asymmetric_roles_and_tolerates_partial_failure() {
        let session = DefaultSessionState::new(
            SessionId::new(),
            Arc::new(InMemoryEventLog::new()),
            BudgetLimits::default(),
            Vec::new(),
        );
        let consultants = vec![
            CouncilConsultant {
                label: "council-1".to_owned(),
                model: "model-a".to_owned(),
                llm: Arc::new(StubLlm {
                    reply: Ok("1. Shared premise: single-step op.".to_owned()),
                }),
            },
            CouncilConsultant {
                label: "council-2".to_owned(),
                model: "model-broken".to_owned(),
                llm: Arc::new(StubLlm {
                    reply: Err("429 rate limited".to_owned()),
                }),
            },
            CouncilConsultant {
                label: "council-3".to_owned(),
                model: "model-b".to_owned(),
                llm: Arc::new(StubLlm {
                    reply: Ok("2. Backward constraint implies composite pre-image.".to_owned()),
                }),
            },
        ];

        let report = run_deep_replan_council(
            &consultants,
            &session,
            CouncilCallParams {
                static_system_prefix: "prefix",
                tools: Vec::new(),
                base_synth_prompt: "Snapshot\nReturn ONLY Action-Tagged JSONL\n{}",
                timeout_ms: 5_000,
                liveness: None,
            },
        )
        .await;

        assert_eq!(report.opinions.len(), 2);
        assert_eq!(report.opinions[0].role, CouncilRole::PremiseLoopAuditor);
        assert_eq!(
            report.opinions[1].role,
            CouncilRole::ReverseConstraintReasoner
        );
        assert_eq!(report.total_usage.input_tokens, 200);
        assert_eq!(report.total_usage.output_tokens, 80);
        assert_eq!(report.seat_outcomes.len(), 3);
        assert!(report.seat_outcomes[0].ok);
        assert!(!report.seat_outcomes[1].ok);
        assert_eq!(report.seat_outcomes[1].error_kind.as_deref(), Some("error"));
        assert!(report.seat_outcomes[2].ok);
        assert_eq!(report.seat_outcomes[0].input_tokens, 100);
    }
}
