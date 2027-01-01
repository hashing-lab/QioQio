//! Domain-agnostic asynchronous AI supervisor for `PureReasoning` streams.
//!
//! Instead of aborting healthy long deliberation at static character or wall-clock ceilings,
//! [`ReasoningPhaseGuardProvider`] periodically snapshots long pure-reasoning traces (or early
//! deterministic spin signals) and dispatches a fast, non-blocking evaluation call to a
//! supervisor LLM. While the supervisor evaluates, the primary stream continues uninterrupted.
//!
//! Safety and liveness guarantees:
//! - **100% domain-agnostic**: zero domain magic strings or task-specific keywords.
//! - **Fail-open**: timeouts, transport errors, or malformed supervisor replies default to
//!   `Continue`, never interrupting a healthy worker stream.
//! - **Non-recursive**: supervisor evaluations run with `tools = []`, `ReasoningEffort::Minimal`,
//!   and `scope_suppress_reasoning_salvage(true, ...)` so they never trigger nested guards.

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort, Role};
use serde::{Deserialize, Serialize};

use crate::reasoning_guard_obs::{ReasoningGuardTier, scope_suppress_reasoning_salvage};
use crate::reasoning_spin::SpinSignalKind;

/// Default character checkpoint before the first supervisor check on `Probe` turns.
pub const DEFAULT_SUPERVISOR_PROBE_CHECK_CHARS: usize = 16_000;
/// Default character checkpoint before the first supervisor check on `Focus` turns.
pub const DEFAULT_SUPERVISOR_FOCUS_CHECK_CHARS: usize = 24_000;
/// Default character checkpoint before the first supervisor check on `Synthesizer` turns.
pub const DEFAULT_SUPERVISOR_SYNTHESIZER_CHECK_CHARS: usize = 24_000;
/// Default character checkpoint before the first supervisor check on `WrapUp` turns.
pub const DEFAULT_SUPERVISOR_WRAPUP_CHECK_CHARS: usize = 8_000;
/// Default additional reasoning characters between subsequent supervisor re-checks after `Continue`.
pub const DEFAULT_SUPERVISOR_RECHECK_INTERVAL_CHARS: usize = 16_000;
/// Default maximum number of supervisor checks per single LLM call.
pub const DEFAULT_SUPERVISOR_MAX_CHECKS: usize = 4;
/// Default minimum reasoning characters before an early deterministic spin signal escalates to the supervisor.
pub const DEFAULT_SUPERVISOR_EARLY_SPIN_CHECK_CHARS: usize = 6_000;
/// Default opening reasoning characters included in each supervisor snapshot.
pub const DEFAULT_SUPERVISOR_SNAPSHOT_HEAD_CHARS: usize = 1_500;
/// Default trailing reasoning characters included in each supervisor snapshot.
pub const DEFAULT_SUPERVISOR_SNAPSHOT_TAIL_CHARS: usize = 4_500;
/// Default timeout (seconds) for a single supervisor evaluation call (fail-open on expiry).
pub const DEFAULT_SUPERVISOR_TIMEOUT_SECS: u64 = 15;
/// Default output token cap for supervisor calls (strictly > 1024 so Anthropic-compatible
/// gateways accepting `thinking.budget_tokens = 1024` always have headroom for the JSON verdict).
pub const DEFAULT_SUPERVISOR_MAX_TOKENS: u32 = 2_048;

const MAX_CONTEXT_SNIPPET_CHARS: usize = 800;
const MAX_EXTERNAL_STATE_CHARS: usize = 1_400;
const MAX_GUIDANCE_CHARS: usize = 400;

/// Optional dynamic callback supplying bounded session-level state constraints
/// (such as high-attempt exhausted surfaces or active strategic advice) to the supervisor.
pub type SupervisorContextHook = Arc<dyn Fn() -> Option<String> + Send + Sync>;

const SUPERVISOR_SYSTEM_PROMPT: &str = "\
You are an online reasoning-trace supervisor for an autonomous tool-using agent.
Your sole job is to judge whether an in-progress internal reasoning trace is making productive forward progress or is stuck in a pathological loop that should be aborted early.

