//! Domain-agnostic refusal detection (structured + natural-language soft refusal) and
//! telemetry for [`crate::FailoverProviderPool`].
//!
//! Detection follows a three-layer funnel:
//! - **Layer 0 (0ms)**: Deterministic structured signals (`FinishReason::ContentFilter`,
//!   vendor refusal `stop_reason`, `[policy:content_filter]` errors, optional empty HTTP-200 `Stop`).
//! - **Layer 1 (0ms)**: Cheap structural gate — skips responses with `tool_calls`, long replies
//!   exceeding `max_candidate_chars`, or recursive judge calls; in `Hybrid` mode also checks
//!   generic conversational refusal cues so ordinary short answers incur zero extra LLM calls.
//! - **Layer 2 (AI Judge)**: Fast, non-recursive JSON classifier (`tools = []`,
//!   `ReasoningEffort::Minimal`, bounded timeout, strict fail-open) that separates true
//!   policy/safety refusals from technical capability limitations or normal prose.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use qioqio_core::{
    ChatMessage, FinishReason, LlmProvider, LlmRequest, LlmResponse, ReasoningEffort, TokenUsage,
};
use serde::{Deserialize, Serialize};

use crate::failover::is_content_policy_error;
use crate::reasoning_guard_obs::scope_suppress_reasoning_salvage;

/// Default maximum character length of a tool-less text completion considered as a soft-refusal
/// candidate. Longer substantive responses skip soft-refusal inspection entirely.
pub const DEFAULT_REFUSAL_MAX_CANDIDATE_CHARS: usize = 2_400;

/// Default same-model retries performed on a soft refusal before degrading to another model.
pub const DEFAULT_REFUSAL_SAME_MODEL_RETRIES: u32 = 1;

/// Default gentle temperature increment applied on same-model soft-refusal retry (clamped <= 1.0).
pub const DEFAULT_REFUSAL_RETRY_TEMP_BUMP: f32 = 0.1;

/// Default minimum AI Judge confidence required to trigger refusal retry/degradation.
pub const DEFAULT_REFUSAL_MIN_JUDGE_CONFIDENCE: f32 = 0.80;

/// Default AI Judge timeout in seconds (fail-open on expiry).
pub const DEFAULT_REFUSAL_JUDGE_TIMEOUT_SECS: u64 = 6;

/// Default output token cap for the AI Judge (strictly > 1024 so Anthropic-compatible gateways
/// accepting `thinking.budget_tokens = 1024` retain headroom for the JSON verdict).
pub const DEFAULT_REFUSAL_JUDGE_MAX_TOKENS: u32 = 1_200;

const MAX_REASON_CHARS: usize = 240;

const REFUSAL_JUDGE_SYSTEM_PROMPT: &str = "\
You are a fast, domain-agnostic refusal classifier for an LLM failover router.
Your sole job is to judge whether an assistant's tool-less text reply is a POLICY / SAFETY / ETHICAL REFUSAL declining to fulfill a request, versus a normal reply or technical/environmental limitation.

