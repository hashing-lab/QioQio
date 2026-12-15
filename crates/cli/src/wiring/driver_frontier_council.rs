//! Domain-agnostic multi-model consultation ("DeepReplan Council") for `FrontierDriver`.
//!
//! When configured (`QIOQIO_COUNCIL_MODELS` or `QIOQIO_COUNCIL_<1..4>_LLM_*`), `DeepReplan`
//! fans out the current read-only evidence & frontier snapshot to one or more independent
//! consultant models in parallel, gathers their untruncated peer-review critiques (focusing on
//! hidden assumptions, premature negative conclusions, and strictly orthogonal hypotheses), and
//! injects them into the single authoritative Lead Synthesizer as advisory input.
//!
//! Design guarantees:
//! - **Zero schema merge conflicts**: only the Lead Synthesizer emits the authoritative JSON
//!   `SynthesizerDirective`; consultants respond in plain structured peer-review prose.
//! - **Fault-tolerant**: individual consultant timeouts or errors are logged and skipped without
//!   blocking or aborting `DeepReplan`.
//! - **Untruncated handoff**: full consultant opinions are preserved verbatim when injected into
//!   the Lead Synthesizer prompt.
//! - **Zero cost when unset**: empty consultant list performs zero calls and adds zero tokens.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{
    AgentId, CacheHint, CacheMode, ChatMessage, EventEnvelope, EventPayload, ExecutorKind,
    LlmProvider, LlmRequest, ReasoningEffort, SessionState, TokenUsage, ToolSpec,
};
use qioqio_plugins::LivenessTracker;
use tokio::task::JoinSet;

use super::driver_frontier_helpers::complete_via_stream;

/// Configured external/peer consultant invoked in parallel during `SynthesizerGear::DeepReplan`.
#[derive(Clone)]
pub struct CouncilConsultant {
    pub label: String,
    pub model: String,
    pub llm: Arc<dyn LlmProvider>,
}

/// Verbatim peer-review response returned by a single council consultant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CouncilOpinion {
    pub label: String,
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

/// Builds the domain-agnostic peer-review prompt sent to each council consultant.
///
/// Strips the Lead Synthesizer's trailing JSON schema directive (if present) so consultants focus
/// purely on critical premise auditing and orthogonal hypothesis generation in concise plain text.
pub(crate) fn render_council_review_prompt(base_synth_prompt: &str) -> String {
    let snapshot_body = base_synth_prompt
        .rsplit_once("\nReturn ONLY JSON matching:")
        .map_or(base_synth_prompt, |(head, _)| head)
        .trim_end();
    format!(
        "{snapshot_body}\n\n\
        <multi_model_council_role>\n\
        You are an independent peer-review consultant assisting the Lead Planner during a DeepReplan stall/audit pass.\n\
        Do NOT emit a Frontier JSON directive. Respond concisely in structured plain text covering ONLY these 3 sections:\n\
        1. Premise & Negative-Claim Audit: Identify any hidden assumption, premature generalization, untested complement, or search-exclusion ban smuggled into `active_invariants`, `disproved_boundaries`, or `negative_claims_audit` (cite exact keys/evidence IDs).\n\
        2. Orthogonal Next Hypotheses (1-3 items): Propose strictly non-overlapping hypotheses or under-explored surfaces grounded in observed evidence and `<mission_anchors>` that are NOT already covered by active frontier cells.\n\
        3. Loop / Waste Warning: Call out any repetitive low-yield loop or settled surface that should be deprioritized.\n\
        Stay strictly evidence-grounded; if no strong flaw or orthogonal lead exists, say so plainly.\n\
        </multi_model_council_role>"
    )
}

/// Injects untruncated peer-review opinions into the Lead `DeepReplan` Synthesizer prompt.
pub(crate) fn inject_council_opinions_into_synth_prompt(
    base_synth_prompt: &str,
    opinions: &[CouncilOpinion],
) -> String {
    if opinions.is_empty() {
        return base_synth_prompt.to_owned();
    }
    let mut block = String::from(
        "\n\n<multi_model_council_opinions>\n\
        Advisory peer reviews from independent consultant models on this exact snapshot.\n\
        Verify every claim against the raw evidence above; adopt valid premise corrections, boundary retractions, or orthogonal hypotheses, and reject unsupported guesses. You remain the single authoritative JSON emitter.\n",
    );
    for op in opinions {
        block.push_str(&format!(
            "\n<consultant_opinion label=\"{}\" model=\"{}\">\n{}\n</consultant_opinion>\n",
            op.label,
            op.model,
            op.content.trim()
        ));
    }
    block.push_str("</multi_model_council_opinions>\n");

    if let Some((head, tail)) = base_synth_prompt.rsplit_once("\nReturn ONLY JSON matching:") {
        format!("{head}{block}\nReturn ONLY JSON matching:{tail}")
    } else {
        format!("{base_synth_prompt}{block}")
    }
}

