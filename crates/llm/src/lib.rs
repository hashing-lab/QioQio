//! Thin LLM provider adapter layer (`genai`), adaptive output-ceiling manager, KV-cache
//! prefix guard, Reasoning Sandwich helper, failover cooldown pool, and offline
//! `MockLlmProvider`.

mod error;
mod genai_adapter;

pub mod failover;
pub mod mock;
pub mod output_ceiling;
pub mod policy_filter;
pub mod prefix_guard;
pub mod reasoning;
pub mod reasoning_guard;
pub mod reasoning_repetition;

pub use qioqio_core::LlmProvider;

pub use failover::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, RateLimitTracker,
    is_content_policy_error, is_output_ceiling_error, is_rate_limit_error,
    is_tier_rejection_error, is_transient_error,
};
pub use error::{POLICY_ERROR_TAG, TIER_REJECTION_TAG_PREFIX};
pub use genai_adapter::{
    AnthropicEffortRelayMode, EndpointOverride, GenaiLlmProvider, GenaiProviderConfig,
    ModelWireOverride,
};
pub use mock::MockLlmProvider;
pub use policy_filter::ContentPolicyFilterProvider;
pub use output_ceiling::{
    CeilingPlan, CeilingSource, DEFAULT_TTL, EndpointClass, EndpointInfo, LEARNED_LIMITS_FILE,
    LearnSource, LearnedEntry, LearnedLimitCache, OUTPUT_CEILING_ERROR_TAG,
    OutputCeiling, OutputCeilingPolicy, Rejection, RejectionAction, TRUNCATED_TOOL_ARG_KEY,
    estimate_input_tokens, normalize_manual_max_tokens,
};
pub use prefix_guard::{PrefixStabilityGuard, PrefixValidator};
pub use reasoning::{
    ExecutionPhase, ReasoningSandwich, ReasoningSandwichConfig, ReasoningSandwichProvider,
};
pub use reasoning_guard::{
    DEFAULT_FOCUS_MAX_REASONING_CHARS, DEFAULT_FOCUS_MAX_REASONING_SECS,
    DEFAULT_PROBE_MAX_REASONING_CHARS, DEFAULT_PROBE_MAX_REASONING_SECS,
    DEFAULT_REASONING_PROHIBITION, DEFAULT_SALVAGE_HEAD_CHARS, DEFAULT_SALVAGE_TAIL_CHARS,
    DEFAULT_WRAPUP_MAX_REASONING_CHARS, DEFAULT_WRAPUP_MAX_REASONING_SECS,
    ReasoningGuardModelOverride, ReasoningGuardTier, ReasoningPhaseGuardConfig,
    ReasoningPhaseGuardMetrics, ReasoningPhaseGuardProvider, ReasoningPhaseLimits,
    ReasoningSalvageHook, SalvageTrigger, StreamOutputPhase, classify_request_tier,
    effective_reasoning_prohibitions, scope_reasoning_salvage_hook,
};
pub use reasoning_repetition::{
    DEFAULT_REPETITION_MAX_UNIQUE_RATIO_PCT, DEFAULT_REPETITION_MIN_NUMERIC_SEGMENTS,
    DEFAULT_REPETITION_MIN_SINGLE_REPEATS, DEFAULT_REPETITION_WARMUP_CHARS,
    DEFAULT_REPETITION_WINDOW_SEGMENTS, RepetitionDetectorConfig,
};
