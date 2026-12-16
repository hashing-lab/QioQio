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

/// Classifies whether an error is a hard auth/balance/quota tier rejection (`[tier:401]`,
/// `[tier:402]`, or `[tier:403]`) warranting an extended cooldown while sibling keys/tiers serve.
pub fn is_hard_auth_or_quota_tier_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => {
            msg.contains("[tier:401]")
                || msg.contains("[tier:402]")
                || msg.contains("[tier:403]")
        }
        _ => false,
    }
}

const MIN_HARD_TIER_REJECTION_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_HARD_TIER_REJECTION_COOLDOWN: Duration = Duration::from_secs(900);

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

const DEFAULT_STEP_DOWN_DEBOUNCE: Duration = Duration::from_secs(5);
const DEFAULT_RECOVERY_WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_RECOVERY_SUCCESSES: u32 = 6;

#[derive(Debug, Default)]
struct RateLimitAimdState {
    last_429_at: Option<Instant>,
    last_step_down_at: Option<Instant>,
    last_recovery_at: Option<Instant>,
    clean_successes_since_change: u32,
    throttle_steps: u32,
}

/// Thread-safe 429 / rate-limit telemetry shared between [`FailoverProviderPool`]
/// and downstream orchestrators (R7 serialization + AIMD adaptive concurrency).
#[derive(Debug, Default)]
pub struct RateLimitTracker {
    consecutive_429: AtomicU32,
    total_429: AtomicU64,
    aimd: Mutex<RateLimitAimdState>,
}

