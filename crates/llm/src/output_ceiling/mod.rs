//! Adaptive output-ceiling manager for the transport layer.
//!
//! Every request leaving [`crate::GenaiLlmProvider`] gets its `max_tokens` from a four-step
//! funnel that needs no model-name table:
//!
//! 1. **P1 · explicit** — a non-zero `LlmRequest::max_tokens` (or the policy's manual
//!    override) is used as is, only clamped by the context headroom.
//! 2. **P2 · learned** — `learned_model_limits.json` already knows this `(endpoint, model)`.
//! 3. **P3 · omit** — first-party endpoints whose protocol allows it send no cap at all, so
//!    the server releases whatever the model supports.
//! 4. **P4 · high start** — Anthropic-style mandatory protocols and third-party gateways ask
//!    for a generous tier (`32_768`, or `64_000` under `high`/`max` reasoning effort).
//!
//! Steps 3 and 4 then self-correct at zero inference cost. A millisecond-fast HTTP `400`
//! naming the real limit is learned and the request re-sent on the same node (never a
//! failover); a `FinishReason::Length` unlocks the next tier; a `context_length_exceeded`
//! `400` teaches the input window so later requests are clamped before they leave. Tool
//! calls cut off by the ceiling are never executed: the agent loop gets a deterministic hint
//! to split the work instead.

mod endpoint;
mod hint;
mod learned_cache;
mod math;
mod rejection;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use qioqio_core::{FinishReason, LlmRequest, LlmResponse};
use serde::Serialize;

pub use endpoint::{EndpointClass, EndpointInfo};
pub use learned_cache::{LEARNED_LIMITS_FILE, LearnSource, LearnedEntry, LearnedLimitCache};
pub use math::{
    DEFAULT_MAX_PROBE_RETRIES, DEFAULT_TTL, HEADROOM_RESERVE_TOKENS, MIN_HEADROOM_TOKENS,
    OUTPUT_CEILING_ERROR_TAG, PROBE_FLOOR_TOKENS, REASONING_OUTPUT_RESERVE_TOKENS,
    TIER_DEFAULT_TOKENS, TIER_MAX_PROBE_TOKENS, TIER_REASONING_TOKENS, clamp_to_headroom,
    estimate_input_tokens, headroom_tokens, next_probe_value, next_raise_tier,
    probe_start_tier,
};
pub use hint::{TRUNCATED_TOOL_ARG_KEY, truncated_hint};
pub use rejection::{Rejection, TruncatedCall, classify_rejection, declared_output_bound};
pub(crate) use rejection::{REJECTION_STATUSES, truncated_tool_calls, usage_from_body};

use hint::{hint_response, replace_truncated_calls};
use math::legacy_fixed_output;

/// Knobs of the ceiling manager. Values learned at runtime live in the shared cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputCeilingPolicy {
    /// `Some(n)` pins the cap for every request (P1); `None` = adaptive mode.
    pub manual_max_tokens: Option<u32>,
    /// Total input window for the headroom clamp; `None` until configured or learned.
    pub context_window: Option<u64>,
    /// Extended-thinking budget the requested cap stays `16_384` above.
    pub thinking_budget_tokens: Option<u32>,
    /// Extra hosts (besides first-party APIs) allowed to omit the output cap.
    pub trusted_omittable_hosts: Vec<String>,
    /// User cache directory for `learned_model_limits.json`; `None` = in-memory only.
    pub cache_dir: Option<PathBuf>,
    /// Lifetime of learned records.
    pub ttl: Duration,
    /// Downward probes allowed per request.
    pub max_probe_retries: u8,
}

impl Default for OutputCeilingPolicy {
    fn default() -> Self {
        Self {
            manual_max_tokens: None,
            context_window: None,
            thinking_budget_tokens: None,
            trusted_omittable_hosts: Vec::new(),
            cache_dir: None,
            ttl: DEFAULT_TTL,
            max_probe_retries: DEFAULT_MAX_PROBE_RETRIES,
        }
    }
}

/// `0` is the "auto" spelling used by settings and profiles.
pub fn normalize_manual_max_tokens(value: Option<u32>) -> Option<u32> {
    value.filter(|n| *n > 0)
}

/// Which funnel step produced the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CeilingSource {
    Explicit,
    Learned,
    Omitted,
    Tier,
    Legacy,
}