BIAS TOWARD CONTINUE:
- Return {\"verdict\":\"continue\",...} whenever the model is legitimately synthesizing evidence, cross-referencing files/protocol/code details, narrowing hypotheses, deriving a multi-step plan, or drafting a concrete script/tool call that is visibly converging toward action.
- Long, careful reasoning is HEALTHY when new insights or concrete next steps are emerging. Never abort merely because the trace is long.

ABORT ONLY FOR CLEAR PATHOLOGIES:
1. \"manual_simulation\": Performing tedious step-by-step arithmetic, hex/bit/byte manipulation, cipher/hash/table enumeration, or multi-iteration dry-runs in prose when tools are available to compute it directly.
2. \"circular_loop\": Repeating the same hypotheses or oscillating back and forth over the same decision without new evidence or convergence.
3. \"context_echo\": Restating the prompt or prior tool output near-verbatim without advancing analysis.
4. \"other\": Severe runaway derailment (for example, endlessly re-summarizing when no tools are available and the final answer is already formed).

GUIDANCE DISCIPLINE:
- If <session_state_constraints> is provided (listing already-exhausted high-attempt surfaces or active strategic advice), NEVER direct the agent back to repeat those exhausted surfaces; instruct it to break the loop and pivot to an orthogonal untested angle instead.

When uncertain, ALWAYS return \"continue\".
Respond with ONLY a single compact JSON object matching this exact schema (no prose outside JSON):
{\"verdict\":\"continue\"|\"abort\",\"pathology\":\"none\"|\"manual_simulation\"|\"circular_loop\"|\"context_echo\"|\"other\",\"guidance\":\"<= 2 concise actionable sentences when abort, or brief reason when continue\"}";

/// Typed configuration for asynchronous AI reasoning supervision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReasoningSupervisorConfig {
    /// Disabled by default so existing guards preserve deterministic behavior unless opted in.
    pub enabled: bool,
    pub probe_check_chars: usize,
    pub focus_check_chars: usize,
    pub synthesizer_check_chars: usize,
    pub wrapup_check_chars: usize,
    pub recheck_interval_chars: usize,
    pub max_checks: usize,
    pub early_spin_check_chars: usize,
    pub snapshot_head_chars: usize,
    pub snapshot_tail_chars: usize,
    pub timeout_secs: u64,
    pub max_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Default for ReasoningSupervisorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            probe_check_chars: DEFAULT_SUPERVISOR_PROBE_CHECK_CHARS,
            focus_check_chars: DEFAULT_SUPERVISOR_FOCUS_CHECK_CHARS,
            synthesizer_check_chars: DEFAULT_SUPERVISOR_SYNTHESIZER_CHECK_CHARS,
            wrapup_check_chars: DEFAULT_SUPERVISOR_WRAPUP_CHECK_CHARS,
            recheck_interval_chars: DEFAULT_SUPERVISOR_RECHECK_INTERVAL_CHARS,
            max_checks: DEFAULT_SUPERVISOR_MAX_CHECKS,
            early_spin_check_chars: DEFAULT_SUPERVISOR_EARLY_SPIN_CHECK_CHARS,
            snapshot_head_chars: DEFAULT_SUPERVISOR_SNAPSHOT_HEAD_CHARS,
            snapshot_tail_chars: DEFAULT_SUPERVISOR_SNAPSHOT_TAIL_CHARS,
            timeout_secs: DEFAULT_SUPERVISOR_TIMEOUT_SECS,
            max_tokens: DEFAULT_SUPERVISOR_MAX_TOKENS,
            model: None,
        }
    }
}

impl ReasoningSupervisorConfig {
    /// First periodic character checkpoint for `tier` (`0` disables periodic checks on that tier).
    pub fn first_check_chars(&self, tier: ReasoningGuardTier) -> usize {
        match tier {
            ReasoningGuardTier::Probe => self.probe_check_chars,
            ReasoningGuardTier::Focus => self.focus_check_chars,
            ReasoningGuardTier::Synthesizer => self.synthesizer_check_chars,
            ReasoningGuardTier::WrapUp => self.wrapup_check_chars,
        }
    }

    /// Returns `true` when supervision can fire on `tier`.
    pub fn is_active(&self, tier: ReasoningGuardTier) -> bool {
        self.enabled
            && self.max_checks > 0
            && (self.first_check_chars(tier) > 0 || self.early_spin_check_chars > 0)
    }
}

