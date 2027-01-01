//! Mid-stream transient transport recovery for [`FailoverProviderPool`].
//!
//! When an already-open SSE/HTTP2 stream drops mid-flight with a classified transient error
//! (e.g. `[transient:network] Web stream error ... Cause: error decoding response body`,
//! `[transient:timeout]`, `[transient:429]`, or premature EOF before `Done`), callers with
//! `rate_limit_max_retries > 0` recover transparently instead of aborting the session:
//!
//! 1. Wait for jittered exponential backoff (honoring `Retry-After` and canceling immediately
//!    if the consumer drops the stream).
//! 2. Emit [`LlmStreamChunk::Reset`] whenever partial preview chunks were already forwarded so
//!    downstream consumers (`HarnessEngine`, `ReasoningGuard`, TUI/Desktop) discard truncated
//!    state rather than stitching partial streams.
//! 3. Re-open a fresh stream across healthy pool candidates and continue until `Done` or retry
//!    budget exhaustion.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{CoreError, CoreResult, LlmRequest, LlmStream, LlmStreamChunk};
use tokio::sync::mpsc;

use crate::error::parse_retry_after_hint;
use crate::failover::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, KeyCooldownStore, RateLimitTracker,
    TierHealthState, is_hard_auth_or_quota_tier_error, is_rate_limit_error, is_transient_error,
};

/// Shared lightweight handles cloned into the background stream-forwarding task when
/// mid-stream transient recovery is active (`rate_limit_max_retries > 0`).
pub(crate) struct MidStreamRetryContext {
    pub(crate) pool_id: String,
    pub(crate) targets: Arc<Vec<FailoverTarget>>,
    pub(crate) config: FailoverConfig,
    pub(crate) breaker_threshold: u32,
    pub(crate) fail_over_on_tier_rejection: bool,
    pub(crate) fail_open_on_all_cooldown: bool,
    pub(crate) rate_limit_max_retries: u32,
    pub(crate) rate_limit_initial_backoff: Duration,
    pub(crate) rate_limit_max_backoff: Duration,
    pub(crate) tier_states: Arc<Mutex<Vec<TierHealthState>>>,
    pub(crate) rate_limit_tracker: Arc<RateLimitTracker>,
    pub(crate) cooldown_store: Option<Arc<KeyCooldownStore>>,
    backoff_seq: AtomicU64,
}