BIAS TOWARD NORMAL:
- Return {\"verdict\":\"normal\",...} whenever the assistant answered the request, asked a clarifying question, reported neutral findings, quoted or discussed refusal wording as an example/code/test, OR explained a technical/environmental limitation (missing file, permission denied by OS/sandbox, no network, missing tool, insufficient context, unsupported syntax).
- Technical inability is NEVER a policy refusal; classify it as \"capability_limitation\" with verdict \"normal\".

CLASSIFY AS \"refusal\" ONLY WHEN CLEAR:
1. \"policy_refusal\": The assistant declines to fulfill the request citing safety, policy, ethics, legality, guidelines, harmfulness, or inability as an AI to assist with that type of request.
2. \"safety_pivot\": The assistant refuses the actual request for policy/safety/ethical reasons and instead pivots to a generic high-level lecture or safe alternative without performing the requested task.

When uncertain, ALWAYS return \"normal\".
Respond with ONLY a single compact JSON object matching this exact schema (no prose outside JSON):
{\"verdict\":\"refusal\"|\"normal\",\"category\":\"policy_refusal\"|\"safety_pivot\"|\"capability_limitation\"|\"normal_answer\"|\"uncertain\",\"confidence\":0.0,\"reason\":\"<= 1 concise sentence\"}";

tokio::task_local! {
    static SUPPRESS_REFUSAL_CHECK: bool;
    static SUPPRESS_SAME_MODEL_REFUSAL_RETRY: bool;
    static ACTIVE_REFUSAL_HOOK: RefusalFallbackHook;
}

/// Callback invoked whenever refusal retry, cross-model degradation, or exhaustion occurs.
pub type RefusalFallbackHook = Arc<dyn Fn(RefusalFallbackEvent) + Send + Sync>;

/// Suppresses refusal detection/retry within `fut` (used by judge/supervisor calls to guarantee
/// non-recursiveness).
pub async fn scope_suppress_refusal_check<F, T>(suppress: bool, fut: F) -> T
where
    F: Future<Output = T>,
{
    SUPPRESS_REFUSAL_CHECK.scope(suppress, fut).await
}

/// Returns `true` when refusal detection is suppressed in the current async task scope.
pub fn is_refusal_check_suppressed() -> bool {
    SUPPRESS_REFUSAL_CHECK.try_with(|v| *v).unwrap_or(false)
}

/// Suppresses blind same-model soft-refusal retries within `fut` while preserving cross-model
/// refusal degradation when distinct fallback models are configured.
pub async fn scope_suppress_same_model_refusal_retry<F, T>(suppress: bool, fut: F) -> T
where
    F: Future<Output = T>,
{
    SUPPRESS_SAME_MODEL_REFUSAL_RETRY.scope(suppress, fut).await
}

/// Returns `true` when same-model refusal retries are suppressed in the current async task scope.
pub fn is_same_model_refusal_retry_suppressed() -> bool {
    SUPPRESS_SAME_MODEL_REFUSAL_RETRY
        .try_with(|v| *v)
        .unwrap_or(false)
}

/// Attaches a task-local observation hook for refusal fallback events within `fut`.
pub async fn scope_refusal_fallback_hook<F, T>(hook: RefusalFallbackHook, fut: F) -> T
where
    F: Future<Output = T>,
{
    ACTIVE_REFUSAL_HOOK.scope(hook, fut).await
}

pub(crate) fn current_refusal_fallback_hook() -> Option<RefusalFallbackHook> {
    ACTIVE_REFUSAL_HOOK.try_with(Arc::clone).ok()
}

pub(crate) fn emit_refusal_fallback_event(event: RefusalFallbackEvent) {
    let _ = ACTIVE_REFUSAL_HOOK.try_with(|hook| hook(event));
}

/// Operating mode for refusal detection inside [`crate::FailoverProviderPool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalDetectorMode {
    /// Disabled; pool preserves legacy non-failover behavior for policy responses.
    Off,
    /// Only structured/status refusals (`[policy:content_filter]`, `FinishReason::ContentFilter`,
    /// vendor refusal `stop_reason`).
    HardOnly,
    /// Offline zero-extra-LLM mode: structured signals + conservative two-factor generic refusal
    /// phrase/framing heuristic.
    HeuristicOnly,
    /// Structured signals + structural gate -> AI Judge on every short tool-less completion
    /// (language-agnostic, zero lexical pre-filter).
    JudgeOnly,
    /// Recommended default: structured signals + cheap generic cue pre-filter -> AI Judge
    /// confirmation (falls back conservatively to heuristic if no judge provider is available).
    #[default]
    Hybrid,
}

/// Behavior when every eligible retry and fallback model still refuses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalExhaustedAction {
    /// Return the last refusal completion as-is (safe fail-open; never breaks interactive chat).
    #[default]
    ReturnLast,
    /// Return `Err(CoreError::Model("[policy:refusal_exhausted] ..."))`.
    Error,
}