/// The cap decision for one outgoing request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CeilingPlan {
    pub model: String,
    pub endpoint: EndpointInfo,
    pub class: EndpointClass,
    pub source: CeilingSource,
    /// Cache key `"{endpoint_hash}:{model}"`.
    pub key: String,
    /// Cap to put on the wire; `None` omits the field.
    pub max_tokens: Option<u32>,
    /// Cap before the headroom clamp.
    pub desired: Option<u32>,
    pub clamped: bool,
    /// Highest value the server is known to accept; never probed above it.
    pub hard_cap: Option<u32>,
    /// Cap P4 would start from for this request.
    pub probe_start: u32,
    pub context_window: Option<u64>,
    pub estimated_input_tokens: u64,
}

impl CeilingPlan {
    fn with_cap(&self, max_tokens: u32, source: CeilingSource, hard_cap: Option<u32>) -> Self {
        Self {
            max_tokens: Some(max_tokens),
            desired: Some(max_tokens),
            clamped: false,
            source,
            hard_cap,
            ..self.clone()
        }
    }

    fn with_headroom(&self, max_tokens: u32, window: u64, est_input: u64) -> Self {
        Self {
            max_tokens: Some(max_tokens),
            clamped: true,
            context_window: Some(window),
            estimated_input_tokens: est_input,
            ..self.clone()
        }
    }
}

/// Transport-neutral facts about a failed model call, gathered before error mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectionFacts {
    pub http_status: Option<u16>,
    /// Full error text including the response body.
    pub text: String,
    /// Tool calls the response body shows were cut off by the output ceiling.
    pub truncated_tool_calls: Option<Vec<TruncatedCall>>,
    /// `(input, output)` token counts reported alongside a truncated body.
    pub usage: (u64, u64),
    /// Estimated input size of the request, for the headroom math when the server names
    /// a context window but not the input it measured. `None` = not estimated.
    pub estimated_input_tokens: Option<u64>,
}

/// Probes still allowed for the request in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeBudget {
    probes_left: u8,
    context_retry_used: bool,
}

impl ProbeBudget {
    pub fn new(max_probe_retries: u8) -> Self {
        Self {
            probes_left: max_probe_retries,
            context_retry_used: false,
        }
    }

    fn take_probe(&mut self) -> bool {
        if self.probes_left == 0 {
            return false;
        }
        self.probes_left -= 1;
        true
    }

    fn take_context_retry(&mut self) -> bool {
        if self.context_retry_used {
            return false;
        }
        self.context_retry_used = true;
        true
    }
}

/// What the transport should do after the server rejected an attempt.
#[derive(Debug, PartialEq)]
pub enum RejectionAction {
    /// Not ceiling-related (or nothing left to try): surface the mapped error.
    PassThrough,
    /// Re-send on this same node with the revised plan.
    Retry(CeilingPlan),
    /// The server rejects even the floor cap; raise a tagged, non-failover error.
    Exhausted,
    /// The response was cut mid tool-call; deliver this hint response instead.
    TruncatedToolCalls(LlmResponse),
}

/// Shared, clone-cheap handle over a policy and the learned cache.
#[derive(Clone)]
pub struct OutputCeiling {
    policy: Arc<RwLock<OutputCeilingPolicy>>,
    cache: Arc<Mutex<LearnedLimitCache>>,
}

static GLOBAL: OnceLock<OutputCeiling> = OnceLock::new();

impl std::fmt::Debug for OutputCeiling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputCeiling")
            .field("policy", &self.policy())
            .field("cache_path", &self.learned_cache().path().map(Path::to_path_buf))
            .finish()
    }
}

impl Default for OutputCeiling {
    /// The process-wide handle: adaptive policy over the shared learned cache.
    fn default() -> Self {
        Self::global().clone()
    }
}

impl PartialEq for OutputCeiling {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.policy, &other.policy)
    }
}

impl Eq for OutputCeiling {}