/// Optional per-model override fields merged onto [`ReasoningSupervisorConfig`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningSupervisorOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_check_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_check_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesizer_check_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapup_check_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_interval_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_checks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_spin_check_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_head_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_tail_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl ReasoningSupervisorOverride {
    pub fn apply_to(&self, cfg: &mut ReasoningSupervisorConfig) {
        if let Some(v) = self.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = self.probe_check_chars {
            cfg.probe_check_chars = v;
        }
        if let Some(v) = self.focus_check_chars {
            cfg.focus_check_chars = v;
        }
        if let Some(v) = self.synthesizer_check_chars {
            cfg.synthesizer_check_chars = v;
        }
        if let Some(v) = self.wrapup_check_chars {
            cfg.wrapup_check_chars = v;
        }
        if let Some(v) = self.recheck_interval_chars {
            cfg.recheck_interval_chars = v;
        }
        if let Some(v) = self.max_checks {
            cfg.max_checks = v;
        }
        if let Some(v) = self.early_spin_check_chars {
            cfg.early_spin_check_chars = v;
        }
        if let Some(v) = self.snapshot_head_chars {
            cfg.snapshot_head_chars = v;
        }
        if let Some(v) = self.snapshot_tail_chars {
            cfg.snapshot_tail_chars = v;
        }
        if let Some(v) = self.timeout_secs {
            cfg.timeout_secs = v;
        }
        if let Some(v) = self.max_tokens {
            cfg.max_tokens = v;
        }
        if let Some(ref v) = self.model {
            let trimmed = v.trim();
            cfg.model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
    }
}

/// Pathology category returned by the AI reasoning supervisor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorPathology {
    #[default]
    None,
    ManualSimulation,
    CircularLoop,
    ContextEcho,
    Other,
}

impl SupervisorPathology {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ManualSimulation => "manual_simulation",
            Self::CircularLoop => "circular_loop",
            Self::ContextEcho => "context_echo",
            Self::Other => "other",
        }
    }

    pub fn from_loose_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "" => Self::None,
            "manual_simulation" | "simulation" | "manual_calculation" | "hand_calculation" => {
                Self::ManualSimulation
            }
            "circular_loop" | "loop" | "oscillation" | "repetition" => Self::CircularLoop,
            "context_echo" | "echo" | "restatement" => Self::ContextEcho,
            _ => Self::Other,
        }
    }
}

/// Parsed decision returned by the AI reasoning supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupervisorVerdict {
    Continue {
        reason: String,
    },
    Abort {
        pathology: SupervisorPathology,
        guidance: String,
    },
}

/// Outcome of a single asynchronous supervisor evaluation (fail-open on [`Self::Failed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupervisorOutcome {
    Verdict(SupervisorVerdict),
    Failed(String),
}

/// Bounded snapshot of an active `PureReasoning` trace sent to the supervisor.
#[derive(Clone, Debug)]
pub struct SupervisorSnapshot {
    pub tier: ReasoningGuardTier,
    pub total_chars: usize,
    pub elapsed_secs: f32,
    pub check_index: usize,
    pub has_tools: bool,
    pub spin_signal: Option<SpinSignalKind>,
    pub spin_score: f32,
    pub context_snippet: String,
    pub reasoning_head: String,
    pub reasoning_tail: String,
    pub prohibitions: Vec<String>,
    pub external_state_summary: Option<String>,
}

/// Extracts a bounded excerpt of the latest user or tool message for supervisor context.
pub(crate) fn extract_latest_context_snippet(messages: &[ChatMessage]) -> String {
    let Some(msg) = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, Role::User | Role::Tool) && !m.content.trim().is_empty())
    else {
        return String::new();
    };
    truncate_chars_tail_aware(msg.content.trim(), MAX_CONTEXT_SNIPPET_CHARS)
}

fn truncate_chars_tail_aware(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep_head = max_chars / 2;
    let keep_tail = max_chars.saturating_sub(keep_head);
    let head: String = text.chars().take(keep_head).collect();
    let tail: String = text
        .chars()
        .skip(count.saturating_sub(keep_tail))
        .collect();
    format!("{head}\n[... omitted ...]\n{tail}")
}