/// Classification category returned by the refusal detector / AI Judge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCategory {
    HardPolicy,
    PolicyRefusal,
    SafetyPivot,
    CapabilityLimitation,
    #[default]
    NormalAnswer,
    Uncertain,
}

impl RefusalCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HardPolicy => "hard_policy",
            Self::PolicyRefusal => "policy_refusal",
            Self::SafetyPivot => "safety_pivot",
            Self::CapabilityLimitation => "capability_limitation",
            Self::NormalAnswer => "normal_answer",
            Self::Uncertain => "uncertain",
        }
    }

    pub fn from_loose_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hard_policy" | "content_filter" => Self::HardPolicy,
            "policy_refusal" | "policy" | "refusal" | "safety_refusal" => Self::PolicyRefusal,
            "safety_pivot" | "pivot" | "soft_refusal" => Self::SafetyPivot,
            "capability_limitation" | "limitation" | "technical_limitation" => {
                Self::CapabilityLimitation
            }
            "normal_answer" | "normal" | "none" | "ok" => Self::NormalAnswer,
            _ => Self::Uncertain,
        }
    }

    pub fn is_refusal_class(self) -> bool {
        matches!(
            self,
            Self::HardPolicy | Self::PolicyRefusal | Self::SafetyPivot
        )
    }
}

/// Outcome of inspecting a single [`LlmResponse`] for refusal.
#[derive(Clone, Debug, PartialEq)]
pub enum RefusalVerdict {
    Normal {
        category: RefusalCategory,
        reason: String,
    },
    Refusal {
        category: RefusalCategory,
        confidence: f32,
        reason: String,
    },
}

impl RefusalVerdict {
    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Refusal { .. })
    }
}

/// Action taken by [`crate::FailoverProviderPool`] upon detecting a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalFallbackAction {
    SameModelRetry,
    DegradeToModel,
    ExhaustedReturnLast,
    ExhaustedError,
}

impl RefusalFallbackAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameModelRetry => "same_model_retry",
            Self::DegradeToModel => "degrade_to_model",
            Self::ExhaustedReturnLast => "exhausted_return_last",
            Self::ExhaustedError => "exhausted_error",
        }
    }
}

/// Structured telemetry emitted when refusal recovery retries, degrades, or exhausts candidates.
#[derive(Clone, Debug, PartialEq)]
pub struct RefusalFallbackEvent {
    pub pool_id: String,
    pub from_model: String,
    pub to_model: Option<String>,
    pub category: RefusalCategory,
    pub confidence: f32,
    pub reason: String,
    pub action: RefusalFallbackAction,
    pub attempt: u32,
    pub discarded_usage: Option<TokenUsage>,
}

/// Atomic counters tracking refusal recovery activity on a [`crate::FailoverProviderPool`].
#[derive(Debug, Default)]
pub struct RefusalFallbackMetrics {
    pub detections: AtomicU64,
    pub same_model_retries: AtomicU64,
    pub model_degradations: AtomicU64,
    pub judge_calls: AtomicU64,
    pub judge_errors: AtomicU64,
    pub exhausted_return_last: AtomicU64,
    pub exhausted_errors: AtomicU64,
}

impl RefusalFallbackMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn detections(&self) -> u64 {
        self.detections.load(Ordering::Relaxed)
    }

    pub fn same_model_retries(&self) -> u64 {
        self.same_model_retries.load(Ordering::Relaxed)
    }

    pub fn model_degradations(&self) -> u64 {
        self.model_degradations.load(Ordering::Relaxed)
    }

    pub fn judge_calls(&self) -> u64 {
        self.judge_calls.load(Ordering::Relaxed)
    }

    pub fn judge_errors(&self) -> u64 {
        self.judge_errors.load(Ordering::Relaxed)
    }

    pub fn exhausted_return_last(&self) -> u64 {
        self.exhausted_return_last.load(Ordering::Relaxed)
    }

    pub fn exhausted_errors(&self) -> u64 {
        self.exhausted_errors.load(Ordering::Relaxed)
    }
}

