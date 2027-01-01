//! Bounded, fail-open LLM semantic handoff synthesizer for `M05` Hybrid Compaction.
//!
//! Operates strictly over the pruned prefix (`messages[..split_at]`) after tool payloads have
//! been collapsed to compact fingerprints / `[Spill: ...]` references, producing a structured
//! 4-section narrative handoff (`Completed Work`, `Key Decisions & Rejected Paths`,
//! `User Corrections & Preferences`, `Active / Open Work`) while never duplicating the
//! deterministic hard-fact ledger (Blackboard facts, modified files, spill paths).
//!
//! Any timeout, provider error, empty response, or `ReactiveOverflow` flag fails open cleanly
//! to the deterministic working-memory ledger.

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort, Role};

use super::digest::{clip_head_and_tail, parse_spill_refs};
use crate::state_bridge::SpillRegistry;

const MAX_TRANSCRIPT_CHARS: usize = 32_000;
const MAX_HARD_ANCHOR_REF_CHARS: usize = 4_000;
const MAX_SEMANTIC_OUTPUT_TOKENS: u32 = 2_400;
const MAX_SEMANTIC_OUTPUT_CHARS: usize = 6_000;

const SEMANTIC_HANDOFF_SYSTEM_PROMPT: &str = "\
You are a precise context-compaction summarizer producing a handoff note for pruned historical \
conversation turns.

Hard rules:
1. All turns in the transcript occurred BEFORE compaction. Explicitly separate ALREADY COMPLETED \
   work from any genuinely OPEN / IN-PROGRESS work so the agent NEVER re-executes finished tasks.
2. Objective hard facts (modified file paths, blackboard verified facts, spill paths, raw tool \
   logs) are preserved verbatim in a separate deterministic ledger — do NOT copy raw file lists, \
   spill paths, or repetitive tool output.
3. Preserve concrete reasoning chains: WHY approaches were chosen or rejected, what failed, and \
   any user corrections, scope shifts, or preferences expressed across turns.
4. Match the primary language of the user's messages (e.g., Chinese if the user writes in Chinese, \
   English if in English). Keep total output concise (under ~800 words).

Output ONLY these four markdown sections:
### Completed Work (Do Not Re-Run)
### Key Decisions & Rejected Paths
### User Corrections & Preferences
### Active / Open Work";

#[derive(Clone)]
pub struct SemanticCompactor {
    llm: Arc<dyn LlmProvider>,
    model: String,
    timeout: Duration,
}

impl SemanticCompactor {
    pub fn new(llm: Arc<dyn LlmProvider>, model: impl Into<String>, timeout_secs: u64) -> Self {
        Self {
            llm,
            model: model.into(),
            timeout: Duration::from_secs(timeout_secs.clamp(1, 120)),
        }
    }