impl OutputCeiling {
    /// Process-wide default: adaptive policy over a learned cache shared by every provider.
    pub fn global() -> &'static OutputCeiling {
        GLOBAL.get_or_init(|| Self {
            policy: Arc::new(RwLock::new(OutputCeilingPolicy::default())),
            cache: Arc::new(Mutex::new(LearnedLimitCache::in_memory(DEFAULT_TTL))),
        })
    }

    /// Mirrors the process-wide learned cache to `dir/learned_model_limits.json` so it
    /// survives restarts. The first directory wins; returns whether this call set it.
    pub fn persist_global_cache_in(dir: &Path) -> bool {
        let mut cache = Self::global().learned_cache();
        cache.enable_persistence(dir)
    }

    /// Handle with its own policy over the process-wide learned cache. A `cache_dir` also
    /// turns on persistence for that shared cache.
    pub fn with_policy(policy: OutputCeilingPolicy) -> Self {
        if let Some(dir) = &policy.cache_dir {
            Self::persist_global_cache_in(dir);
        }
        Self {
            policy: Arc::new(RwLock::new(policy)),
            cache: Arc::clone(&Self::global().cache),
        }
    }

    /// Handle whose cache is private to it (embedded use, tests).
    pub fn isolated(policy: OutputCeilingPolicy, cache: LearnedLimitCache) -> Self {
        Self {
            policy: Arc::new(RwLock::new(policy)),
            cache: Arc::new(Mutex::new(cache)),
        }
    }

    pub fn policy(&self) -> OutputCeilingPolicy {
        self.policy
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Hot-swaps the policy in place; every provider holding this handle sees it on its
    /// next request, with no rebuild and no KV-cache prefix reset.
    pub fn update_policy(&self, edit: impl FnOnce(&mut OutputCeilingPolicy)) {
        edit(&mut self
            .policy
            .write()
            .unwrap_or_else(PoisonError::into_inner));
    }

    /// Live override of the manual cap (`None` / `0` = back to adaptive mode).
    pub fn set_manual_max_tokens(&self, value: Option<u32>) {
        let normalized = normalize_manual_max_tokens(value);
        self.update_policy(|p| p.manual_max_tokens = normalized);
    }

    fn learned_cache(&self) -> std::sync::MutexGuard<'_, LearnedLimitCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs the P1-P4 funnel for `req` against `endpoint`.
    pub fn plan(&self, req: &LlmRequest, endpoint: &EndpointInfo) -> CeilingPlan {
        let policy = self.policy();
        let learned = self.learned_cache().get(&endpoint.cache_key(&req.model));
        let context_window = policy
            .context_window
            .or_else(|| learned.as_ref().and_then(|e| e.context_window));
        let explicit = normalize_manual_max_tokens(req.max_tokens)
            .or(normalize_manual_max_tokens(policy.manual_max_tokens));
        let class = endpoint.classify(&policy.trusted_omittable_hosts);
        let probe_start = probe_start_tier(req.reasoning_effort, policy.thinking_budget_tokens);

        let (desired, source, hard_cap) = match (explicit, learned) {
            (Some(n), _) => (Some(n), CeilingSource::Explicit, None),
            (None, Some(entry)) => (
                Some(entry.max_output_tokens),
                CeilingSource::Learned,
                entry.hard_cap,
            ),
            (None, None) => match class {
                EndpointClass::Omittable => (None, CeilingSource::Omitted, None),
                EndpointClass::MustSend => match legacy_fixed_output(&req.model) {
                    Some(cap) => (Some(cap), CeilingSource::Legacy, Some(cap)),
                    None => (Some(probe_start), CeilingSource::Tier, None),
                },
            },
        };
        // The estimate walks the whole request, so it is only paid for when a window is
        // known and the clamp can actually apply.
        let estimated_input_tokens = match context_window {
            Some(_) => estimate_input_tokens(req),
            None => 0,
        };
        let (max_tokens, clamped) = desired.map_or((None, false), |d| {
            let (clamped_value, did_clamp) =
                clamp_to_headroom(d, context_window, estimated_input_tokens);
            (Some(clamped_value), did_clamp)
        });

        CeilingPlan {
            key: endpoint.cache_key(&req.model),
            model: req.model.clone(),
            endpoint: endpoint.clone(),
            class,
            source,
            max_tokens,
            desired,
            clamped,
            hard_cap,
            probe_start,
            context_window,
            estimated_input_tokens,
        }
    }

    /// Human-readable endpoint hint stored next to a record (never credentials).
    fn endpoint_hint(plan: &CeilingPlan) -> String {
        format!(
            "{}|{}",
            plan.endpoint.adapter_kind,
            plan.endpoint.base_url.as_deref().unwrap_or("<default>")
        )
    }

    fn record(
        &self,
        plan: &CeilingPlan,
        max_output_tokens: u32,
        hard_cap: Option<u32>,
        source: LearnSource,
    ) {
        let mut cache = self.learned_cache();
        let learned_at = cache.now();
        cache.update(&plan.key, |current| {
            Some(LearnedEntry {
                max_output_tokens,
                hard_cap,
                context_window: current
                    .and_then(|e| e.context_window)
                    .or(plan.context_window),
                learned_at,
                source,
                endpoint: Some(Self::endpoint_hint(plan)),
            })
        });
    }

    /// Remembers the input window without touching what is known about the output cap.
    fn record_context_window(&self, plan: &CeilingPlan, window: u64) {
        let mut cache = self.learned_cache();
        let learned_at = cache.now();
        cache.update(&plan.key, |current| {
            Some(LearnedEntry {
                max_output_tokens: current
                    .as_ref()
                    .map_or(plan.probe_start, |e| e.max_output_tokens),
                hard_cap: current.as_ref().and_then(|e| e.hard_cap),
                context_window: Some(window),
                learned_at,
                source: LearnSource::ContextLength400,
                endpoint: Some(Self::endpoint_hint(plan)),
            })
        });
    }

    /// Learns from a response that ended on the output ceiling; returns the cap the next
    /// request will use when it was raised.
    fn learn_from_length(&self, plan: &CeilingPlan) -> Option<u32> {
        match plan.source {
            CeilingSource::Explicit => None,
            // The server's implicit default is too small: switch to explicit probing.
            CeilingSource::Omitted => {
                self.record(plan, plan.probe_start, None, LearnSource::LengthPromoted);
                Some(plan.probe_start)
            }
            CeilingSource::Legacy => None,
            CeilingSource::Learned | CeilingSource::Tier => {
                if plan.clamped {
                    // The window, not the model, cut the response: nothing to unlock.
                    return None;
                }
                let current = plan.desired?;
                let next = next_raise_tier(current, plan.hard_cap)?;
                self.record(plan, next, plan.hard_cap, LearnSource::LengthRaise);
                Some(next)
            }
        }
    }

    /// Clears a cached `context_window` when a live server response succeeds with more
    /// input (or input + output) tokens than the cached limit (e.g. after a local server is
    /// restarted with a larger context window).
    fn invalidate_stale_context_window(&self, plan: &CeilingPlan, resp: &LlmResponse) {
        let observed_total = resp
            .usage
            .input_tokens
            .saturating_add(resp.usage.output_tokens);
        if observed_total == 0 {
            return;
        }
        let mut cache = self.learned_cache();
        let Some(cached_window) = cache.get(&plan.key).and_then(|e| e.context_window) else {
            return;
        };
        if resp.usage.input_tokens > cached_window || observed_total > cached_window {
            let learned_at = cache.now();
            tracing::info!(
                model = %plan.model,
                cached_window,
                observed_input = resp.usage.input_tokens,
                observed_output = resp.usage.output_tokens,
                "clearing stale learned context_window exceeded by live response"
            );
            cache.update(&plan.key, |existing| {
                let mut entry = existing?;
                entry.context_window = None;
                entry.learned_at = learned_at;
                Some(entry)
            });
        }
    }

    /// Applies everything learned from a completed response in place.
    pub fn observe_response(&self, plan: &CeilingPlan, resp: &mut LlmResponse) {
        self.invalidate_stale_context_window(plan, resp);
        if resp.finish_reason != FinishReason::Length {
            return;
        }
        let raised_to = self.learn_from_length(plan);
        if !resp.tool_calls.is_empty() {
            replace_truncated_calls(plan, resp, raised_to);
        } else {
            if !resp.content.is_empty() {
                resp.content.push_str("\n\n");
            }
            resp.content.push_str("[Response truncated at the model's output limit. Ask to continue from here.]");
        }
    }

    fn probe_down(
        &self,
        plan: &CeilingPlan,
        declared: Option<u32>,
        budget: &mut ProbeBudget,
    ) -> RejectionAction {
        let Some(rejected) = plan.max_tokens else {
            // The gateway refused the omitted field: start explicitly, at the bound it
            // named if it named one.
            if !budget.take_probe() {
                return RejectionAction::PassThrough;
            }
            let start = declared.unwrap_or(plan.probe_start);
            self.record(plan, start, declared, LearnSource::Http400Halve);
            return RejectionAction::Retry(
                plan.with_cap(start, CeilingSource::Learned, declared),
            );
        };
        let Some(next) = next_probe_value(rejected, declared) else {
            return self.exhausted(plan, rejected);
        };
        if !budget.take_probe() {
            return self.exhausted(plan, rejected);
        }
        let hard_cap = declared.map_or(Some(rejected.saturating_sub(1)), |d| {
            Some(plan.hard_cap.map_or(d, |cap| cap.min(d)))
        });
        let source = if declared.is_some() {
            LearnSource::Http400Declared
        } else {
            LearnSource::Http400Halve
        };
        self.record(plan, next, hard_cap, source);
        tracing::debug!(model = %plan.model, from = rejected, to = next, "output ceiling learned from 400");
        RejectionAction::Retry(plan.with_cap(next, CeilingSource::Learned, hard_cap))
    }

    /// Transient per-request clamp after an HTTP 402 credit-capped `max_tokens` rejection.
    /// Does NOT write into `learned_model_limits.json` because account balance fluctuates
    /// across keys and top-ups; falls back to `PassThrough` (`[tier:402]`) once exhausted.
    fn probe_down_credit(
        &self,
        plan: &CeilingPlan,
        declared: u32,
        budget: &mut ProbeBudget,
    ) -> RejectionAction {
        let Some(rejected) = plan.max_tokens else {
            return RejectionAction::PassThrough;
        };
        if u64::from(declared) < MIN_HEADROOM_TOKENS
            || declared >= rejected
            || !budget.take_probe()
        {
            return RejectionAction::PassThrough;
        }
        tracing::info!(
            model = %plan.model,
            from = rejected,
            to = declared,
            "output ceiling transiently clamped from HTTP 402 credit cap"
        );
        RejectionAction::Retry(plan.with_cap(declared, plan.source, plan.hard_cap))
    }

    /// Remembers the wall and raises the tagged, non-failover error.
    fn exhausted(&self, plan: &CeilingPlan, rejected: u32) -> RejectionAction {
        let wall = rejected.saturating_sub(1);
        self.record(
            plan,
            wall.max(1),
            (wall >= 1).then_some(wall),
            LearnSource::Http400Halve,
        );
        tracing::warn!(
            model = %plan.model,
            endpoint = %plan.endpoint.adapter_kind,
            rejected,
            "output ceiling probe exhausted; set model.max_tokens explicitly"
        );
        RejectionAction::Exhausted
    }

    fn clamp_after_context_error(
        &self,
        plan: &CeilingPlan,
        facts: &RejectionFacts,
        window: Option<u64>,
        input_tokens: Option<u64>,
        budget: &mut ProbeBudget,
    ) -> RejectionAction {
        let Some(window) = window else {
            return RejectionAction::PassThrough;
        };
        self.record_context_window(plan, window);
        let est_input = input_tokens
            .or(facts.estimated_input_tokens)
            .unwrap_or(0);
        let Some(desired) = plan.max_tokens else {
            return RejectionAction::PassThrough;
        };
        let (clamped, did_clamp) = clamp_to_headroom(desired, Some(window), est_input);
        let feasible = est_input > 0 && est_input.saturating_add(HEADROOM_RESERVE_TOKENS) < window;
        if !did_clamp || !feasible || !budget.take_context_retry() {
            return RejectionAction::PassThrough;
        }
        tracing::debug!(model = %plan.model, window, clamped, "context window learned from 400");
        RejectionAction::Retry(plan.with_headroom(clamped, window, est_input))
    }

    /// Decides the next move after a rejected attempt. Facts come from the raw transport
    /// error so the decision never depends on how the error will be mapped.
    pub fn on_rejection(
        &self,
        plan: &CeilingPlan,
        facts: &RejectionFacts,
        budget: &mut ProbeBudget,
    ) -> RejectionAction {
        if let Some(calls) = &facts.truncated_tool_calls {
            let raised_to = self.learn_from_length(plan);
            return RejectionAction::TruncatedToolCalls(hint_response(plan, calls, facts.usage, raised_to));
        }
        let Some(status) = facts.http_status else {
            return RejectionAction::PassThrough;
        };
        match classify_rejection(status, &facts.text, plan.max_tokens) {
            Some(Rejection::OutputLimit { declared }) => self.probe_down(plan, declared, budget),
            Some(Rejection::CreditOutputLimit { declared }) => {
                self.probe_down_credit(plan, declared, budget)
            }
            Some(Rejection::ContextLength {
                window,
                input_tokens,
            }) => self.clamp_after_context_error(plan, facts, window, input_tokens, budget),
            None => RejectionAction::PassThrough,
        }
    }

    /// Error raised once probing is exhausted: tagged so the failover pool never treats
    /// it as a node failure.
    pub fn exhausted_error(&self, plan: &CeilingPlan, facts: &RejectionFacts) -> qioqio_core::CoreError {
        qioqio_core::CoreError::Model(format!(
            "{OUTPUT_CEILING_ERROR_TAG} server rejects every output cap down to \
             {PROBE_FLOOR_TOKENS} for model '{}' (set model.max_tokens explicitly): {}",
            plan.model,
            facts.text.trim()
        ))
    }
}
