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

pub use qioqio_core::LlmProvider;

pub use failover::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, RateLimitTracker,
    is_content_policy_error, is_output_ceiling_error, is_rate_limit_error,
    is_tier_rejection_error, is_transient_error,
};
pub use error::{POLICY_ERROR_TAG, TIER_REJECTION_TAG_PREFIX};
pub use genai_adapter::{EndpointOverride, GenaiLlmProvider, GenaiProviderConfig};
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
