//! Refusal-aware retry and cross-model degradation orchestration for [`FailoverProviderPool`].
//!
//! Design invariants:
//! - **Stateless across requests**: refusing a prompt never cools down a healthy target or writes
//!   to [`crate::KeyCooldownStore`], and never pins a fallback across turns. Every subsequent new
//!   request tries the original primary model first again.
//! - **Same-model retry before degradation**: soft refusals retry the active target up to
//!   `same_model_retries` times (keeping `(static_system_prefix, tools)` untouched for KV-cache
//!   stability), then degrade to the next distinct `model_group_key` (skipping sibling API keys of
//!   the same refusing model).
//! - **Clean streaming UX**: streams flow in real time with zero TTFT overhead; if a completed
//!   stream is classified as a refusal and another retry/fallback candidate exists, the pool emits
//!   [`LlmStreamChunk::Reset`] before streaming the replacement attempt.
//! - **Fail-open exhaustion**: with `RefusalExhaustedAction::ReturnLast` (default), exhausting all
//!   candidates returns the refusal completion as-is instead of crashing the conversation.

use std::collections::HashSet;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{
    CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk,
    TokenUsage,
};
use tokio::sync::mpsc;

use crate::error::REFUSAL_EXHAUSTED_TAG;
use crate::failover::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, KeyCooldownStore, RateLimitTracker,
    TierHealthState, is_content_policy_error, is_hard_auth_or_quota_tier_error,
    is_rate_limit_error, is_transient_error,
};
use crate::refusal::{
    RefusalCategory, RefusalExhaustedAction, RefusalFallbackAction, RefusalFallbackEvent,
    RefusalFallbackMetrics, RefusalPolicyConfig, RefusalVerdict, emit_refusal_fallback_event,
    evaluate_response_refusal,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateSlot {
    Pool(usize),
    RefusalExtra(usize),
}

fn apply_retry_temperature(req: &mut LlmRequest, bump: f32) {
    if bump > 0.0 && bump.is_finite() {
        let base = req.temperature.unwrap_or(0.2);
        req.temperature = Some((base + bump).clamp(0.0, 1.0));
    }
}

fn target_for<'a>(
    targets: &'a [FailoverTarget],
    refusal_extras: &'a [FailoverTarget],
    slot: CandidateSlot,
) -> &'a FailoverTarget {
    match slot {
        CandidateSlot::Pool(i) => &targets[i],
        CandidateSlot::RefusalExtra(i) => &refusal_extras[i],
    }
}

/// Picks the next distinct-model candidate not in `refused_groups` and not in `transport_failed`.
/// Dedicated `refusal_extras` take precedence over remaining main-pool targets once degradation
/// begins, while sibling API keys sharing a refused `model_group_key` are skipped in one hop.
fn next_degradation_slot(
    targets: &[FailoverTarget],
    pool_candidates: &[usize],
    refusal_extras: &[FailoverTarget],
    refused_groups: &HashSet<String>,
    transport_failed_slots: &HashSet<(bool, usize)>,
    request_model: &str,
) -> Option<CandidateSlot> {
    for (idx, target) in refusal_extras.iter().enumerate() {
        if transport_failed_slots.contains(&(true, idx)) {
            continue;
        }
        let group = target.resolved_model_group_key(request_model);
        if !refused_groups.contains(&group) {
            return Some(CandidateSlot::RefusalExtra(idx));
        }
    }
    for &idx in pool_candidates {
        if transport_failed_slots.contains(&(false, idx)) {
            continue;
        }
        let group = targets[idx].resolved_model_group_key(request_model);
        if !refused_groups.contains(&group) {
            return Some(CandidateSlot::Pool(idx));
        }
    }
    None
}

fn resolve_judge<'a>(
    refusal_judge: Option<&'a Arc<dyn LlmProvider>>,
    policy: &RefusalPolicyConfig,
    request_model: &str,
) -> Option<(&'a Arc<dyn LlmProvider>, String)> {
    let judge = refusal_judge?;
    let model = policy
        .judge_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(request_model)
        .to_owned();
    Some((judge, model))
}

#[allow(clippy::too_many_arguments)]
fn record_refusal_event(
    pool_id: &str,
    from_model: &str,
    to_model: Option<&str>,
    category: RefusalCategory,
    confidence: f32,
    reason: &str,
    action: RefusalFallbackAction,
    attempt: u32,
    discarded_usage: Option<TokenUsage>,
) {
    tracing::warn!(
        target: "refusal_fallback",
        pool = %pool_id,
        from_model = %from_model,
        to_model = to_model.unwrap_or("none"),
        category = category.as_str(),
        confidence = confidence,
        action = action.as_str(),
        attempt = attempt,
        reason = %reason,
        "refusal_recovery_event"
    );
    emit_refusal_fallback_event(RefusalFallbackEvent {
        pool_id: pool_id.to_owned(),
        from_model: from_model.to_owned(),
        to_model: to_model.map(str::to_owned),
        category,
        confidence,
        reason: reason.to_owned(),
        action,
        attempt,
        discarded_usage,
    });
}

