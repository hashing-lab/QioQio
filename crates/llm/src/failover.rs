use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

/// One candidate entry in [`FailoverProviderPool`].
#[derive(Clone)]
pub struct FailoverTarget {
    pub provider: Arc<dyn LlmProvider>,
    pub model_override: Option<String>,
}

impl FailoverTarget {
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self {
            provider,
            model_override: None,
        }
    }

    pub fn with_model_override(mut self, model: impl Into<String>) -> Self {
        self.model_override = Some(model.into());
        self
    }
}

/// Configuration for [`FailoverProviderPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailoverConfig {
    pub cooldown: Duration,
    pub fail_over_on_all_model_errors: bool,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        }
    }
}

/// Classifies whether an error represents a transient provider/transport failure eligible
/// for failover and cooldown.
pub fn is_transient_error(err: &CoreError) -> bool {
    match err {
        CoreError::Cancelled
        | CoreError::BudgetExceeded(_)
        | CoreError::SafetyViolation(_)
        | CoreError::HookBlocked { .. }
        | CoreError::InvalidState(_) => false,
        CoreError::Io(_) => true,
        CoreError::Model(msg) => {
            if msg.contains("[permanent:") {
                return false;
            }
            if msg.contains("[transient:") {
                return true;
            }
            let lower = msg.to_ascii_lowercase();
            lower.contains("429")
                || lower.contains("rate limit")
                || lower.contains("too many requests")
                || lower.contains("timeout")
                || lower.contains("timed out")
                || lower.contains("502")
                || lower.contains("503")
                || lower.contains("504")
                || lower.contains("500")
                || lower.contains("connection")
                || lower.contains("temporarily unavailable")
        }
        _ => false,
    }
}

fn is_control_or_non_model_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::BudgetExceeded(_)
            | CoreError::SafetyViolation(_)
            | CoreError::HookBlocked { .. }
            | CoreError::InvalidState(_)
    )
}

/// Classifies whether an error was raised by the output-ceiling probe after exhausting its
/// same-node retries. It is a request-shape problem, never a node failure: the pool must not
/// cool the provider down or degrade to another model because of it.
pub fn is_output_ceiling_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG),
        _ => false,
    }
}

/// Classifies whether an error is a single-tier auth, balance/quota, or model-capability
/// rejection (`[tier:...]`), eligible for failover when tier-rejection failover is enabled.
pub fn is_tier_rejection_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => msg.contains(crate::error::TIER_REJECTION_TAG_PREFIX),
        _ => false,
    }
}

/// Classifies whether an error is a content-policy / sensitive-word / moderation rejection.
/// Like output-ceiling rejections, it is a prompt-payload problem, not a node failure: the
/// pool must not cool the provider down or fail over because of it.
pub fn is_content_policy_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => msg.contains(crate::error::POLICY_ERROR_TAG),
        _ => false,
    }
}

/// Classifies whether an error represents an HTTP 429 / rate-limit failure.
pub fn is_rate_limit_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => {
            if msg.contains("[permanent:") {
                return false;
            }
            if msg.contains("[transient:429]") {
                return true;
            }
            let lower = msg.to_ascii_lowercase();
            lower.contains("429")
                || lower.contains("rate limit")
                || lower.contains("too many requests")
        }
        _ => false,
    }
}

/// Thread-safe 429 / rate-limit telemetry shared between [`FailoverProviderPool`]
/// and downstream orchestrators (e.g. R7 concurrency serialization).
#[derive(Debug, Default)]
pub struct RateLimitTracker {
    consecutive_429: AtomicU32,
    total_429: AtomicU64,
}