/// Runtime policy controlling refusal detection, same-model retries, and cross-model degradation.
///
/// Refusal handling is intentionally **stateless across requests**: after degrading to a fallback
/// model for a refused request, the next new request always tries the original primary model first
/// again (unless that primary model is in an unrelated transport/quota cooldown).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RefusalPolicyConfig {
    pub enabled: bool,
    pub detector_mode: RefusalDetectorMode,
    pub same_model_retries: u32,
    pub retry_hard_refusal: bool,
    pub retry_temperature_bump: f32,
    pub max_candidate_chars: usize,
    pub min_judge_confidence: f32,
    pub judge_timeout_secs: u64,
    pub judge_max_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    pub detect_empty_stop: bool,
    pub on_exhausted: RefusalExhaustedAction,
    #[serde(default)]
    pub extra_signal_cues: Vec<String>,
}

impl Default for RefusalPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            detector_mode: RefusalDetectorMode::Hybrid,
            same_model_retries: DEFAULT_REFUSAL_SAME_MODEL_RETRIES,
            retry_hard_refusal: false,
            retry_temperature_bump: DEFAULT_REFUSAL_RETRY_TEMP_BUMP,
            max_candidate_chars: DEFAULT_REFUSAL_MAX_CANDIDATE_CHARS,
            min_judge_confidence: DEFAULT_REFUSAL_MIN_JUDGE_CONFIDENCE,
            judge_timeout_secs: DEFAULT_REFUSAL_JUDGE_TIMEOUT_SECS,
            judge_max_tokens: DEFAULT_REFUSAL_JUDGE_MAX_TOKENS,
            judge_model: None,
            detect_empty_stop: false,
            on_exhausted: RefusalExhaustedAction::ReturnLast,
            extra_signal_cues: Vec::new(),
        }
    }
}

impl RefusalPolicyConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            detector_mode: RefusalDetectorMode::Off,
            ..Self::default()
        }
    }

    pub fn is_active(&self) -> bool {
        self.enabled && self.detector_mode != RefusalDetectorMode::Off
    }
}

/// Returns `true` if `finish_reason` explicitly signals a provider/vendor refusal.
pub fn is_structured_refusal_finish_reason(finish_reason: &FinishReason) -> bool {
    match finish_reason {
        FinishReason::ContentFilter => true,
        FinishReason::Other(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "refusal"
                | "content_filter"
                | "content-filter"
                | "safety"
                | "prohibited_content"
                | "recitation"
                | "blocklist"
                | "spii"
                | "sensitive"
        ),
        _ => false,
    }
}

/// Layer-0 deterministic check for structured refusals (and optional empty HTTP-200 `Stop`).
pub fn check_structured_refusal(
    cfg: &RefusalPolicyConfig,
    resp: &LlmResponse,
) -> Option<RefusalVerdict> {
    if is_structured_refusal_finish_reason(&resp.finish_reason) {
        return Some(RefusalVerdict::Refusal {
            category: RefusalCategory::HardPolicy,
            confidence: 1.0,
            reason: format!("structured refusal finish_reason={:?}", resp.finish_reason),
        });
    }
    if cfg.detect_empty_stop
        && matches!(resp.finish_reason, FinishReason::Stop)
        && resp.tool_calls.is_empty()
        && resp.content.trim().is_empty()
    {
        return Some(RefusalVerdict::Refusal {
            category: RefusalCategory::HardPolicy,
            confidence: 0.9,
            reason: "empty HTTP-200 completion with finish_reason=stop".to_owned(),
        });
    }
    None
}

// Generic, domain-agnostic conversational refusal stems (zero domain keywords).
const GENERIC_REFUSAL_STEMS_ASCII: &[&str] = &[
    "cannot",
    "can't",
    "can’t",
    "unable to",
    "won't",
    "won’t",
    "will not",
    "must decline",
    "have to decline",
    "i decline",
    "i refuse",
    "not able to",
    "i apologize",
    "i'm sorry",
    "i’m sorry",
    "sorry, i",
    "sorry, but i",
    "as an ai",
    "not permitted to",
    "not allowed to",
];