/// Shared zero-copy handles cloned into the async stream refusal coordinator task.
struct StreamRecoveryContext {
    pool_id: String,
    targets: Arc<Vec<FailoverTarget>>,
    refusal_extras: Arc<Vec<FailoverTarget>>,
    pool_candidates: Vec<usize>,
    tier_states: Arc<Mutex<Vec<TierHealthState>>>,
    rate_limit_tracker: Arc<RateLimitTracker>,
    cooldown_store: Option<Arc<KeyCooldownStore>>,
    refusal_judge: Option<Arc<dyn LlmProvider>>,
    refusal_metrics: Arc<RefusalFallbackMetrics>,
    policy: RefusalPolicyConfig,
    config: FailoverConfig,
    breaker_threshold: u32,
    fail_over_on_tier_rejection: bool,
    rate_limit_max_retries: u32,
    rate_limit_initial_backoff: Duration,
    rate_limit_max_backoff: Duration,
    backoff_seq: AtomicU64,
}

impl StreamRecoveryContext {
    fn should_failover_transport(&self, err: &CoreError) -> bool {
        if matches!(
            err,
            CoreError::Cancelled
                | CoreError::BudgetExceeded(_)
                | CoreError::SafetyViolation(_)
                | CoreError::HookBlocked { .. }
                | CoreError::InvalidState(_)
        ) || crate::failover::is_output_ceiling_error(err)
            || is_content_policy_error(err)
        {
            return false;
        }
        if is_transient_error(err) {
            return true;
        }
        if self.fail_over_on_tier_rejection && crate::failover::is_tier_rejection_error(err) {
            return true;
        }
        self.config.fail_over_on_all_model_errors && matches!(err, CoreError::Model(_))
    }

    fn record_pool_success(&self, slot: CandidateSlot) {
        let CandidateSlot::Pool(idx) = slot else {
            return;
        };
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(state) = guard.get_mut(idx)
        {
            state.consecutive_failures = 0;
            state.cooldown_until = None;
        }
        if let Some(store) = &self.cooldown_store
            && let Some(target) = self.targets.get(idx)
        {
            let key = target.cooldown_key.clone().unwrap_or_else(|| {
                crate::failover::key_cooldown_fingerprint(
                    &self.pool_id,
                    target.model_override.as_deref().unwrap_or(""),
                    Some(target.provider.provider_id()),
                )
            });
            store.clear_cooldown(&key);
        }
    }

    fn record_pool_transport_failure(&self, slot: CandidateSlot, hard_tier: bool) {
        let CandidateSlot::Pool(idx) = slot else {
            return;
        };
        let cooldown = if self.config.cooldown.is_zero() {
            std::time::Duration::ZERO
        } else if hard_tier && self.config.cooldown >= std::time::Duration::from_secs(1) {
            self.config
                .cooldown
                .saturating_mul(5)
                .max(std::time::Duration::from_secs(300))
                .min(std::time::Duration::from_secs(900))
        } else {
            self.config.cooldown
        };
        let mut tripped = None;
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(state) = guard.get_mut(idx)
        {
            let now = tokio::time::Instant::now();
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            state.last_failure_at = Some(now);
            if state.consecutive_failures >= self.breaker_threshold && !cooldown.is_zero() {
                state.cooldown_until = Some(now + cooldown);
                tripped = Some(cooldown);
            }
        }
        if let Some(cd) = tripped
            && let Some(store) = &self.cooldown_store
            && let Some(target) = self.targets.get(idx)
        {
            let key = target.cooldown_key.clone().unwrap_or_else(|| {
                crate::failover::key_cooldown_fingerprint(
                    &self.pool_id,
                    target.model_override.as_deref().unwrap_or(""),
                    Some(target.provider.provider_id()),
                )
            });
            let reason = if hard_tier {
                "hard_tier_rejection"
            } else {
                "transient_failure"
            };
            store.record_cooldown(&key, cd, reason);
        }
    }
}