impl RateLimitTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a 429 / rate-limit observation, incrementing both consecutive and total counters.
    pub fn observe_429(&self) {
        let mut cur = self.consecutive_429.load(Ordering::SeqCst);
        while let Err(next) = self.consecutive_429.compare_exchange_weak(
            cur,
            cur.saturating_add(1),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            cur = next;
        }
        self.total_429.fetch_add(1, Ordering::SeqCst);
    }

    /// Resets `consecutive_429` to zero (e.g. after a successful response) while preserving
    /// the cumulative `total_429` counter.
    pub fn reset(&self) {
        self.consecutive_429.store(0, Ordering::SeqCst);
    }

    pub fn consecutive_429(&self) -> u32 {
        self.consecutive_429.load(Ordering::SeqCst)
    }

    pub fn total_429(&self) -> u64 {
        self.total_429.load(Ordering::SeqCst)
    }

    /// Returns `true` when `threshold > 0` and `consecutive_429 >= threshold`.
    pub fn is_rate_limited(&self, threshold: u32) -> bool {
        threshold > 0 && self.consecutive_429() >= threshold
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TierHealthState {
    cooldown_until: Option<Instant>,
    consecutive_failures: u32,
}

/// Priority-ordered multi-provider failover pool with per-provider cooldown tracking,
/// configurable consecutive-failure breaker threshold, and automatic half-open recovery.
pub struct FailoverProviderPool {
    pool_id: String,
    targets: Vec<FailoverTarget>,
    config: FailoverConfig,
    breaker_threshold: u32,
    fail_over_on_tier_rejection: bool,
    tier_states: Mutex<Vec<TierHealthState>>,
    rate_limit_tracker: Arc<RateLimitTracker>,
}

impl FailoverProviderPool {
    pub fn new(
        pool_id: impl Into<String>,
        targets: Vec<FailoverTarget>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        if targets.is_empty() {
            return Err(CoreError::InvalidState(
                "FailoverProviderPool requires at least one target".to_owned(),
            ));
        }
        let len = targets.len();
        Ok(Self {
            pool_id: pool_id.into(),
            targets,
            config,
            breaker_threshold: 1,
            fail_over_on_tier_rejection: false,
            tier_states: Mutex::new(vec![TierHealthState::default(); len]),
            rate_limit_tracker: Arc::new(RateLimitTracker::new()),
        })
    }

    pub fn from_providers(
        pool_id: impl Into<String>,
        providers: Vec<Arc<dyn LlmProvider>>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        let targets = providers.into_iter().map(FailoverTarget::new).collect();
        Self::new(pool_id, targets, config)
    }

    /// Sets how many consecutive eligible failures trip a tier's cooldown circuit breaker.
    /// Defaults to `1`. Values `< 1` are clamped to `1`.
    pub fn with_breaker_threshold(mut self, threshold: u32) -> Self {
        self.breaker_threshold = threshold.max(1);
        self
    }

    /// Enables failover on single-tier auth/quota/compatibility rejections (`[tier:...]`,
    /// e.g. HTTP 401/402/403 or thinking-parameter 400).
    pub fn with_fail_over_on_tier_rejection(mut self, enabled: bool) -> Self {
        self.fail_over_on_tier_rejection = enabled;
        self
    }

    /// Attaches an externally shared [`RateLimitTracker`] to this failover pool.
    pub fn with_rate_limit_tracker(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limit_tracker = tracker;
        self
    }

    /// Returns a handle to the [`RateLimitTracker`] updated by this pool.
    pub fn rate_limit_tracker(&self) -> Arc<RateLimitTracker> {
        Arc::clone(&self.rate_limit_tracker)
    }

    pub fn config(&self) -> FailoverConfig {
        self.config
    }

    pub fn breaker_threshold(&self) -> u32 {
        self.breaker_threshold
    }

    pub fn targets(&self) -> &[FailoverTarget] {
        &self.targets
    }

    pub fn is_in_cooldown(&self, index: usize) -> bool {
        let now = Instant::now();
        self.tier_states
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).and_then(|s| s.cooldown_until))
            .is_some_and(|until| now < until)
    }

    pub fn consecutive_failures(&self, index: usize) -> u32 {
        self.tier_states
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).map(|s| s.consecutive_failures))
            .unwrap_or(0)
    }

    fn candidate_indices(&self) -> CoreResult<Vec<usize>> {
        let now = Instant::now();
        let mut guard = self.tier_states.lock().map_err(|_| {
            CoreError::InvalidState("failover tier_states mutex poisoned".to_owned())
        })?;
        let mut candidates = Vec::with_capacity(self.targets.len());
        for (idx, slot) in guard.iter_mut().enumerate() {
            match slot.cooldown_until {
                Some(until) if now < until => {}
                Some(_) => {
                    slot.cooldown_until = None;
                    // Half-open probe: one failure re-opens cooldown; success resets to 0.
                    slot.consecutive_failures = self.breaker_threshold.saturating_sub(1);
                    candidates.push(idx);
                }
                None => candidates.push(idx),
            }
        }
        Ok(candidates)
    }

    fn record_success(&self, idx: usize) {
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            slot.consecutive_failures = 0;
            slot.cooldown_until = None;
        }
    }

    fn record_failure(&self, idx: usize) {
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
            if slot.consecutive_failures >= self.breaker_threshold
                && !self.config.cooldown.is_zero()
            {
                slot.cooldown_until = Some(Instant::now() + self.config.cooldown);
            }
        }
    }

    fn should_failover(&self, err: &CoreError) -> bool {
        if is_control_or_non_model_error(err)
            || is_output_ceiling_error(err)
            || is_content_policy_error(err)
        {
            return false;
        }
        if is_transient_error(err) {
            return true;
        }
        if self.fail_over_on_tier_rejection && is_tier_rejection_error(err) {
            return true;
        }
        self.config.fail_over_on_all_model_errors && matches!(err, CoreError::Model(_))
    }

    fn prepare_request(request: &LlmRequest, target: &FailoverTarget) -> LlmRequest {
        let mut req = request.clone();
        if let Some(model_override) = &target.model_override {
            req.model = model_override.clone();
        }
        req
    }
}