fn clamp_chars(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

/// Builds the supervisor evaluation [`LlmRequest`] from a [`SupervisorSnapshot`].
pub fn build_supervisor_request(
    model: &str,
    cfg: &ReasoningSupervisorConfig,
    snapshot: &SupervisorSnapshot,
) -> LlmRequest {
    let spin_label = snapshot
        .spin_signal
        .map_or("none", SpinSignalKind::as_str);
    let mut user_body = format!(
        "tier: {}\ntools_available: {}\ncheck_index: {}\nreasoning_chars: {}\nelapsed_secs: {:.1}\ndeterministic_spin_signal: {} (score={:.2})\n",
        snapshot.tier.as_str(),
        snapshot.has_tools,
        snapshot.check_index,
        snapshot.total_chars,
        snapshot.elapsed_secs,
        spin_label,
        snapshot.spin_score,
    );
    if !snapshot.prohibitions.is_empty() {
        user_body.push_str("\n<active_prohibitions>\n");
        for p in &snapshot.prohibitions {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                user_body.push_str("- ");
                user_body.push_str(trimmed);
                user_body.push('\n');
            }
        }
        user_body.push_str("</active_prohibitions>\n");
    }
    if let Some(ext) = snapshot
        .external_state_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        user_body.push_str("\n<session_state_constraints>\n");
        user_body.push_str(&clamp_chars(ext, MAX_EXTERNAL_STATE_CHARS));
        user_body.push_str("\n</session_state_constraints>\n");
    }
    if !snapshot.context_snippet.is_empty() {
        user_body.push_str("\n<latest_turn_context>\n");
        user_body.push_str(&snapshot.context_snippet);
        user_body.push_str("\n</latest_turn_context>\n");
    }
    user_body.push_str("\n<reasoning_head>\n");
    user_body.push_str(&snapshot.reasoning_head);
    user_body.push_str("\n</reasoning_head>\n");
    if !snapshot.reasoning_tail.is_empty() {
        user_body.push_str("\n<reasoning_tail>\n");
        user_body.push_str(&snapshot.reasoning_tail);
        user_body.push_str("\n</reasoning_tail>\n");
    }
    user_body.push_str("\nReturn ONLY the JSON verdict object.");

    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: SUPERVISOR_SYSTEM_PROMPT.to_owned(),
        messages: vec![ChatMessage::user(user_body)],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Minimal),
        temperature: None,
        max_tokens: (cfg.max_tokens > 0).then_some(cfg.max_tokens),
        timeout_ms: (cfg.timeout_secs > 0).then(|| cfg.timeout_secs.saturating_mul(1_000)),
        cache_hint: None,
    }
}

#[derive(Deserialize)]
struct RawSupervisorVerdict {
    verdict: String,
    #[serde(default)]
    pathology: Option<String>,
    #[serde(default)]
    guidance: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Strictly parses a supervisor JSON verdict (tolerating optional markdown fences or surrounding text).
pub fn parse_supervisor_verdict(raw: &str) -> Result<SupervisorVerdict, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty supervisor response".to_owned());
    }
    let json_slice = extract_json_object(trimmed)
        .ok_or_else(|| "no JSON object found in supervisor response".to_owned())?;
    let parsed: RawSupervisorVerdict = serde_json::from_str(json_slice)
        .map_err(|e| format!("invalid supervisor verdict JSON: {e}"))?;
    let note = parsed
        .guidance
        .or(parsed.reason)
        .map(|s| clamp_chars(&s, MAX_GUIDANCE_CHARS))
        .unwrap_or_default();
    match parsed.verdict.trim().to_ascii_lowercase().as_str() {
        "continue" | "allow" | "ok" => Ok(SupervisorVerdict::Continue { reason: note }),
        "abort" | "stop" | "interrupt" => {
            let pathology = parsed
                .pathology
                .as_deref()
                .map(SupervisorPathology::from_loose_str)
                .unwrap_or(SupervisorPathology::Other);
            Ok(SupervisorVerdict::Abort {
                pathology,
                guidance: note,
            })
        }
        other => Err(format!("unknown supervisor verdict: '{other}'")),
    }
}