impl RateLimitTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a 429 / rate-limit observation, incrementing both consecutive and total counters
    /// and stepping down AIMD concurrency (debounced so simultaneous 429s step down once).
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
        if let Ok(mut state) = self.aimd.lock() {
            let now = Instant::now();
            state.last_429_at = Some(now);
            state.clean_successes_since_change = 0;
            let debounced = state
                .last_step_down_at
                .is_some_and(|prev| now.saturating_duration_since(prev) < DEFAULT_STEP_DOWN_DEBOUNCE);
            if !debounced {
                state.throttle_steps = state.throttle_steps.saturating_add(1);
                state.last_step_down_at = Some(now);
            }
        }
    }

    /// Records a clean provider success: resets `consecutive_429` and credits AIMD recovery.
    pub fn observe_success(&self) {
        self.reset();
        if let Ok(mut state) = self.aimd.lock() {
            state.clean_successes_since_change =
                state.clean_successes_since_change.saturating_add(1);
        }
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

    /// Returns the current AIMD throttle depth (0 = unthrottled).
    pub fn throttle_steps(&self) -> u32 {
        self.aimd
            .lock()
            .map(|s| s.throttle_steps)
            .unwrap_or(0)
    }

    /// Computes AIMD-adapted concurrency in `[1, base]`, gradually stepping back up by `+1`
    /// after sustained clean calls with zero 429s.
    pub fn adaptive_concurrency(&self, base: usize) -> usize {
        self.adaptive_concurrency_with_policy(
            base,
            DEFAULT_RECOVERY_WINDOW,
            DEFAULT_RECOVERY_SUCCESSES,
        )
    }

    /// Computes AIMD-adapted concurrency using explicit recovery thresholds.
    pub fn adaptive_concurrency_with_policy(
        &self,
        base: usize,
        recovery_window: Duration,
        recovery_successes: u32,
    ) -> usize {
        let base = base.max(1);
        if base == 1 {
            return 1;
        }
        let Ok(mut state) = self.aimd.lock() else {
            return base;
        };
        let max_steps = u32::try_from(base.saturating_sub(1)).unwrap_or(u32::MAX);
        if state.throttle_steps > max_steps {
            state.throttle_steps = max_steps;
        }
        if state.throttle_steps > 0 {
            let now = Instant::now();
            let last_mark = match (state.last_429_at, state.last_recovery_at) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let window_clear = last_mark
                .is_none_or(|t| now.saturating_duration_since(t) >= recovery_window);
            if window_clear && state.clean_successes_since_change >= recovery_successes {
                state.throttle_steps = state.throttle_steps.saturating_sub(1);
                state.clean_successes_since_change = 0;
                state.last_recovery_at = Some(now);
            }
        }
        base.saturating_sub(state.throttle_steps as usize).max(1)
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
    rate_limit_max_retries: u32,
    rate_limit_initial_backoff: Duration,
    rate_limit_max_backoff: Duration,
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
            rate_limit_max_retries: 0,
            rate_limit_initial_backoff: Duration::from_millis(1_500),
            rate_limit_max_backoff: Duration::from_secs(12),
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

    /// Configures jittered exponential backoff retries when all healthy tiers fail with
    /// HTTP 429 / rate-limit errors, avoiding premature session abort or circuit-breaker trips.
    pub fn with_rate_limit_backoff(
        mut self,
        max_retries: u32,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        self.rate_limit_max_retries = max_retries;
        self.rate_limit_initial_backoff = initial_backoff;
        self.rate_limit_max_backoff = max_backoff.max(initial_backoff);
        self
    }

    fn rate_limit_backoff_for(&self, retry_attempt: u32) -> Duration {
        if self.rate_limit_initial_backoff.is_zero() {
            return Duration::ZERO;
        }
        let mult = 1u32.checked_shl(retry_attempt.min(6)).unwrap_or(64);
        let base = self
            .rate_limit_initial_backoff
            .saturating_mul(mult)
            .min(self.rate_limit_max_backoff);
        // Deterministic low-overhead jitter (0..=25%) to de-synchronize concurrent callers.
        let jitter_pct = ((self.rate_limit_tracker.total_429() + u64::from(retry_attempt)) % 5) * 5;
        let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
        let jitter_ms = base_ms.saturating_mul(jitter_pct) / 100;
        Duration::from_millis(base_ms.saturating_add(jitter_ms))
            .min(self.rate_limit_max_backoff)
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
        self.cooldown_remaining(index).is_some()
    }

    pub fn cooldown_remaining(&self, index: usize) -> Option<Duration> {
        let now = Instant::now();
        self.tier_states
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).and_then(|s| s.cooldown_until))
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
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

    fn effective_failure_cooldown(&self, hard_tier_rejection: bool) -> Duration {
        if self.config.cooldown.is_zero() {
            return Duration::ZERO;
        }
        if hard_tier_rejection && self.config.cooldown >= Duration::from_secs(1) {
            self.config
                .cooldown
                .saturating_mul(5)
                .max(MIN_HARD_TIER_REJECTION_COOLDOWN)
                .min(MAX_HARD_TIER_REJECTION_COOLDOWN)
        } else {
            self.config.cooldown
        }
    }

    fn record_failure(&self, idx: usize, hard_tier_rejection: bool) {
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
            let cooldown = self.effective_failure_cooldown(hard_tier_rejection);
            if slot.consecutive_failures >= self.breaker_threshold && !cooldown.is_zero() {
                slot.cooldown_until = Some(Instant::now() + cooldown);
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
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            let candidates = self.candidate_indices()?;
            if candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut all_rate_limited = true;
            for idx in candidates {
                let target = &self.targets[idx];
                let req = Self::prepare_request(&request, target);
                match target.provider.complete(req).await {
                    Ok(resp) => {
                        for (failed_idx, hard_tier) in &failed_indices {
                            self.record_failure(*failed_idx, *hard_tier);
                        }
                        self.record_success(idx);
                        self.rate_limit_tracker.observe_success();
                        return Ok(resp);
                    }
                    Err(err) => {
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                        } else {
                            all_rate_limited = false;
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                }
            }

            if all_rate_limited && !failed_indices.is_empty() && retry_attempt < self.rate_limit_max_retries {
                let delay = self.rate_limit_backoff_for(retry_attempt);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    "rate_limit_backoff: retrying complete() after transient 429"
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                last_failures = failures;
                continue;
            }

            for (idx, hard_tier) in failed_indices {
                self.record_failure(idx, hard_tier);
            }
            last_failures = failures;
            break;
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed: {}",
            self.pool_id,
            last_failures.join("; ")
        )))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            let candidates = self.candidate_indices()?;
            if candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut all_rate_limited = true;
            for idx in candidates {
                let target = &self.targets[idx];
                let req = Self::prepare_request(&request, target);
                match target.provider.stream(req).await {
                    Ok(mut inner_rx) => match inner_rx.recv().await {
                        Some(Ok(first_chunk)) => {
                            for (failed_idx, hard_tier) in &failed_indices {
                                self.record_failure(*failed_idx, *hard_tier);
                            }
                            self.record_success(idx);
                            self.rate_limit_tracker.observe_success();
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
                                    let terminal =
                                        matches!(&item, Ok(qioqio_core::LlmStreamChunk::Done(_)));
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
                            let rl = is_rate_limit_error(&err);
                            if rl {
                                self.rate_limit_tracker.observe_429();
                            } else {
                                all_rate_limited = false;
                            }
                            if !self.should_failover(&err) {
                                return Err(err);
                            }
                            failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                            failures.push(format!("{}: {err}", target.provider.provider_id()));
                        }
                        None => {
                            for (failed_idx, hard_tier) in &failed_indices {
                                self.record_failure(*failed_idx, *hard_tier);
                            }
                            self.record_success(idx);
                            self.rate_limit_tracker.observe_success();
                            let (_tx, rx) = tokio::sync::mpsc::channel(1);
                            return Ok(rx);
                        }
                    },
                    Err(err) => {
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                        } else {
                            all_rate_limited = false;
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                }
            }

            if all_rate_limited && !failed_indices.is_empty() && retry_attempt < self.rate_limit_max_retries {
                let delay = self.rate_limit_backoff_for(retry_attempt);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    "rate_limit_backoff: retrying stream() after transient 429"
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                last_failures = failures;
                continue;
            }

            for (idx, hard_tier) in failed_indices {
                self.record_failure(idx, hard_tier);
            }
            last_failures = failures;
            break;
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed to start stream: {}",
            self.pool_id,
            last_failures.join("; ")
        )))
    }
}