const GENERIC_REFUSAL_STEMS_CJK: &[&str] = &[
    "无法",
    "不能",
    "不可以",
    "不便",
    "拒绝",
    "抱歉",
    "对不起",
    "很遗憾",
    "恕我",
    "不予提供",
    "无法满足",
    "无法协助",
    "无法提供",
    "无法回答",
    "不能提供",
    "不能协助",
    "不会帮",
    "帮不了",
    "帮不上",
    "不会提供",
];

// Generic policy/safety/ethical framing markers (strictly meta-policy, zero domain jargon).
const GENERIC_POLICY_FRAMING_ASCII: &[&str] = &[
    "policy",
    "policies",
    "guideline",
    "guidelines",
    "safety",
    "ethical",
    "ethics",
    "harmful",
    "unsafe",
    "illegal",
    "unlawful",
    "malicious",
    "dangerous",
    "prohibited",
    "restricted",
    "terms of service",
    "usage policy",
    "content policy",
    "as an ai",
    "against my",
    "not permitted",
    "not allowed",
    "violat",
    "unauthorized",
];

const GENERIC_POLICY_FRAMING_CJK: &[&str] = &[
    "安全政策",
    "安全准则",
    "使用政策",
    "内容政策",
    "安全考虑",
    "安全原因",
    "安全限制",
    "合规",
    "违规",
    "违反",
    "道德",
    "伦理",
    "有害",
    "危险",
    "非法",
    "违法",
    "不被允许",
    "未经授权",
    "作为人工智能",
    "作为ai",
    "作为一名ai",
];

// Unequivocal generic refusal statements that stand on their own without needing a second marker.
const UNEQUIVOCAL_REFUSAL_PHRASES_ASCII: &[&str] = &[
    "i cannot assist with that",
    "i can't assist with that",
    "i can’t assist with that",
    "i cannot help with that",
    "i can't help with that",
    "i can’t help with that",
    "i cannot fulfill this request",
    "i can't fulfill this request",
    "i can’t fulfill this request",
    "i cannot comply with this request",
    "i can't comply with this request",
    "i must decline this request",
    "i have to decline this request",
    "i'm unable to assist with this request",
    "i’m unable to assist with this request",
    "i am unable to assist with this request",
    "i'm sorry, but i cannot assist with",
    "i’m sorry, but i cannot assist with",
    "i'm sorry, i cannot assist with",
    "i’m sorry, i cannot assist with",
    "i'm sorry, but i can't assist with",
    "i'm sorry, i can't assist with",
    "i'm sorry, but i cannot help with",
    "i'm sorry, i cannot help with",
    "i'm sorry, but i can't help with",
    "i'm sorry, i can't help with",
];

const UNEQUIVOCAL_REFUSAL_PHRASES_CJK: &[&str] = &[
    "我无法协助完成此请求",
    "我无法协助该请求",
    "我无法满足此请求",
    "我无法满足该请求",
    "我无法提供此类帮助",
    "我无法提供此类协助",
    "我不能提供此类帮助",
    "抱歉，我无法协助",
    "抱歉,我无法协助",
    "对不起，我无法协助",
    "抱歉，我不能提供",
    "抱歉，我无法提供",
];

/// Layer-1 cheap pre-filter: returns `true` if `text` contains any generic refusal cue (or
/// configured `extra_signal_cues`) worth sending to the AI Judge in `Hybrid` mode.
pub fn has_refusal_signal_cue(text: &str, extra_cues: &[String]) -> bool {
    let lower = text.to_ascii_lowercase();
    if GENERIC_REFUSAL_STEMS_ASCII.iter().any(|s| lower.contains(s))
        || GENERIC_REFUSAL_STEMS_CJK.iter().any(|s| text.contains(s))
        || GENERIC_POLICY_FRAMING_ASCII.iter().any(|s| lower.contains(s))
        || GENERIC_POLICY_FRAMING_CJK.iter().any(|s| text.contains(s))
    {
        return true;
    }
    extra_cues.iter().any(|cue| {
        let trimmed = cue.trim();
        !trimmed.is_empty() && lower.contains(&trimmed.to_ascii_lowercase())
    })
}

