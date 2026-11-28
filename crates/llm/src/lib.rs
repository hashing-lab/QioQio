//! Thin LLM provider adapter layer (`genai`), KV-cache prefix guard,
//! Reasoning Sandwich helper, failover cooldown pool, and offline `MockLlmProvider`.

mod error;
mod genai_adapter;

pub mod failover;
pub mod mock;
pub mod prefix_guard;
pub mod reasoning;

pub use qioqio_core::LlmProvider;

pub use failover::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, RateLimitTracker, is_rate_limit_error,
    is_transient_error,
};
pub use genai_adapter::{EndpointOverride, GenaiLlmProvider, GenaiProviderConfig};
pub use mock::MockLlmProvider;
pub use prefix_guard::{PrefixStabilityGuard, PrefixValidator};
pub use reasoning::{
    ExecutionPhase, ReasoningSandwich, ReasoningSandwichConfig, ReasoningSandwichProvider,
};
