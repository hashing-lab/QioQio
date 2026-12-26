//! Thin LLM provider adapter layer (`genai`), adaptive output-ceiling manager, KV-cache
//! prefix guard, Reasoning Sandwich helper, failover cooldown pool, and offline
//! `MockLlmProvider`.

mod error;
mod genai_adapter;
mod reasoning_guard_obs;

pub mod failover;
pub mod mock;
pub mod output_ceiling;
pub mod policy_filter;
pub mod prefix_guard;
pub mod reasoning;
pub mod reasoning_guard;
pub mod reasoning_repetition;
pub mod reasoning_spin;
pub mod reasoning_supervisor;

pub use qioqio_core::LlmProvider;

pub use failover::{
    DEFAULT_KEY_COOLDOWN_TTL, FailoverConfig, FailoverProviderPool, FailoverTarget,
    KeyCooldownEntry, KeyCooldownStore, MAX_KEY_COOLDOWN_TTL, RateLimitTracker,
    is_content_policy_error, is_hard_auth_or_quota_tier_error, is_output_ceiling_error,
    is_rate_limit_error, is_tier_rejection_error, is_transient_error, key_cooldown_fingerprint,
};
pub use error::{
    POLICY_ERROR_TAG, RETRY_AFTER_MS_TAG_PREFIX, TIER_REJECTION_TAG_PREFIX, classify_http_error,
    parse_retry_after_hint,
};
pub use genai_adapter::{
    AnthropicEffortRelayMode, EffectiveWireSettings, EndpointOverride, GenaiLlmProvider,
    GenaiProviderConfig, MinEffortFloorScope, ModelWireOverride, RoleBudgetTokens,
    scope_thinking_budget_tokens,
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
    DEFAULT_WRAPUP_MAX_REASONING_CHARS, DEFAULT_WRAPUP_MAX_REASONING_SECS, ReasoningCallHook,
    ReasoningEndedBy, ReasoningGuardModelOverride, ReasoningGuardTier, ReasoningObservation,
    ReasoningPhaseGuardConfig, ReasoningPhaseGuardMetrics, ReasoningPhaseGuardProvider,
    ReasoningPhaseLimits, ReasoningSalvageHook, SalvageTrigger, SpinObservation,
    StreamOutputPhase, classify_request_tier, current_reasoning_guard_tier,
    current_reasoning_phase_limits, effective_reasoning_prohibitions,
    is_reasoning_salvage_suppressed, scope_reasoning_call_hook, scope_reasoning_guard_tier,
    scope_reasoning_phase_limits, scope_reasoning_salvage_hook, scope_suppress_reasoning_salvage,
};
pub use reasoning_repetition::{
    DEFAULT_REPETITION_MAX_UNIQUE_RATIO_PCT, DEFAULT_REPETITION_MIN_NUMERIC_SEGMENTS,
    DEFAULT_REPETITION_MIN_SINGLE_REPEATS, DEFAULT_REPETITION_WARMUP_CHARS,
    DEFAULT_REPETITION_WINDOW_SEGMENTS, RepetitionDetectorConfig,
};
pub use reasoning_spin::{
    DEFAULT_SPIN_CAP_SHRINK_FACTOR, DEFAULT_SPIN_CONSECUTIVE_WINDOWS,
    DEFAULT_SPIN_CONTEXT_ECHO_MAX, DEFAULT_SPIN_CONTEXT_TAIL_BYTES, DEFAULT_SPIN_MIN_CAP_CHARS,
    DEFAULT_SPIN_NOVELTY_RATIO_MIN, DEFAULT_SPIN_SYMBOLIC_DENSITY_MIN, DEFAULT_SPIN_WARMUP_CHARS,
    DEFAULT_SPIN_WINDOW_CHARS, ReasoningSpinDetector, SpinDetectorConfig, SpinDetectorMode,
    SpinDetectorOverride, SpinSignalKind,
};
pub use reasoning_supervisor::{
    DEFAULT_SUPERVISOR_EARLY_SPIN_CHECK_CHARS, DEFAULT_SUPERVISOR_FOCUS_CHECK_CHARS,
    DEFAULT_SUPERVISOR_MAX_CHECKS, DEFAULT_SUPERVISOR_MAX_TOKENS,
    DEFAULT_SUPERVISOR_PROBE_CHECK_CHARS, DEFAULT_SUPERVISOR_RECHECK_INTERVAL_CHARS,
    DEFAULT_SUPERVISOR_SNAPSHOT_HEAD_CHARS, DEFAULT_SUPERVISOR_SNAPSHOT_TAIL_CHARS,
    DEFAULT_SUPERVISOR_SYNTHESIZER_CHECK_CHARS, DEFAULT_SUPERVISOR_TIMEOUT_SECS,
    DEFAULT_SUPERVISOR_WRAPUP_CHECK_CHARS, ReasoningSupervisorConfig, ReasoningSupervisorOverride,
    SupervisorOutcome, SupervisorPathology, SupervisorSnapshot, SupervisorVerdict,
    build_supervisor_request, evaluate_reasoning_snapshot, parse_supervisor_verdict,
};