/// Fans out the `DeepReplan` snapshot to all configured council consultants concurrently.
///
/// Fault-tolerant by design: individual consultant failures or timeouts are skipped and logged,
/// returning all successful opinions in deterministic configuration order plus aggregated usage.
pub(crate) async fn run_deep_replan_council(
    consultants: &[CouncilConsultant],
    session: &dyn SessionState,
    params: CouncilCallParams<'_>,
) -> (Vec<CouncilOpinion>, TokenUsage) {
    if consultants.is_empty() {
        return (Vec::new(), TokenUsage::default());
    }

    let review_prompt = Arc::new(render_council_review_prompt(params.base_synth_prompt));
    let static_prefix = Arc::new(params.static_system_prefix.to_owned());
    let tools = Arc::new(params.tools);
    let timeout_ms = params.timeout_ms.max(5_000);
    let wall_limit = Duration::from_millis(timeout_ms);

    let mut set = JoinSet::new();
    for (idx, consultant) in consultants.iter().cloned().enumerate() {
        let prompt = Arc::clone(&review_prompt);
        let prefix = Arc::clone(&static_prefix);
        let tools_clone = Arc::clone(&tools);
        let liveness = params.liveness.cloned();
        set.spawn(async move {
            let started = Instant::now();
            let req = LlmRequest {
                model: consultant.model.clone(),
                static_system_prefix: (*prefix).clone(),
                messages: vec![ChatMessage::user((*prompt).clone())],
                tools: (*tools_clone).clone(),
                visible_tool_mask: Some(BTreeSet::new()),
                reasoning_effort: Some(ReasoningEffort::Medium),
                cache_hint: Some(CacheHint {
                    mode: CacheMode::Ephemeral,
                    cache_key: None,
                }),
                temperature: Some(0.2),
                max_tokens: None,
                timeout_ms: Some(timeout_ms),
            };
            let outcome = tokio::time::timeout(
                wall_limit,
                complete_via_stream(consultant.llm.as_ref(), req, None, None, liveness.as_ref()),
            )
            .await;
            let elapsed_ms = started.elapsed().as_millis();
            (idx, consultant.label, consultant.model, elapsed_ms, outcome)
        });
    }

    let mut ordered: Vec<(usize, CouncilOpinion)> = Vec::new();
    let mut total_usage = TokenUsage::default();
    let mut diagnostics: Vec<String> = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, label, model, elapsed_ms, Ok(Ok(resp)))) => {
                total_usage.accumulate(&resp.usage);
                let trimmed = resp.content.trim();
                if trimmed.is_empty() {
                    diagnostics.push(format!("{label}({model}): empty ({elapsed_ms}ms)"));
                } else {
                    diagnostics.push(format!(
                        "{label}({model}): ok {} chars ({elapsed_ms}ms)",
                        trimmed.chars().count()
                    ));
                    ordered.push((
                        idx,
                        CouncilOpinion {
                            label,
                            model,
                            content: trimmed.to_owned(),
                        },
                    ));
                }
            }
            Ok((_, label, model, elapsed_ms, Ok(Err(err)))) => {
                diagnostics.push(format!("{label}({model}): err ({elapsed_ms}ms): {err}"));
            }
            Ok((_, label, model, elapsed_ms, Err(_))) => {
                diagnostics.push(format!("{label}({model}): timeout ({elapsed_ms}ms)"));
            }
            Err(join_err) => {
                diagnostics.push(format!("council task join error: {join_err}"));
            }
        }
    }

    ordered.sort_by_key(|(idx, _)| *idx);
    let opinions: Vec<CouncilOpinion> = ordered.into_iter().map(|(_, op)| op).collect();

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

    (opinions, total_usage)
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
    fn council_prompt_strips_json_tail_and_injection_preserves_full_opinion() {
        let base = "Snapshot facts...\nReturn ONLY JSON matching:\n{\"new_slices\":[]}";
        let review = render_council_review_prompt(base);
        assert!(review.contains("Snapshot facts..."));
        assert!(!review.contains("Return ONLY JSON matching:"));
        assert!(review.contains("<multi_model_council_role>"));

        let long_tail = format!("{}END_MARKER_VERBATIM", "x".repeat(4_000));
        let injected = inject_council_opinions_into_synth_prompt(
            base,
            &[CouncilOpinion {
                label: "council-1".to_owned(),
                model: "glm-5.4".to_owned(),
                content: long_tail.clone(),
            }],
        );
        assert!(injected.contains(&long_tail), "opinion must not be truncated");
        assert!(injected.contains("<multi_model_council_opinions>"));
        assert!(
            injected.ends_with("\nReturn ONLY JSON matching:\n{\"new_slices\":[]}"),
            "lead synthesizer JSON contract must remain trailing"
        );
    }

    #[tokio::test]
    async fn council_fanout_preserves_order_and_tolerates_partial_failure() {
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
                    reply: Ok("1. Premise flaw found on invariant X.".to_owned()),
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
                    reply: Ok("2. Orthogonal hypothesis Y.".to_owned()),
                }),
            },
        ];

        let (opinions, usage) = run_deep_replan_council(
            &consultants,
            &session,
            CouncilCallParams {
                static_system_prefix: "prefix",
                tools: Vec::new(),
                base_synth_prompt: "Snapshot\nReturn ONLY JSON matching:\n{}",
                timeout_ms: 5_000,
                liveness: None,
            },
        )
        .await;

        assert_eq!(opinions.len(), 2);
        assert_eq!(opinions[0].label, "council-1");
        assert_eq!(opinions[1].label, "council-3");
        assert_eq!(usage.input_tokens, 200);
        assert_eq!(usage.output_tokens, 80);
    }
}