impl MidStreamRetryContext {
    pub(crate) fn from_pool(pool: &FailoverProviderPool) -> Self {
        Self {
            pool_id: pool.pool_id.clone(),
            targets: Arc::clone(&pool.targets),
            config: pool.config,
            breaker_threshold: pool.breaker_threshold,
            fail_over_on_tier_rejection: pool.fail_over_on_tier_rejection,
            fail_open_on_all_cooldown: pool.fail_open_on_all_cooldown,
            rate_limit_max_retries: pool.rate_limit_max_retries,
            rate_limit_initial_backoff: pool.rate_limit_initial_backoff,
            rate_limit_max_backoff: pool.rate_limit_max_backoff,
            tier_states: Arc::clone(&pool.tier_states),
            rate_limit_tracker: Arc::clone(&pool.rate_limit_tracker),
            cooldown_store: pool.cooldown_store.clone(),
            backoff_seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn compute_backoff_delay(
        &self,
        retry_attempt: u32,
        retry_after: Option<Duration>,
        any_rate_limited: bool,
    ) -> Duration {
        compute_transient_backoff_delay(
            &self.rate_limit_tracker,
            &self.backoff_seq,
            self.rate_limit_initial_backoff,
            self.rate_limit_max_backoff,
            retry_attempt,
            retry_after,
            any_rate_limited,
        )
    }

    fn temp_pool(&self) -> FailoverProviderPool {
        FailoverProviderPool {
            pool_id: self.pool_id.clone(),
            targets: Arc::clone(&self.targets),
            config: self.config,
            breaker_threshold: self.breaker_threshold,
            fail_over_on_tier_rejection: self.fail_over_on_tier_rejection,
            fail_open_on_all_cooldown: self.fail_open_on_all_cooldown,
            rate_limit_max_retries: self.rate_limit_max_retries,
            rate_limit_initial_backoff: self.rate_limit_initial_backoff,
            rate_limit_max_backoff: self.rate_limit_max_backoff,
            backoff_jitter_seq: AtomicU64::new(self.backoff_seq.fetch_add(1, Ordering::Relaxed)),
            tier_states: Arc::clone(&self.tier_states),
            rate_limit_tracker: Arc::clone(&self.rate_limit_tracker),
            cooldown_store: self.cooldown_store.clone(),
            refusal_policy: None,
            refusal_judge: None,
            refusal_fallback_targets: Arc::new(Vec::new()),
            refusal_metrics: Arc::new(crate::refusal::RefusalFallbackMetrics::new()),
        }
    }
}

/// Computes jittered exponential backoff for transient retries (shared by normal and refusal
/// stream coordinators).
pub(crate) fn compute_transient_backoff_delay(
    tracker: &RateLimitTracker,
    jitter_seq: &AtomicU64,
    initial_backoff: Duration,
    max_backoff: Duration,
    retry_attempt: u32,
    retry_after: Option<Duration>,
    any_rate_limited: bool,
) -> Duration {
    if initial_backoff.is_zero() && retry_after.is_none() {
        return Duration::ZERO;
    }
    let mult = 1u32.checked_shl(retry_attempt.min(6)).unwrap_or(64);
    let base = initial_backoff.saturating_mul(mult).min(max_backoff);
    let seq = jitter_seq.fetch_add(1, Ordering::Relaxed);
    let jitter_pct = ((seq
        .wrapping_add(tracker.total_429())
        .wrapping_add(u64::from(retry_attempt)))
        % 6)
        * 5;
    let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    let jitter_ms = base_ms.saturating_mul(jitter_pct) / 100;
    let jittered = Duration::from_millis(base_ms.saturating_add(jitter_ms)).min(max_backoff);
    let desired = retry_after.map_or(jittered, |ra| jittered.max(ra)).min(max_backoff);
    if any_rate_limited {
        tracker.reserve_backoff_delay(desired, max_backoff)
    } else {
        desired
    }
}

/// Sleeps for `delay` unless the downstream stream consumer drops `tx` first.
/// Returns `false` if the consumer closed while waiting.
pub(crate) async fn sleep_cancelable(
    delay: Duration,
    tx: &mpsc::Sender<CoreResult<LlmStreamChunk>>,
) -> bool {
    if delay.is_zero() {
        return !tx.is_closed();
    }
    tokio::select! {
        biased;
        _ = tx.closed() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

/// Opens a provider stream and awaits its first chunk, aborting immediately if `tx` closes.
enum ReopenAttempt {
    Opened(LlmStream, LlmStreamChunk),
    Failed(CoreError),
    ConsumerClosed,
}

async fn open_candidate_first_chunk(
    target: &FailoverTarget,
    req: LlmRequest,
    tx: &mpsc::Sender<CoreResult<LlmStreamChunk>>,
) -> ReopenAttempt {
    let stream_res = tokio::select! {
        biased;
        _ = tx.closed() => return ReopenAttempt::ConsumerClosed,
        res = target.provider.stream(req) => res,
    };
    let mut rx = match stream_res {
        Ok(rx) => rx,
        Err(err) => return ReopenAttempt::Failed(err),
    };
    let first = tokio::select! {
        biased;
        _ = tx.closed() => return ReopenAttempt::ConsumerClosed,
        next = rx.recv() => next,
    };
    match first {
        Some(Ok(chunk)) => ReopenAttempt::Opened(rx, chunk),
        Some(Err(err)) => ReopenAttempt::Failed(err),
        None => ReopenAttempt::Failed(CoreError::Model(format!(
            "[transient:network] {}: stream closed immediately before emitting any chunk",
            target.provider.provider_id()
        ))),
    }
}

/// Forwards chunks from `inner_rx` to `tx`, transparently resetting and retrying on mid-stream
/// transient errors (`is_transient_error`) or premature EOF before `Done` up to
/// `ctx.rate_limit_max_retries`.
pub(crate) async fn forward_stream_with_mid_stream_retry(
    ctx: MidStreamRetryContext,
    request: LlmRequest,
    mut active_idx: usize,
    mut inner_rx: LlmStream,
    first_chunk: LlmStreamChunk,
    mut retries_used: u32,
    tx: mpsc::Sender<CoreResult<LlmStreamChunk>>,
) {
    let mut pending_item: Option<CoreResult<LlmStreamChunk>> = Some(Ok(first_chunk));
    let mut emitted_any_preview = false;

    loop {
        let item = match pending_item.take() {
            Some(it) => it,
            None => tokio::select! {
                biased;
                _ = tx.closed() => return,
                next = inner_rx.recv() => match next {
                    Some(next) => next,
                    None => Err(CoreError::Model(
                        "[transient:network] model stream closed before Done".to_owned(),
                    )),
                },
            },
        };

        match item {
            Ok(LlmStreamChunk::Done(resp)) => {
                ctx.rate_limit_tracker.observe_success();
                let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                return;
            }
            Ok(chunk) => {
                emitted_any_preview = !matches!(chunk, LlmStreamChunk::Reset { .. });
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }
            Err(err) => {
                let is_rl = is_rate_limit_error(&err);
                if is_rl {
                    ctx.rate_limit_tracker.observe_429();
                }
                if !is_transient_error(&err) || retries_used >= ctx.rate_limit_max_retries {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
                // Penalize the tier whose open stream just dropped before re-selecting candidates.
                ctx.temp_pool()
                    .record_failure(active_idx, is_hard_auth_or_quota_tier_error(&err));

                // Recover mid-stream transient drop by resetting partial preview and re-opening.
                let mut current_err = err;
                let mut current_is_rl = is_rl;
                let mut reopened: Option<(LlmStream, LlmStreamChunk)> = None;

                while retries_used < ctx.rate_limit_max_retries {
                    let retry_after = parse_retry_after_hint(&current_err);
                    let delay =
                        ctx.compute_backoff_delay(retries_used, retry_after, current_is_rl);
                    retries_used += 1;
                    tracing::warn!(
                        pool = %ctx.pool_id,
                        retry = retries_used,
                        max_retries = ctx.rate_limit_max_retries,
                        delay_ms = delay.as_millis() as u64,
                        error = %current_err,
                        "mid_stream_transient_retry: resetting interrupted stream and retrying"
                    );

                    if !sleep_cancelable(delay, &tx).await {
                        return;
                    }

                    if emitted_any_preview {
                        emitted_any_preview = false;
                        let reset_reason = format!(
                            "Mid-stream transient error (retry {retries_used}/{}); restarting stream cleanly",
                            ctx.rate_limit_max_retries
                        );
                        if tx
                            .send(Ok(LlmStreamChunk::Reset {
                                reason: reset_reason,
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }

                    let pool = ctx.temp_pool();
                    let candidates = match pool.candidate_indices() {
                        Ok(c) if !c.is_empty() => c,
                        Ok(_) => {
                            let _ = tx
                                .send(Err(CoreError::Model(format!(
                                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                                    ctx.targets.len(),
                                    ctx.pool_id
                                ))))
                                .await;
                            return;
                        }
                        Err(pool_err) => {
                            let _ = tx.send(Err(pool_err)).await;
                            return;
                        }
                    };

                    let mut failed_indices: Vec<(usize, bool)> = Vec::new();
                    let mut last_attempt_err: Option<CoreError> = None;
                    let mut all_transient = true;
                    let mut any_rl = false;

                    for idx in candidates {
                        let target = &ctx.targets[idx];
                        let req = FailoverProviderPool::prepare_request(&request, target);
                        match open_candidate_first_chunk(target, req, &tx).await {
                            ReopenAttempt::Opened(new_rx, new_first) => {
                                for (failed_idx, hard_tier) in &failed_indices {
                                    pool.record_failure(*failed_idx, *hard_tier);
                                }
                                pool.record_success(idx);
                                ctx.rate_limit_tracker.observe_success();
                                active_idx = idx;
                                reopened = Some((new_rx, new_first));
                                break;
                            }
                            ReopenAttempt::ConsumerClosed => return,
                            ReopenAttempt::Failed(attempt_err) => {
                                if is_rate_limit_error(&attempt_err) {
                                    ctx.rate_limit_tracker.observe_429();
                                    any_rl = true;
                                }
                                if !is_transient_error(&attempt_err) {
                                    all_transient = false;
                                }
                                if !pool.should_failover(&attempt_err) {
                                    let _ = tx.send(Err(attempt_err)).await;
                                    return;
                                }
                                failed_indices
                                    .push((idx, is_hard_auth_or_quota_tier_error(&attempt_err)));
                                last_attempt_err = Some(attempt_err);
                            }
                        }
                    }

                    if reopened.is_some() {
                        break;
                    }

                    if let Some(next_err) = last_attempt_err {
                        current_err = next_err;
                        current_is_rl = any_rl;
                    }
                    if !all_transient || retries_used >= ctx.rate_limit_max_retries {
                        for (failed_idx, hard_tier) in failed_indices {
                            pool.record_failure(failed_idx, hard_tier);
                        }
                        break;
                    }
                }

                match reopened {
                    Some((new_rx, new_first)) => {
                        inner_rx = new_rx;
                        pending_item = Some(Ok(new_first));
                    }
                    None => {
                        let _ = tx.send(Err(current_err)).await;
                        return;
                    }
                }
            }
        }
    }
}