impl FailoverProviderPool {
    pub(crate) async fn complete_with_refusal_recovery(
        &self,
        request: LlmRequest,
        policy: RefusalPolicyConfig,
    ) -> CoreResult<LlmResponse> {
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            let pool_candidates = self.candidate_indices()?;
            if pool_candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut transport_failed_slots: HashSet<(bool, usize)> = HashSet::new();
            let mut refused_groups: HashSet<String> = HashSet::new();
            let mut all_transient_retryable = true;
            let mut any_rate_limited = false;
            let mut same_model_retries_used: u32 = 0;
            let mut has_degraded = false;
            let mut last_refusal_resp: Option<LlmResponse> = None;
            let mut last_hard_policy_err: Option<CoreError> = None;
            let mut last_refusal_meta: Option<(String, RefusalCategory, f32, String)> = None;

            // Start from the first healthy primary target. If a transport error hits before any
            // refusal, walk `pool_candidates` normally (preserving sibling-key rotation). Once a
            // refusal triggers degradation, jump across distinct `model_group_key`s.
            let mut pool_cursor: usize = 0;
            let mut active_slot: Option<CandidateSlot> = pool_candidates
                .first()
                .copied()
                .map(CandidateSlot::Pool);
            let mut same_model_retry_pending = false;

            while let Some(slot) = active_slot {
                let target = target_for(&self.targets, &self.refusal_fallback_targets, slot);
                let mut req = Self::prepare_request(&request, target);
                if same_model_retry_pending {
                    apply_retry_temperature(&mut req, policy.retry_temperature_bump);
                }
                let attempt_model = target.display_model(&request.model);
                let attempt_group = target.resolved_model_group_key(&request.model);

                match target.provider.complete(req).await {
                    Ok(resp) => {
                        let judge_pair =
                            resolve_judge(self.refusal_judge.as_ref(), &policy, &request.model);
                        let judge_arg = judge_pair.as_ref().map(|(p, m)| (*p, m.as_str()));
                        let verdict = evaluate_response_refusal(
                            &policy,
                            &resp,
                            judge_arg,
                            Some(&self.refusal_metrics),
                        )
                        .await;

                        match verdict {
                            RefusalVerdict::Normal { .. } => {
                                for (failed_idx, hard_tier) in &failed_indices {
                                    self.record_failure(*failed_idx, *hard_tier);
                                }
                                if let CandidateSlot::Pool(idx) = slot {
                                    self.record_success(idx);
                                }
                                self.rate_limit_tracker.observe_success();
                                return Ok(resp);
                            }
                            RefusalVerdict::Refusal {
                                category,
                                confidence,
                                reason,
                            } => {
                                self.refusal_metrics
                                    .detections
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                all_transient_retryable = false;
                                let usage = Some(resp.usage);
                                last_refusal_resp = Some(resp);
                                last_refusal_meta = Some((
                                    attempt_model.clone(),
                                    category,
                                    confidence,
                                    reason.clone(),
                                ));

                                let can_retry_same = !has_degraded
                                    && same_model_retries_used < policy.same_model_retries
                                    && (category != RefusalCategory::HardPolicy
                                        || policy.retry_hard_refusal);
                                if can_retry_same {
                                    same_model_retries_used += 1;
                                    self.refusal_metrics
                                        .same_model_retries
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    record_refusal_event(
                                        &self.pool_id,
                                        &attempt_model,
                                        Some(&attempt_model),
                                        category,
                                        confidence,
                                        &reason,
                                        RefusalFallbackAction::SameModelRetry,
                                        same_model_retries_used,
                                        usage,
                                    );
                                    same_model_retry_pending = true;
                                    continue;
                                }

                                // Move to next distinct model group without cooling down `slot`.
                                same_model_retry_pending = false;
                                refused_groups.insert(attempt_group);
                                has_degraded = true;
                                active_slot = next_degradation_slot(
                                    &self.targets,
                                    &pool_candidates,
                                    &self.refusal_fallback_targets,
                                    &refused_groups,
                                    &transport_failed_slots,
                                    &request.model,
                                );
                                if let Some(next_slot) = active_slot {
                                    let next_model = target_for(
                                        &self.targets,
                                        &self.refusal_fallback_targets,
                                        next_slot,
                                    )
                                    .display_model(&request.model);
                                    self.refusal_metrics
                                        .model_degradations
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    record_refusal_event(
                                        &self.pool_id,
                                        &attempt_model,
                                        Some(&next_model),
                                        category,
                                        confidence,
                                        &reason,
                                        RefusalFallbackAction::DegradeToModel,
                                        same_model_retries_used,
                                        usage,
                                    );
                                }
                            }
                        }
                    }
                    Err(err) if is_content_policy_error(&err) => {
                        self.refusal_metrics
                            .detections
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        all_transient_retryable = false;
                        let reason = err.to_string();
                        last_hard_policy_err = Some(err);
                        last_refusal_meta = Some((
                            attempt_model.clone(),
                            RefusalCategory::HardPolicy,
                            1.0,
                            reason.clone(),
                        ));

                        let can_retry_same = !has_degraded
                            && policy.retry_hard_refusal
                            && same_model_retries_used < policy.same_model_retries;
                        if can_retry_same {
                            same_model_retries_used += 1;
                            self.refusal_metrics
                                .same_model_retries
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            record_refusal_event(
                                &self.pool_id,
                                &attempt_model,
                                Some(&attempt_model),
                                RefusalCategory::HardPolicy,
                                1.0,
                                &reason,
                                RefusalFallbackAction::SameModelRetry,
                                same_model_retries_used,
                                None,
                            );
                            same_model_retry_pending = true;
                            continue;
                        }

                        same_model_retry_pending = false;
                        refused_groups.insert(attempt_group);
                        has_degraded = true;
                        active_slot = next_degradation_slot(
                            &self.targets,
                            &pool_candidates,
                            &self.refusal_fallback_targets,
                            &refused_groups,
                            &transport_failed_slots,
                            &request.model,
                        );
                        if let Some(next_slot) = active_slot {
                            let next_model = target_for(
                                &self.targets,
                                &self.refusal_fallback_targets,
                                next_slot,
                            )
                            .display_model(&request.model);
                            self.refusal_metrics
                                .model_degradations
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            record_refusal_event(
                                &self.pool_id,
                                &attempt_model,
                                Some(&next_model),
                                RefusalCategory::HardPolicy,
                                1.0,
                                &reason,
                                RefusalFallbackAction::DegradeToModel,
                                same_model_retries_used,
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        same_model_retry_pending = false;
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                            any_rate_limited = true;
                        }
                        if !is_transient_error(&err) {
                            all_transient_retryable = false;
                        }
                        if !self.should_failover(&err) {
                            // If we already degraded from a soft refusal and have a fallback-able
                            // original response, fall through to exhaustion policy rather than
                            // losing the original reply on a non-retryable secondary error.
                            if last_refusal_resp.is_some() {
                                break;
                            }
                            return Err(err);
                        }
                        match slot {
                            CandidateSlot::Pool(idx) => {
                                transport_failed_slots.insert((false, idx));
                                failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                            }
                            CandidateSlot::RefusalExtra(idx) => {
                                transport_failed_slots.insert((true, idx));
                            }
                        }
                        failures.push(format!("{}: {err}", target.provider.provider_id()));

                        if has_degraded {
                            active_slot = next_degradation_slot(
                                &self.targets,
                                &pool_candidates,
                                &self.refusal_fallback_targets,
                                &refused_groups,
                                &transport_failed_slots,
                                &request.model,
                            );
                        } else {
                            pool_cursor += 1;
                            active_slot = pool_candidates
                                .get(pool_cursor)
                                .copied()
                                .map(CandidateSlot::Pool);
                        }
                    }
                }
            }

            // Commit any genuine transport failures recorded during this attempt.
            if all_transient_retryable
                && !failed_indices.is_empty()
                && last_refusal_resp.is_none()
                && last_hard_policy_err.is_none()
                && retry_attempt < self.rate_limit_max_retries
            {
                let delay = self.rate_limit_backoff_for(retry_attempt);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    reason = if any_rate_limited {
                        "429"
                    } else {
                        "transient_5xx_or_network"
                    },
                    "transient_backoff: retrying complete() after transient upstream failure"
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

            if let Some(resp) = last_refusal_resp {
                let (from_model, category, confidence, reason) = last_refusal_meta
                    .unwrap_or_else(|| {
                        (
                            resp.model.clone(),
                            RefusalCategory::PolicyRefusal,
                            1.0,
                            "all candidates refused".to_owned(),
                        )
                    });
                match policy.on_exhausted {
                    RefusalExhaustedAction::ReturnLast => {
                        self.refusal_metrics
                            .exhausted_return_last
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        record_refusal_event(
                            &self.pool_id,
                            &from_model,
                            None,
                            category,
                            confidence,
                            &reason,
                            RefusalFallbackAction::ExhaustedReturnLast,
                            same_model_retries_used,
                            Some(resp.usage),
                        );
                        return Ok(resp);
                    }
                    RefusalExhaustedAction::Error => {
                        self.refusal_metrics
                            .exhausted_errors
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        record_refusal_event(
                            &self.pool_id,
                            &from_model,
                            None,
                            category,
                            confidence,
                            &reason,
                            RefusalFallbackAction::ExhaustedError,
                            same_model_retries_used,
                            Some(resp.usage),
                        );
                        return Err(CoreError::Model(format!(
                            "{REFUSAL_EXHAUSTED_TAG} all candidate models in pool '{}' refused ({}): {reason}",
                            self.pool_id,
                            category.as_str()
                        )));
                    }
                }
            }

            if let Some(err) = last_hard_policy_err {
                let (from_model, category, confidence, reason) = last_refusal_meta
                    .unwrap_or_else(|| {
                        (
                            request.model.clone(),
                            RefusalCategory::HardPolicy,
                            1.0,
                            err.to_string(),
                        )
                    });
                self.refusal_metrics
                    .exhausted_errors
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                record_refusal_event(
                    &self.pool_id,
                    &from_model,
                    None,
                    category,
                    confidence,
                    &reason,
                    RefusalFallbackAction::ExhaustedError,
                    same_model_retries_used,
                    None,
                );
                return Err(CoreError::Model(format!("{REFUSAL_EXHAUSTED_TAG} {err}")));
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

    pub(crate) async fn stream_with_refusal_recovery(
        &self,
        request: LlmRequest,
        policy: RefusalPolicyConfig,
    ) -> CoreResult<LlmStream> {
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            let pool_candidates = self.candidate_indices()?;
            if pool_candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut transport_failed_slots: HashSet<(bool, usize)> = HashSet::new();
            let mut refused_groups: HashSet<String> = HashSet::new();
            let mut all_transient_retryable = true;
            let mut any_rate_limited = false;
            let mut has_degraded = false;
            let mut same_model_retries_used: u32 = 0;
            let mut last_hard_policy_err: Option<CoreError> = None;

            let mut pool_cursor: usize = 0;
            let mut active_slot: Option<CandidateSlot> = pool_candidates
                .first()
                .copied()
                .map(CandidateSlot::Pool);
            let mut same_model_retry_pending = false;

            while let Some(slot) = active_slot {
                let target = target_for(&self.targets, &self.refusal_fallback_targets, slot);
                let mut req = Self::prepare_request(&request, target);
                if same_model_retry_pending {
                    apply_retry_temperature(&mut req, policy.retry_temperature_bump);
                }
                let attempt_model = target.display_model(&request.model);
                let attempt_group = target.resolved_model_group_key(&request.model);

                let handshake = match target.provider.stream(req).await {
                    Ok(mut rx) => match rx.recv().await {
                        Some(Ok(first_chunk)) => Ok((rx, first_chunk)),
                        Some(Err(err)) => Err(err),
                        None => Err(CoreError::Model(format!(
                            "[transient:network] {}: stream closed immediately before emitting any chunk",
                            target.provider.provider_id()
                        ))),
                    },
                    Err(err) => Err(err),
                };

                match handshake {
                    Ok((inner_rx, first_chunk)) => {
                        for (failed_idx, hard_tier) in &failed_indices {
                            self.record_failure(*failed_idx, *hard_tier);
                        }
                        if let CandidateSlot::Pool(idx) = slot {
                            self.record_success(idx);
                        }
                        self.rate_limit_tracker.observe_success();

                        let ctx = StreamRecoveryContext {
                            pool_id: self.pool_id.clone(),
                            targets: Arc::clone(&self.targets),
                            refusal_extras: Arc::clone(&self.refusal_fallback_targets),
                            pool_candidates,
                            tier_states: Arc::clone(&self.tier_states),
                            rate_limit_tracker: Arc::clone(&self.rate_limit_tracker),
                            cooldown_store: self.cooldown_store.clone(),
                            refusal_judge: self.refusal_judge.clone(),
                            refusal_metrics: Arc::clone(&self.refusal_metrics),
                            policy,
                            config: self.config,
                            breaker_threshold: self.breaker_threshold,
                            fail_over_on_tier_rejection: self.fail_over_on_tier_rejection,
                            rate_limit_max_retries: self.rate_limit_max_retries,
                            rate_limit_initial_backoff: self.rate_limit_initial_backoff,
                            rate_limit_max_backoff: self.rate_limit_max_backoff,
                            backoff_seq: AtomicU64::new(0),
                        };
                        let (tx, out_rx) = mpsc::channel(64);
                        let hook = crate::refusal::current_refusal_fallback_hook();
                        let coord = run_stream_refusal_coordinator(
                            ctx,
                            request,
                            slot,
                            inner_rx,
                            first_chunk,
                            refused_groups,
                            transport_failed_slots,
                            has_degraded,
                            same_model_retries_used,
                            retry_attempt,
                            tx,
                        );
                        tokio::spawn(async move {
                            if let Some(hook) = hook {
                                crate::refusal::scope_refusal_fallback_hook(hook, coord).await;
                            } else {
                                coord.await;
                            }
                        });
                        return Ok(out_rx);
                    }
                    Err(err) if is_content_policy_error(&err) => {
                        self.refusal_metrics
                            .detections
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        all_transient_retryable = false;
                        let reason = err.to_string();
                        last_hard_policy_err = Some(err);

                        let can_retry_same = !has_degraded
                            && policy.retry_hard_refusal
                            && same_model_retries_used < policy.same_model_retries;
                        if can_retry_same {
                            same_model_retries_used += 1;
                            self.refusal_metrics
                                .same_model_retries
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            record_refusal_event(
                                &self.pool_id,
                                &attempt_model,
                                Some(&attempt_model),
                                RefusalCategory::HardPolicy,
                                1.0,
                                &reason,
                                RefusalFallbackAction::SameModelRetry,
                                same_model_retries_used,
                                None,
                            );
                            same_model_retry_pending = true;
                            continue;
                        }

                        same_model_retry_pending = false;
                        refused_groups.insert(attempt_group);
                        has_degraded = true;
                        active_slot = next_degradation_slot(
                            &self.targets,
                            &pool_candidates,
                            &self.refusal_fallback_targets,
                            &refused_groups,
                            &transport_failed_slots,
                            &request.model,
                        );
                        if let Some(next_slot) = active_slot {
                            let next_model = target_for(
                                &self.targets,
                                &self.refusal_fallback_targets,
                                next_slot,
                            )
                            .display_model(&request.model);
                            self.refusal_metrics
                                .model_degradations
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            record_refusal_event(
                                &self.pool_id,
                                &attempt_model,
                                Some(&next_model),
                                RefusalCategory::HardPolicy,
                                1.0,
                                &reason,
                                RefusalFallbackAction::DegradeToModel,
                                same_model_retries_used,
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        same_model_retry_pending = false;
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                            any_rate_limited = true;
                        }
                        if !is_transient_error(&err) {
                            all_transient_retryable = false;
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        match slot {
                            CandidateSlot::Pool(idx) => {
                                transport_failed_slots.insert((false, idx));
                                failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                            }
                            CandidateSlot::RefusalExtra(idx) => {
                                transport_failed_slots.insert((true, idx));
                            }
                        }
                        failures.push(format!("{}: {err}", target.provider.provider_id()));

                        if has_degraded {
                            active_slot = next_degradation_slot(
                                &self.targets,
                                &pool_candidates,
                                &self.refusal_fallback_targets,
                                &refused_groups,
                                &transport_failed_slots,
                                &request.model,
                            );
                        } else {
                            pool_cursor += 1;
                            active_slot = pool_candidates
                                .get(pool_cursor)
                                .copied()
                                .map(CandidateSlot::Pool);
                        }
                    }
                }
            }

            if all_transient_retryable
                && !failed_indices.is_empty()
                && last_hard_policy_err.is_none()
                && retry_attempt < self.rate_limit_max_retries
            {
                let delay = self.rate_limit_backoff_for(retry_attempt);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    reason = if any_rate_limited {
                        "429"
                    } else {
                        "transient_5xx_or_network"
                    },
                    "transient_backoff: retrying stream() after transient upstream failure"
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

            if let Some(err) = last_hard_policy_err {
                self.refusal_metrics
                    .exhausted_errors
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Err(CoreError::Model(format!("{REFUSAL_EXHAUSTED_TAG} {err}")));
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

#[allow(clippy::too_many_arguments)]
async fn run_stream_refusal_coordinator(
    ctx: StreamRecoveryContext,
    request: LlmRequest,
    mut active_slot: CandidateSlot,
    mut inner_rx: LlmStream,
    first_chunk: LlmStreamChunk,
    mut refused_groups: HashSet<String>,
    mut transport_failed_slots: HashSet<(bool, usize)>,
    mut has_degraded: bool,
    mut same_model_retries_used: u32,
    mut transient_retries_used: u32,
    tx: mpsc::Sender<CoreResult<LlmStreamChunk>>,
) {
    let mut pending_item: Option<CoreResult<LlmStreamChunk>> = Some(Ok(first_chunk));
    let mut emitted_any_preview = false;
    let mut last_refusal_resp: Option<LlmResponse> = None;
    let mut last_refusal_emitted_as_current = false;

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
                let judge_pair =
                    resolve_judge(ctx.refusal_judge.as_ref(), &ctx.policy, &request.model);
                let judge_arg = judge_pair.as_ref().map(|(p, m)| (*p, m.as_str()));
                let verdict = evaluate_response_refusal(
                    &ctx.policy,
                    &resp,
                    judge_arg,
                    Some(&ctx.refusal_metrics),
                )
                .await;

                match verdict {
                    RefusalVerdict::Normal { .. } => {
                        ctx.record_pool_success(active_slot);
                        ctx.rate_limit_tracker.observe_success();
                        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                        return;
                    }
                    RefusalVerdict::Refusal {
                        category,
                        confidence,
                        reason,
                    } => {
                        ctx.refusal_metrics
                            .detections
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let active_target =
                            target_for(&ctx.targets, &ctx.refusal_extras, active_slot);
                        let from_model = active_target.display_model(&request.model);
                        let from_group = active_target.resolved_model_group_key(&request.model);
                        let discarded_usage = Some(resp.usage);
                        last_refusal_resp = Some(resp);
                        last_refusal_emitted_as_current = emitted_any_preview;

                        let can_retry_same = !has_degraded
                            && same_model_retries_used < ctx.policy.same_model_retries
                            && (category != RefusalCategory::HardPolicy
                                || ctx.policy.retry_hard_refusal);

                        if can_retry_same {
                            same_model_retries_used += 1;
                            ctx.refusal_metrics
                                .same_model_retries
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let reset_msg = format!(
                                "Refusal detected on {from_model}; retrying same model (attempt {same_model_retries_used})"
                            );
                            record_refusal_event(
                                &ctx.pool_id,
                                &from_model,
                                Some(&from_model),
                                category,
                                confidence,
                                &reason,
                                RefusalFallbackAction::SameModelRetry,
                                same_model_retries_used,
                                discarded_usage,
                            );
                            if emitted_any_preview {
                                emitted_any_preview = false;
                                last_refusal_emitted_as_current = false;
                                if tx
                                    .send(Ok(LlmStreamChunk::Reset { reason: reset_msg }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            let mut retry_req =
                                FailoverProviderPool::prepare_request(&request, active_target);
                            apply_retry_temperature(
                                &mut retry_req,
                                ctx.policy.retry_temperature_bump,
                            );
                            match open_stream_first_chunk(&active_target.provider, retry_req).await
                            {
                                Ok((next_rx, next_first)) => {
                                    inner_rx = next_rx;
                                    pending_item = Some(Ok(next_first));
                                    continue;
                                }
                                Err(retry_err) => {
                                    if !is_content_policy_error(&retry_err)
                                        && ctx.should_failover_transport(&retry_err)
                                    {
                                        if is_rate_limit_error(&retry_err) {
                                            ctx.rate_limit_tracker.observe_429();
                                        }
                                        ctx.record_pool_transport_failure(
                                            active_slot,
                                            is_hard_auth_or_quota_tier_error(&retry_err),
                                        );
                                    }
                                    // Same-model retry failed; fall through to cross-model degradation below.
                                }
                            }
                        }

                        // Degrade to next distinct model group without cooling down `active_slot`.
                        refused_groups.insert(from_group);
                        has_degraded = true;
                        match open_next_degraded_stream(
                            &ctx,
                            &request,
                            &from_model,
                            category,
                            confidence,
                            &reason,
                            same_model_retries_used,
                            discarded_usage,
                            &mut refused_groups,
                            &mut transport_failed_slots,
                            &mut emitted_any_preview,
                            &mut last_refusal_emitted_as_current,
                            &tx,
                        )
                        .await
                        {
                            DegradeStreamOutcome::Opened {
                                slot,
                                stream,
                                first_chunk,
                            } => {
                                active_slot = slot;
                                inner_rx = stream;
                                pending_item = Some(Ok(*first_chunk));
                                continue;
                            }
                            DegradeStreamOutcome::ConsumerClosed => return,
                            DegradeStreamOutcome::Exhausted => {
                                finalize_stream_exhaustion(
                                    &ctx,
                                    &from_model,
                                    category,
                                    confidence,
                                    &reason,
                                    same_model_retries_used,
                                    last_refusal_resp,
                                    last_refusal_emitted_as_current,
                                    &tx,
                                )
                                .await;
                                return;
                            }
                        }
                    }
                }
            }
            Ok(chunk) => {
                emitted_any_preview = !matches!(chunk, LlmStreamChunk::Reset { .. });
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }
            Err(err) if is_content_policy_error(&err) => {
                // Mid-stream or terminal HTTP-200 ContentFilter from ContentPolicyFilterProvider:
                // treat as HardPolicy refusal and degrade cleanly without cooling down the node.
                ctx.refusal_metrics
                    .detections
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let active_target = target_for(&ctx.targets, &ctx.refusal_extras, active_slot);
                let from_model = active_target.display_model(&request.model);
                let from_group = active_target.resolved_model_group_key(&request.model);
                let reason = err.to_string();
                refused_groups.insert(from_group);
                has_degraded = true;

                match open_next_degraded_stream(
                    &ctx,
                    &request,
                    &from_model,
                    RefusalCategory::HardPolicy,
                    1.0,
                    &reason,
                    same_model_retries_used,
                    None,
                    &mut refused_groups,
                    &mut transport_failed_slots,
                    &mut emitted_any_preview,
                    &mut last_refusal_emitted_as_current,
                    &tx,
                )
                .await
                {
                    DegradeStreamOutcome::Opened {
                        slot,
                        stream,
                        first_chunk,
                    } => {
                        active_slot = slot;
                        inner_rx = stream;
                        pending_item = Some(Ok(*first_chunk));
                        continue;
                    }
                    DegradeStreamOutcome::ConsumerClosed => return,
                    DegradeStreamOutcome::Exhausted => {
                        finalize_stream_exhaustion(
                            &ctx,
                            &from_model,
                            RefusalCategory::HardPolicy,
                            1.0,
                            &reason,
                            same_model_retries_used,
                            last_refusal_resp,
                            last_refusal_emitted_as_current,
                            &tx,
                        )
                        .await;
                        return;
                    }
                }
            }
            Err(err) => {
                let is_rl = is_rate_limit_error(&err);
                if is_rl {
                    ctx.rate_limit_tracker.observe_429();
                }
                if is_transient_error(&err) && transient_retries_used < ctx.rate_limit_max_retries {
                    let mut current_err = err;
                    let mut current_is_rl = is_rl;
                    let mut recovered: Option<(LlmStream, LlmStreamChunk)> = None;
                    while transient_retries_used < ctx.rate_limit_max_retries {
                        let retry_after = crate::error::parse_retry_after_hint(&current_err);
                        let delay = crate::failover_stream_retry::compute_transient_backoff_delay(
                            &ctx.rate_limit_tracker,
                            &ctx.backoff_seq,
                            ctx.rate_limit_initial_backoff,
                            ctx.rate_limit_max_backoff,
                            transient_retries_used,
                            retry_after,
                            current_is_rl,
                        );
                        transient_retries_used += 1;
                        tracing::warn!(
                            pool = %ctx.pool_id,
                            retry = transient_retries_used,
                            max_retries = ctx.rate_limit_max_retries,
                            delay_ms = delay.as_millis() as u64,
                            error = %current_err,
                            "mid_stream_transient_retry(refusal): resetting interrupted stream and retrying"
                        );
                        if !crate::failover_stream_retry::sleep_cancelable(delay, &tx).await {
                            return;
                        }
                        if emitted_any_preview {
                            emitted_any_preview = false;
                            last_refusal_emitted_as_current = false;
                            let reset_reason = format!(
                                "Mid-stream transient error (retry {transient_retries_used}/{}); restarting stream cleanly",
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
                        let active_target =
                            target_for(&ctx.targets, &ctx.refusal_extras, active_slot);
                        let retry_req =
                            FailoverProviderPool::prepare_request(&request, active_target);
                        let reopen = tokio::select! {
                            biased;
                            _ = tx.closed() => return,
                            res = open_stream_first_chunk(&active_target.provider, retry_req) => res,
                        };
                        match reopen {
                            Ok((next_rx, next_first)) => {
                                ctx.record_pool_success(active_slot);
                                ctx.rate_limit_tracker.observe_success();
                                recovered = Some((next_rx, next_first));
                                break;
                            }
                            Err(next_err) => {
                                current_is_rl = is_rate_limit_error(&next_err);
                                if current_is_rl {
                                    ctx.rate_limit_tracker.observe_429();
                                }
                                let still_transient = is_transient_error(&next_err);
                                current_err = next_err;
                                if !still_transient {
                                    break;
                                }
                            }
                        }
                    }
                    if let Some((next_rx, next_first)) = recovered {
                        inner_rx = next_rx;
                        pending_item = Some(Ok(next_first));
                        continue;
                    }
                    let _ = tx.send(Err(current_err)).await;
                    return;
                }
                let _ = tx.send(Err(err)).await;
                return;
            }
        }
    }
}

async fn open_stream_first_chunk(
    provider: &Arc<dyn LlmProvider>,
    req: LlmRequest,
) -> CoreResult<(LlmStream, LlmStreamChunk)> {
    let mut rx = provider.stream(req).await?;
    match rx.recv().await {
        Some(Ok(first)) => Ok((rx, first)),
        Some(Err(err)) => Err(err),
        None => Err(CoreError::Model(format!(
            "[transient:network] {}: stream closed immediately before emitting any chunk",
            provider.provider_id()
        ))),
    }
}

enum DegradeStreamOutcome {
    Opened {
        slot: CandidateSlot,
        stream: LlmStream,
        first_chunk: Box<LlmStreamChunk>,
    },
    Exhausted,
    ConsumerClosed,
}

#[allow(clippy::too_many_arguments)]
async fn open_next_degraded_stream(
    ctx: &StreamRecoveryContext,
    request: &LlmRequest,
    from_model: &str,
    category: RefusalCategory,
    confidence: f32,
    reason: &str,
    same_model_retries_used: u32,
    discarded_usage: Option<TokenUsage>,
    refused_groups: &mut HashSet<String>,
    transport_failed_slots: &mut HashSet<(bool, usize)>,
    emitted_any_preview: &mut bool,
    last_refusal_emitted_as_current: &mut bool,
    tx: &mpsc::Sender<CoreResult<LlmStreamChunk>>,
) -> DegradeStreamOutcome {
    while let Some(next_slot) = next_degradation_slot(
        &ctx.targets,
        &ctx.pool_candidates,
        &ctx.refusal_extras,
        refused_groups,
        transport_failed_slots,
        &request.model,
    ) {
        let next_target = target_for(&ctx.targets, &ctx.refusal_extras, next_slot);
        let next_model = next_target.display_model(&request.model);
        let next_group = next_target.resolved_model_group_key(&request.model);

        ctx.refusal_metrics
            .model_degradations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        record_refusal_event(
            &ctx.pool_id,
            from_model,
            Some(&next_model),
            category,
            confidence,
            reason,
            RefusalFallbackAction::DegradeToModel,
            same_model_retries_used,
            discarded_usage,
        );
        if *emitted_any_preview {
            *emitted_any_preview = false;
            *last_refusal_emitted_as_current = false;
            let reset_msg =
                format!("Refusal detected on {from_model}; degrading to {next_model}");
            if tx
                .send(Ok(LlmStreamChunk::Reset { reason: reset_msg }))
                .await
                .is_err()
            {
                return DegradeStreamOutcome::ConsumerClosed;
            }
        }

        let next_req = FailoverProviderPool::prepare_request(request, next_target);
        match open_stream_first_chunk(&next_target.provider, next_req).await {
            Ok((stream, first_chunk)) => {
                ctx.record_pool_success(next_slot);
                return DegradeStreamOutcome::Opened {
                    slot: next_slot,
                    stream,
                    first_chunk: Box::new(first_chunk),
                };
            }
            Err(err) if is_content_policy_error(&err) => {
                ctx.refusal_metrics
                    .detections
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                refused_groups.insert(next_group);
            }
            Err(err) => {
                if is_rate_limit_error(&err) {
                    ctx.rate_limit_tracker.observe_429();
                }
                if ctx.should_failover_transport(&err) {
                    ctx.record_pool_transport_failure(
                        next_slot,
                        is_hard_auth_or_quota_tier_error(&err),
                    );
                }
                match next_slot {
                    CandidateSlot::Pool(i) => {
                        transport_failed_slots.insert((false, i));
                    }
                    CandidateSlot::RefusalExtra(i) => {
                        transport_failed_slots.insert((true, i));
                    }
                }
            }
        }
    }
    DegradeStreamOutcome::Exhausted
}

#[allow(clippy::too_many_arguments)]
async fn finalize_stream_exhaustion(
    ctx: &StreamRecoveryContext,
    from_model: &str,
    category: RefusalCategory,
    confidence: f32,
    reason: &str,
    same_model_retries_used: u32,
    last_refusal_resp: Option<LlmResponse>,
    last_refusal_emitted_as_current: bool,
    tx: &mpsc::Sender<CoreResult<LlmStreamChunk>>,
) {
    if let Some(resp) = last_refusal_resp {
        match ctx.policy.on_exhausted {
            RefusalExhaustedAction::ReturnLast => {
                ctx.refusal_metrics
                    .exhausted_return_last
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                record_refusal_event(
                    &ctx.pool_id,
                    from_model,
                    None,
                    category,
                    confidence,
                    reason,
                    RefusalFallbackAction::ExhaustedReturnLast,
                    same_model_retries_used,
                    Some(resp.usage),
                );
                if !last_refusal_emitted_as_current && !resp.content.is_empty() {
                    let _ = tx
                        .send(Ok(LlmStreamChunk::TextDelta(resp.content.clone())))
                        .await;
                }
                let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                return;
            }
            RefusalExhaustedAction::Error => {
                ctx.refusal_metrics
                    .exhausted_errors
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                record_refusal_event(
                    &ctx.pool_id,
                    from_model,
                    None,
                    category,
                    confidence,
                    reason,
                    RefusalFallbackAction::ExhaustedError,
                    same_model_retries_used,
                    Some(resp.usage),
                );
                let _ = tx
                    .send(Err(CoreError::Model(format!(
                        "{REFUSAL_EXHAUSTED_TAG} all candidate models in pool '{}' refused ({}): {reason}",
                        ctx.pool_id,
                        category.as_str()
                    ))))
                    .await;
                return;
            }
        }
    }

    ctx.refusal_metrics
        .exhausted_errors
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    record_refusal_event(
        &ctx.pool_id,
        from_model,
        None,
        category,
        confidence,
        reason,
        RefusalFallbackAction::ExhaustedError,
        same_model_retries_used,
        None,
    );
    let _ = tx
        .send(Err(CoreError::Model(format!(
            "{REFUSAL_EXHAUSTED_TAG} all candidate models in pool '{}' refused ({}): {reason}",
            ctx.pool_id,
            category.as_str()
        ))))
        .await;
}