    pub fn with_model_override(mut self, model_override: Option<&str>) -> Self {
        if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.model = m.to_owned();
        }
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

pub(crate) enum SemanticHandoffOutcome {
    Synthesized(String),
    Fallback(&'static str),
}

fn collapse_ws_compact(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_tool_line(msg: &ChatMessage, spill_registry: Option<&SpillRegistry>) -> String {
    let name = msg.tool_name.as_deref().unwrap_or("tool");
    let spill_path = msg
        .tool_call_id
        .as_ref()
        .and_then(|id| spill_registry.and_then(|reg| reg.get_by_tool_call_id(id.as_str())))
        .map(|rec| rec.path.to_string_lossy().replace('\\', "/"))
        .or_else(|| parse_spill_refs(&msg.content).into_iter().next().map(|s| s.path));
    if let Some(path) = spill_path {
        let preview = clip_head_and_tail(&collapse_ws_compact(msg.content.trim()), 90, 90);
        format!("[Tool {name}] [Spill: {path}] {preview}")
    } else {
        let preview = clip_head_and_tail(&collapse_ws_compact(msg.content.trim()), 120, 120);
        format!("[Tool {name}] {preview}")
    }
}

/// Builds a bounded, tool-collapsed transcript of `pruned_messages` suitable for fast semantic
/// summarization without risking secondary context overflow.
pub(crate) fn build_compact_transcript(
    pruned_messages: &[ChatMessage],
    spill_registry: Option<&SpillRegistry>,
) -> String {
    let mut entries: Vec<(bool, String)> = Vec::with_capacity(pruned_messages.len());
    for msg in pruned_messages {
        match msg.role {
            Role::System => {
                let trimmed = msg.content.trim();
                if trimmed.starts_with("Compaction summary:") {
                    entries.push((true, clip_head_and_tail(trimmed, 1_800, 1_800)));
                }
            }
            Role::User => {
                if msg.plugin_context_source().is_some() {
                    continue;
                }
                let trimmed = msg.content.trim();
                if !trimmed.is_empty() {
                    entries.push((true, format!("[User] {}", clip_head_and_tail(trimmed, 600, 400))));
                }
            }
            Role::Assistant => {
                let trimmed = msg.content.trim();
                if msg.tool_calls.is_empty() {
                    if !trimmed.is_empty() {
                        entries.push((
                            true,
                            format!("[Assistant Final] {}", clip_head_and_tail(trimmed, 400, 800)),
                        ));
                    }
                } else {
                    let tools: Vec<&str> = msg.tool_calls.iter().map(|t| t.name.as_str()).collect();
                    let note = if trimmed.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", clip_head_and_tail(&collapse_ws_compact(trimmed), 140, 100))
                    };
                    entries.push((false, format!("[Assistant -> {}]{note}", tools.join(", "))));
                }
            }
            Role::Tool => {
                entries.push((false, format_tool_line(msg, spill_registry)));
            }
        }
    }

    // Budget enforcement: keep all high-priority entries (User, Assistant Final, prior summary)
    // and trim oldest low-priority tool chatter first if total length exceeds `MAX_TRANSCRIPT_CHARS`.
    let total_chars: usize = entries.iter().map(|(_, s)| s.chars().count() + 1).sum();
    if total_chars <= MAX_TRANSCRIPT_CHARS {
        return entries
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("\n");
    }

    let mut excess = total_chars - MAX_TRANSCRIPT_CHARS;
    let mut keep = vec![true; entries.len()];
    for (idx, (high_priority, text)) in entries.iter().enumerate() {
        if excess == 0 {
            break;
        }
        if !high_priority {
            keep[idx] = false;
            excess = excess.saturating_sub(text.chars().count() + 1);
        }
    }
    let mut out = Vec::new();
    let mut omitted = 0usize;
    for (idx, (_, text)) in entries.into_iter().enumerate() {
        if keep[idx] {
            if omitted > 0 {
                out.push(format!("[... {omitted} earlier tool steps omitted ...]"));
                omitted = 0;
            }
            out.push(text);
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push(format!("[... {omitted} tool steps omitted ...]"));
    }
    let joined = out.join("\n");
    clip_head_and_tail(&joined, MAX_TRANSCRIPT_CHARS / 3, (MAX_TRANSCRIPT_CHARS * 2) / 3)
}

fn is_reasoning_effort_param_rejection(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    let mentions = lower.contains("reasoning_effort")
        || lower.contains("reasoning effort")
        || lower.contains("thinking")
        || lower.contains("effort");
    let rejected = lower.contains("unsupported")
        || lower.contains("invalid")
        || lower.contains("unknown")
        || lower.contains("not allowed")
        || lower.contains("400")
        || lower.contains("bad request");
    mentions && rejected
}

pub(crate) async fn synthesize_semantic_handoff(
    compactor: &SemanticCompactor,
    pruned_messages: &[ChatMessage],
    deterministic_reference: &str,
    spill_registry: Option<&SpillRegistry>,
) -> SemanticHandoffOutcome {
    if compactor.model.trim().is_empty() || pruned_messages.is_empty() {
        return SemanticHandoffOutcome::Fallback("no_model_or_messages");
    }
    let transcript = build_compact_transcript(pruned_messages, spill_registry);
    if transcript.trim().is_empty() {
        return SemanticHandoffOutcome::Fallback("empty_transcript");
    }
    let ref_ledger = clip_head_and_tail(
        deterministic_reference.trim(),
        MAX_HARD_ANCHOR_REF_CHARS / 2,
        MAX_HARD_ANCHOR_REF_CHARS / 2,
    );
    let user_prompt = format!(
        "<deterministic_ledger_already_preserved>\n{ref_ledger}\n</deterministic_ledger_already_preserved>\n\n\
         <pruned_conversation_transcript>\n{transcript}\n</pruned_conversation_transcript>\n\n\
         Produce the 4-section handoff note now."
    );
    let started = std::time::Instant::now();
    let req = LlmRequest {
        model: compactor.model.clone(),
        static_system_prefix: SEMANTIC_HANDOFF_SYSTEM_PROMPT.to_owned(),
        messages: vec![ChatMessage::user(user_prompt)],
        tools: Vec::new(),
        visible_tool_mask: None,
        // Use `Low` (not `Zero`/`Minimal`) so mandatory-thinking models never reject disabling
        // reasoning; if a backend rejects `reasoning_effort` outright, fall back once to `None`.
        reasoning_effort: Some(ReasoningEffort::Low),
        cache_hint: None,
        temperature: Some(0.1),
        max_tokens: Some(MAX_SEMANTIC_OUTPUT_TOKENS),
        timeout_ms: Some(compactor.timeout.as_millis() as u64),
    };

    let first_attempt =
        tokio::time::timeout(compactor.timeout, compactor.llm.complete(req.clone())).await;
    let final_attempt = match first_attempt {
        Ok(Err(ref err)) if is_reasoning_effort_param_rejection(&err.to_string()) => {
            let remaining = compactor.timeout.saturating_sub(started.elapsed());
            if remaining.as_millis() >= 1_000 {
                tracing::info!(
                    provider = compactor.llm.provider_id(),
                    model = %compactor.model,
                    "semantic compaction provider rejected reasoning_effort=low; retrying with reasoning_effort omitted"
                );
                let mut fallback_req = req;
                fallback_req.reasoning_effort = None;
                fallback_req.timeout_ms = Some(remaining.as_millis() as u64);
                tokio::time::timeout(remaining, compactor.llm.complete(fallback_req)).await
            } else {
                first_attempt
            }
        }
        other => other,
    };

    match final_attempt {
        Ok(Ok(resp)) => {
            let trimmed = resp.content.trim();
            if trimmed.is_empty() {
                tracing::warn!(
                    provider = compactor.llm.provider_id(),
                    model = %compactor.model,
                    "semantic compaction returned empty content; falling back to deterministic ledger"
                );
                SemanticHandoffOutcome::Fallback("empty_response")
            } else {
                SemanticHandoffOutcome::Synthesized(clip_head_and_tail(
                    trimmed,
                    MAX_SEMANTIC_OUTPUT_CHARS / 2,
                    MAX_SEMANTIC_OUTPUT_CHARS / 2,
                ))
            }
        }
        Ok(Err(err)) => {
            tracing::warn!(
                provider = compactor.llm.provider_id(),
                model = %compactor.model,
                error = %err,
                "semantic compaction LLM call failed; falling back to deterministic ledger"
            );
            SemanticHandoffOutcome::Fallback("llm_error")
        }
        Err(_) => {
            tracing::warn!(
                provider = compactor.llm.provider_id(),
                model = %compactor.model,
                timeout_secs = compactor.timeout.as_secs(),
                "semantic compaction LLM call timed out; falling back to deterministic ledger"
            );
            SemanticHandoffOutcome::Fallback("timeout")
        }
    }
}

#[cfg(test)]
mod effort_fallback_tests {
    use super::*;
    use std::sync::Mutex;
    use qioqio_core::{CoreError, CoreResult, FinishReason, LlmResponse, TokenUsage};

    struct RejectEffortLlm {
        efforts_seen: Mutex<Vec<Option<ReasoningEffort>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for RejectEffortLlm {
        fn provider_id(&self) -> &str {
            "reject-effort-mock"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.efforts_seen.lock().unwrap().push(request.reasoning_effort);
            if request.reasoning_effort.is_some() {
                return Err(CoreError::Model(
                    "HTTP 400 Bad Request: unsupported parameter reasoning_effort".to_owned(),
                ));
            }
            Ok(LlmResponse {
                content: "### Completed Work (Do Not Re-Run)\n- Done".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                model: request.model,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    #[tokio::test]
    async fn retries_without_reasoning_effort_when_provider_rejects_param() {
        let llm = Arc::new(RejectEffortLlm {
            efforts_seen: Mutex::new(Vec::new()),
        });
        let compactor = SemanticCompactor::new(llm.clone(), "model-no-effort", 30);
        let msgs = vec![
            ChatMessage::user("Inspect target"),
            ChatMessage::assistant("Checked config"),
        ];
        let out = synthesize_semantic_handoff(&compactor, &msgs, "ledger", None).await;
        match out {
            SemanticHandoffOutcome::Synthesized(text) => {
                assert!(text.contains("Completed Work"));
            }
            SemanticHandoffOutcome::Fallback(reason) => {
                panic!("expected synthesized handoff after fallback, got fallback({reason})");
            }
        }
        let seen = llm.efforts_seen.lock().unwrap();
        assert_eq!(*seen, vec![Some(ReasoningEffort::Low), None]);
    }
}