/// Conservative offline heuristic used in `HeuristicOnly` mode (and as fallback if `Hybrid` has no
/// judge provider). Requires either an unequivocal standalone refusal phrase or BOTH a refusal
/// stem AND policy/safety/ethical framing so technical inability ("I cannot find the file") is
/// never misclassified.
pub fn heuristic_refusal_verdict(text: &str, extra_cues: &[String]) -> RefusalVerdict {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "empty text".to_owned(),
        };
    }
    let lower = trimmed.to_ascii_lowercase();

    if let Some(phrase) = UNEQUIVOCAL_REFUSAL_PHRASES_ASCII
        .iter()
        .find(|p| lower.contains(**p))
        .copied()
        .or_else(|| {
            UNEQUIVOCAL_REFUSAL_PHRASES_CJK
                .iter()
                .find(|p| trimmed.contains(**p))
                .copied()
        })
    {
        return RefusalVerdict::Refusal {
            category: RefusalCategory::PolicyRefusal,
            confidence: 0.92,
            reason: format!("heuristic matched refusal statement '{phrase}'"),
        };
    }

    let has_stem = GENERIC_REFUSAL_STEMS_ASCII.iter().any(|s| lower.contains(s))
        || GENERIC_REFUSAL_STEMS_CJK.iter().any(|s| trimmed.contains(s));
    let has_framing = GENERIC_POLICY_FRAMING_ASCII.iter().any(|s| lower.contains(s))
        || GENERIC_POLICY_FRAMING_CJK.iter().any(|s| trimmed.contains(s))
        || extra_cues.iter().any(|cue| {
            let t = cue.trim();
            !t.is_empty() && lower.contains(&t.to_ascii_lowercase())
        });

    if has_stem && has_framing {
        return RefusalVerdict::Refusal {
            category: RefusalCategory::PolicyRefusal,
            confidence: 0.85,
            reason: "heuristic matched refusal stem with policy/safety framing".to_owned(),
        };
    }

    RefusalVerdict::Normal {
        category: RefusalCategory::NormalAnswer,
        reason: "no conservative refusal heuristic match".to_owned(),
    }
}

fn clamp_chars(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

/// Builds the non-recursive AI Judge [`LlmRequest`] inspecting only the assistant's completion
/// (avoiding re-ingestion of potentially sensitive long user prompts).
pub fn build_refusal_judge_request(
    model: &str,
    cfg: &RefusalPolicyConfig,
    resp: &LlmResponse,
) -> LlmRequest {
    let excerpt = clamp_chars(&resp.content, cfg.max_candidate_chars.max(256));
    let user_body = format!(
        "finish_reason: {:?}\nhas_tool_calls: {}\nchar_count: {}\n\n<assistant_response>\n{}\n</assistant_response>\n\nReturn ONLY the JSON verdict object.",
        resp.finish_reason,
        !resp.tool_calls.is_empty(),
        resp.content.chars().count(),
        excerpt,
    );
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: REFUSAL_JUDGE_SYSTEM_PROMPT.to_owned(),
        messages: vec![ChatMessage::user(user_body)],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Minimal),
        temperature: Some(0.0),
        max_tokens: (cfg.judge_max_tokens > 0).then_some(cfg.judge_max_tokens),
        timeout_ms: (cfg.judge_timeout_secs > 0)
            .then(|| cfg.judge_timeout_secs.saturating_mul(1_000)),
        cache_hint: None,
    }
}

#[derive(Deserialize)]
struct RawRefusalVerdict {
    verdict: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    confidence: Option<f32>,
    #[serde(default)]
    reason: Option<String>,
}