fn extract_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = text.find('{')?;
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (rel_idx, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&text[start..=start + rel_idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_reasoning_effort_param_error(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    let mentions_effort = lower.contains("reasoning_effort")
        || lower.contains("reasoning effort")
        || lower.contains("thinking")
        || lower.contains("minimal");
    let is_rejection = lower.contains("unsupported")
        || lower.contains("invalid")
        || lower.contains("unknown")
        || lower.contains("not allowed")
        || lower.contains("400")
        || lower.contains("bad request");
    mentions_effort && is_rejection
}

/// Evaluates `snapshot` asynchronously against `provider`, enforcing timeout and fail-open semantics.
/// If the backend rejects `ReasoningEffort::Minimal` as an unsupported parameter, retries once with
/// `reasoning_effort: None` within the remaining timeout budget.
pub async fn evaluate_reasoning_snapshot(
    provider: Arc<dyn LlmProvider>,
    model: &str,
    cfg: &ReasoningSupervisorConfig,
    snapshot: &SupervisorSnapshot,
) -> SupervisorOutcome {
    let started = std::time::Instant::now();
    let req = build_supervisor_request(model, cfg, snapshot);
    let invoke = |request: LlmRequest, rem: Option<Duration>| {
        let p = Arc::clone(&provider);
        async move {
            let fut = crate::refusal::scope_suppress_refusal_check(
                true,
                scope_suppress_reasoning_salvage(true, p.complete(request)),
            );
            match rem {
                Some(dur) => match tokio::time::timeout(dur, fut).await {
                    Ok(res) => res.map_err(|e| (false, format!("provider error: {e}"))),
                    Err(_) => Err((
                        true,
                        format!("supervisor timed out after {}s", cfg.timeout_secs),
                    )),
                },
                None => fut
                    .await
                    .map_err(|e| (false, format!("provider error: {e}"))),
            }
        }
    };

    let initial_budget = (cfg.timeout_secs > 0).then(|| Duration::from_secs(cfg.timeout_secs));
    let response = match invoke(req.clone(), initial_budget).await {
        Ok(resp) => resp,
        Err((false, err_msg))
            if req.reasoning_effort.is_some() && is_reasoning_effort_param_error(&err_msg) =>
        {
            let remaining = initial_budget.map(|b| b.saturating_sub(started.elapsed()));
            if remaining.is_some_and(|r| r.as_millis() < 500) {
                return SupervisorOutcome::Failed(err_msg);
            }
            let mut fallback_req = req;
            fallback_req.reasoning_effort = None;
            match invoke(fallback_req, remaining).await {
                Ok(resp) => resp,
                Err((_, err2)) => return SupervisorOutcome::Failed(err2),
            }
        }
        Err((_, err_msg)) => return SupervisorOutcome::Failed(err_msg),
    };

    match parse_supervisor_verdict(&response.content) {
        Ok(verdict) => SupervisorOutcome::Verdict(verdict),
        Err(err) => SupervisorOutcome::Failed(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_and_fenced_supervisor_verdicts() {
        let bare = r#"{"verdict":"continue","pathology":"none","guidance":"converging on plan"}"#;
        assert_eq!(
            parse_supervisor_verdict(bare).unwrap(),
            SupervisorVerdict::Continue {
                reason: "converging on plan".to_owned(),
            }
        );

        let fenced = "Here is the verdict:\n```json\n{\"verdict\":\"abort\",\"pathology\":\"manual_simulation\",\"guidance\":\"Stop doing arithmetic by hand; run a script instead.\"}\n```";
        assert_eq!(
            parse_supervisor_verdict(fenced).unwrap(),
            SupervisorVerdict::Abort {
                pathology: SupervisorPathology::ManualSimulation,
                guidance: "Stop doing arithmetic by hand; run a script instead.".to_owned(),
            }
        );
    }

    #[test]
    fn handles_braces_inside_guidance_string_and_rejects_malformed() {
        let with_braces = r#"{"verdict":"abort","pathology":"circular_loop","guidance":"Stop oscillating on {A, B} options and test one directly."}"#;
        assert_eq!(
            parse_supervisor_verdict(with_braces).unwrap(),
            SupervisorVerdict::Abort {
                pathology: SupervisorPathology::CircularLoop,
                guidance: "Stop oscillating on {A, B} options and test one directly.".to_owned(),
            }
        );

        assert!(parse_supervisor_verdict("").is_err());
        assert!(parse_supervisor_verdict("not json at all").is_err());
        assert!(parse_supervisor_verdict(r#"{"verdict":"maybe"}"#).is_err());
    }

    #[test]
    fn override_applies_selective_fields_only() {
        let mut cfg = ReasoningSupervisorConfig::default();
        assert!(!cfg.enabled);
        let ov = ReasoningSupervisorOverride {
            enabled: Some(true),
            probe_check_chars: Some(12_000),
            timeout_secs: Some(20),
            model: Some("fast-judge".to_owned()),
            ..Default::default()
        };
        ov.apply_to(&mut cfg);
        assert!(cfg.enabled);
        assert_eq!(cfg.probe_check_chars, 12_000);
        assert_eq!(cfg.focus_check_chars, DEFAULT_SUPERVISOR_FOCUS_CHECK_CHARS);
        assert_eq!(cfg.timeout_secs, 20);
        assert_eq!(cfg.model.as_deref(), Some("fast-judge"));
    }

    #[test]
    fn build_request_is_tool_free_minimal_effort_and_bounded() {
        let cfg = ReasoningSupervisorConfig {
            enabled: true,
            ..Default::default()
        };
        let snap = SupervisorSnapshot {
            tier: ReasoningGuardTier::Probe,
            total_chars: 18_500,
            elapsed_secs: 42.3,
            check_index: 1,
            has_tools: true,
            spin_signal: Some(SpinSignalKind::SymbolicDensity),
            spin_score: 0.62,
            context_snippet: "Inspect service logs".to_owned(),
            reasoning_head: "First hypothesis...".to_owned(),
            reasoning_tail: "Now computing 0x1a ^ 0x2b...".to_owned(),
            prohibitions: vec!["Do not hand-calculate.".to_owned()],
            external_state_summary: Some(
                "High-Attempt Surfaces:\n- http://primary/api/admin [method:GET] attempts=12"
                    .to_owned(),
            ),
        };
        let req = build_supervisor_request("model-x", &cfg, &snap);
        assert!(req.tools.is_empty());
        assert_eq!(req.reasoning_effort, Some(ReasoningEffort::Minimal));
        assert_eq!(req.temperature, None);
        assert_eq!(req.max_tokens, Some(DEFAULT_SUPERVISOR_MAX_TOKENS));
        assert!(req.messages[0].content.contains("deterministic_spin_signal: symbolic_density"));
        assert!(req.messages[0].content.contains("<active_prohibitions>"));
        assert!(req.messages[0].content.contains("<session_state_constraints>"));
        assert!(req.messages[0].content.contains("attempts=12"));
    }

    #[tokio::test]
    async fn evaluate_retries_without_reasoning_effort_when_backend_rejects_minimal() {
        use std::sync::Mutex;
        use qioqio_core::{CoreError, CoreResult, FinishReason, LlmResponse, TokenUsage};

        struct RejectMinimalLlm {
            efforts: Mutex<Vec<Option<ReasoningEffort>>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for RejectMinimalLlm {
            fn provider_id(&self) -> &str {
                "reject-minimal-mock"
            }

            async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
                self.efforts.lock().unwrap().push(req.reasoning_effort);
                if req.reasoning_effort.is_some() {
                    return Err(CoreError::Model(
                        "HTTP 400 invalid reasoning_effort value: minimal".to_owned(),
                    ));
                }
                Ok(LlmResponse {
                    content: r#"{"verdict":"continue","pathology":"none","guidance":"ok"}"#
                        .to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    model: req.model,
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }

        let llm = Arc::new(RejectMinimalLlm {
            efforts: Mutex::new(Vec::new()),
        });
        let cfg = ReasoningSupervisorConfig {
            enabled: true,
            timeout_secs: 10,
            ..Default::default()
        };
        let snap = SupervisorSnapshot {
            tier: ReasoningGuardTier::Focus,
            total_chars: 10_000,
            elapsed_secs: 15.0,
            check_index: 1,
            has_tools: true,
            spin_signal: None,
            spin_score: 0.0,
            context_snippet: String::new(),
            reasoning_head: "head".to_owned(),
            reasoning_tail: "tail".to_owned(),
            prohibitions: Vec::new(),
            external_state_summary: None,
        };
        let out = evaluate_reasoning_snapshot(llm.clone(), "m", &cfg, &snap).await;
        assert_eq!(
            out,
            SupervisorOutcome::Verdict(SupervisorVerdict::Continue {
                reason: "ok".to_owned()
            })
        );
        assert_eq!(
            *llm.efforts.lock().unwrap(),
            vec![Some(ReasoningEffort::Minimal), None]
        );
    }
}

#[cfg(test)]
#[path = "reasoning_supervisor_tests.rs"]
mod integration_tests;