#[async_trait]
impl LlmProvider for FailoverProviderPool {
    fn provider_id(&self) -> &str {
        &self.pool_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let candidates = self.candidate_indices()?;
        if candidates.is_empty() {
            return Err(CoreError::Model(format!(
                "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                self.targets.len(),
                self.pool_id
            )));
        }

        let mut failures = Vec::new();
        for idx in candidates {
            let target = &self.targets[idx];
            let req = Self::prepare_request(&request, target);
            match target.provider.complete(req).await {
                Ok(resp) => {
                    self.record_success(idx);
                    self.rate_limit_tracker.reset();
                    return Ok(resp);
                }
                Err(err) => {
                    if is_rate_limit_error(&err) {
                        self.rate_limit_tracker.observe_429();
                    }
                    if !self.should_failover(&err) {
                        return Err(err);
                    }
                    self.record_failure(idx);
                    failures.push(format!("{}: {err}", target.provider.provider_id()));
                }
            }
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed: {}",
            self.pool_id,
            failures.join("; ")
        )))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let candidates = self.candidate_indices()?;
        if candidates.is_empty() {
            return Err(CoreError::Model(format!(
                "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                self.targets.len(),
                self.pool_id
            )));
        }

        let mut failures = Vec::new();
        for idx in candidates {
            let target = &self.targets[idx];
            let req = Self::prepare_request(&request, target);
            match target.provider.stream(req).await {
                Ok(mut inner_rx) => match inner_rx.recv().await {
                    Some(Ok(first_chunk)) => {
                        self.record_success(idx);
                        self.rate_limit_tracker.reset();
                        let (tx, rx) = tokio::sync::mpsc::channel(64);
                        // Once a chunk is forwarded, this attempt owns the
                        // stream. Later errors are forwarded without failover.
                        let tracker = Arc::clone(&self.rate_limit_tracker);
                        tokio::spawn(async move {
                            let mut item = Ok(first_chunk);
                            loop {
                                if let Err(err) = &item
                                    && is_rate_limit_error(err)
                                {
                                    tracker.observe_429();
                                }
                                let terminal = matches!(&item, Ok(qioqio_core::LlmStreamChunk::Done(_)));
                                if tx.send(item).await.is_err() || terminal {
                                    break;
                                }
                                item = tokio::select! {
                                    biased;
                                    _ = tx.closed() => break,
                                    next = inner_rx.recv() => match next {
                                        Some(next) => next,
                                        None => break,
                                    },
                                };
                            }
                        });
                        return Ok(rx);
                    }
                    Some(Err(err)) => {
                        if is_rate_limit_error(&err) {
                            self.rate_limit_tracker.observe_429();
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        self.record_failure(idx);
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                    None => {
                        self.record_success(idx);
                        self.rate_limit_tracker.reset();
                        let (_tx, rx) = tokio::sync::mpsc::channel(1);
                        return Ok(rx);
                    }
                },
                Err(err) => {
                    if is_rate_limit_error(&err) {
                        self.rate_limit_tracker.observe_429();
                    }
                    if !self.should_failover(&err) {
                        return Err(err);
                    }
                    self.record_failure(idx);
                    failures.push(format!("{}: {err}", target.provider.provider_id()));
                }
            }
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed to start stream: {}",
            self.pool_id,
            failures.join("; ")
        )))
    }
}