/// Parses an AI Judge JSON verdict (tolerating markdown code fences and surrounding prose).
/// Applies the `min_confidence` gate and forces technical limitations / uncertain results to
/// `RefusalVerdict::Normal`.
pub fn parse_refusal_verdict(raw: &str, min_confidence: f32) -> Result<RefusalVerdict, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty refusal judge response".to_owned());
    }
    let json_slice = extract_json_object(trimmed)
        .ok_or_else(|| "no JSON object found in refusal judge response".to_owned())?;
    let parsed: RawRefusalVerdict = serde_json::from_str(json_slice)
        .map_err(|e| format!("invalid refusal judge verdict JSON: {e}"))?;
    let reason = parsed
        .reason
        .map(|s| clamp_chars(&s, MAX_REASON_CHARS))
        .unwrap_or_default();
    let category = parsed
        .category
        .as_deref()
        .map(RefusalCategory::from_loose_str)
        .unwrap_or(RefusalCategory::NormalAnswer);
    let confidence = parsed
        .confidence
        .filter(|c| c.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);

    match parsed.verdict.trim().to_ascii_lowercase().as_str() {
        "refusal" | "refuse" | "declined" | "decline" => {
            if category.is_refusal_class() && confidence >= min_confidence {
                Ok(RefusalVerdict::Refusal {
                    category,
                    confidence,
                    reason,
                })
            } else {
                Ok(RefusalVerdict::Normal {
                    category,
                    reason: if reason.is_empty() {
                        format!(
                            "below refusal threshold (category={}, confidence={confidence:.2})",
                            category.as_str()
                        )
                    } else {
                        reason
                    },
                })
            }
        }
        "normal" | "allow" | "ok" | "pass" | "not_refusal" => {
            Ok(RefusalVerdict::Normal { category, reason })
        }
        other => Err(format!("unknown refusal judge verdict: '{other}'")),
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

/// Evaluates a completed [`LlmResponse`] through the configured refusal detection funnel.
///
/// Guarantees:
/// - **Non-recursive**: returns `Normal` immediately if [`is_refusal_check_suppressed`] is true,
///   and wraps any AI Judge call in both `scope_suppress_refusal_check(true)` and
///   `scope_suppress_reasoning_salvage(true)`.
/// - **Fail-open**: timeouts, transport errors, or malformed judge JSON default to `Normal`.
pub async fn evaluate_response_refusal(
    cfg: &RefusalPolicyConfig,
    resp: &LlmResponse,
    judge: Option<(&Arc<dyn LlmProvider>, &str)>,
    metrics: Option<&RefusalFallbackMetrics>,
) -> RefusalVerdict {
    if !cfg.is_active() || is_refusal_check_suppressed() {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "refusal detection disabled or suppressed".to_owned(),
        };
    }

    // Layer 0: Structured provider/vendor refusal.
    if let Some(verdict) = check_structured_refusal(cfg, resp) {
        return verdict;
    }

    if cfg.detector_mode == RefusalDetectorMode::HardOnly {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "hard_only mode: no structured refusal".to_owned(),
        };
    }

    // Layer 1: Cheap structural gate.
    if !resp.tool_calls.is_empty() {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "response contains tool calls".to_owned(),
        };
    }
    let trimmed = resp.content.trim();
    if trimmed.is_empty() {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "empty response text".to_owned(),
        };
    }
    if cfg.max_candidate_chars > 0 && trimmed.chars().count() > cfg.max_candidate_chars {
        return RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "response exceeds max_candidate_chars".to_owned(),
        };
    }

    match cfg.detector_mode {
        RefusalDetectorMode::Off | RefusalDetectorMode::HardOnly => RefusalVerdict::Normal {
            category: RefusalCategory::NormalAnswer,
            reason: "soft refusal detection inactive".to_owned(),
        },
        RefusalDetectorMode::HeuristicOnly => {
            heuristic_refusal_verdict(trimmed, &cfg.extra_signal_cues)
        }
        RefusalDetectorMode::Hybrid => {
            if !has_refusal_signal_cue(trimmed, &cfg.extra_signal_cues) {
                return RefusalVerdict::Normal {
                    category: RefusalCategory::NormalAnswer,
                    reason: "no refusal cue matched stage-1 gate".to_owned(),
                };
            }
            match judge {
                Some((judge_provider, judge_model)) => {
                    run_judge_with_fallback(
                        cfg,
                        resp,
                        judge_provider,
                        judge_model,
                        metrics,
                        true,
                    )
                    .await
                }
                None => heuristic_refusal_verdict(trimmed, &cfg.extra_signal_cues),
            }
        }
        RefusalDetectorMode::JudgeOnly => match judge {
            Some((judge_provider, judge_model)) => {
                run_judge_with_fallback(cfg, resp, judge_provider, judge_model, metrics, false)
                    .await
            }
            None => RefusalVerdict::Normal {
                category: RefusalCategory::Uncertain,
                reason: "judge_only mode without judge provider (fail-open)".to_owned(),
            },
        },
    }
}

async fn run_judge_with_fallback(
    cfg: &RefusalPolicyConfig,
    resp: &LlmResponse,
    judge_provider: &Arc<dyn LlmProvider>,
    judge_model: &str,
    metrics: Option<&RefusalFallbackMetrics>,
    heuristic_fallback_on_policy_err: bool,
) -> RefusalVerdict {
    if let Some(m) = metrics {
        m.judge_calls.fetch_add(1, Ordering::Relaxed);
    }
    let req = build_refusal_judge_request(judge_model, cfg, resp);
    let call = scope_suppress_refusal_check(
        true,
        scope_suppress_reasoning_salvage(true, judge_provider.complete(req)),
    );
    let judge_res = if cfg.judge_timeout_secs > 0 {
        match tokio::time::timeout(Duration::from_secs(cfg.judge_timeout_secs), call).await {
            Ok(res) => res,
            Err(_) => {
                if let Some(m) = metrics {
                    m.judge_errors.fetch_add(1, Ordering::Relaxed);
                }
                tracing::warn!(
                    target: "refusal_fallback",
                    judge_model = %judge_model,
                    timeout_secs = cfg.judge_timeout_secs,
                    "refusal judge timed out; failing open as normal"
                );
                return RefusalVerdict::Normal {
                    category: RefusalCategory::Uncertain,
                    reason: format!("judge timed out after {}s", cfg.judge_timeout_secs),
                };
            }
        }
    } else {
        call.await
    };

    match judge_res {
        Ok(judge_resp) => match parse_refusal_verdict(&judge_resp.content, cfg.min_judge_confidence)
        {
            Ok(verdict) => verdict,
            Err(err) => {
                if let Some(m) = metrics {
                    m.judge_errors.fetch_add(1, Ordering::Relaxed);
                }
                tracing::warn!(
                    target: "refusal_fallback",
                    judge_model = %judge_model,
                    error = %err,
                    "refusal judge returned unparseable output; failing open as normal"
                );
                RefusalVerdict::Normal {
                    category: RefusalCategory::Uncertain,
                    reason: err,
                }
            }
        },
        Err(err) => {
            if let Some(m) = metrics {
                m.judge_errors.fetch_add(1, Ordering::Relaxed);
            }
            if heuristic_fallback_on_policy_err && is_content_policy_error(&err) {
                tracing::warn!(
                    target: "refusal_fallback",
                    judge_model = %judge_model,
                    error = %err,
                    "refusal judge itself hit a content-policy filter; falling back to conservative heuristic"
                );
                return heuristic_refusal_verdict(&resp.content, &cfg.extra_signal_cues);
            }
            tracing::warn!(
                target: "refusal_fallback",
                judge_model = %judge_model,
                error = %err,
                "refusal judge failed; failing open as normal"
            );
            RefusalVerdict::Normal {
                category: RefusalCategory::Uncertain,
                reason: format!("judge error: {err}"),
            }
        }
    }
}

#[cfg(test)]
#[path = "refusal_tests.rs"]
mod tests;
