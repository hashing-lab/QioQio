use anyhow::{Result, anyhow};
use qioqio_core::{
    AgentId, AgentRunOutcome, CoreError, EventEnvelope, EventPayload, ExecutorKind, HookStage,
};
use qioqio_sandbox::BlockedNetEvent;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::i18n::{TextKey, tr};
use crate::interactive::clipboard_notify::{format_osc9_and_bell, should_notify_idle};
use crate::interactive::controller::{
    ActiveTurn, ActorMessage, ActorState, ControllerCommand, ControllerEvent, ProxyObserverRx,
};
use crate::interactive::distill::extract_latest_verified_recovery;
use crate::interactive::history::{
    RollbackResult, RunUiState, compute_lineage_metrics, rollback_session_tree,
    sync_history_after_turn,
};
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, InterceptionKind, extract_target_host,
    handle_net_interception_choice, persist_allowed_domain,
};
use crate::interactive::session_repair::{self, HealState};
use crate::interactive::slash::{SlashCommand, SlashOutcome};
use crate::interactive::stream_session::SessionObservation;

impl ActorState {
    /// Records the effective prompt and pre-turn event-log head of a freshly spawned turn,
    /// feeding the self-heal re-drive and policy-repair rollback paths.
    pub(super) async fn capture_turn_spawn_state(&mut self, effective_prompt: &str) {
        self.maybe_compact_before_turn(effective_prompt).await;
        self.last_turn_prompt = Some(effective_prompt.to_owned());
        self.pre_turn_head = self.base_ctx.event_log.head().await.ok().flatten();
    }

    /// Classifies a failed turn's error and arms the matching recovery path: a quota
    /// failure arms the self-heal retry cycle; consecutive content-policy failures emit
    /// the repair-rollback confirmation prompt.
    pub(super) fn handle_turn_failure_recovery(&mut self, err: &anyhow::Error) {
        match session_repair::classify_turn_failure(err) {
            session_repair::TurnFailureClass::RateLimit => {
                self.consecutive_policy_failures = 0;
                // Hosted Desktop / Multi-Agent Room sessions manage turn lifecycle and retries
                // explicitly at the UI/room layer; arming an unattached background self-heal
                // timer emits orphaned `HostedTurnFinished` events between turns that later
                // collide with the next `ActorMessage::HostedPrompt`.
                if self.scenario_switch.hosted_state().is_some()
                    || !session_repair::self_heal_enabled(&self.user_aux)
                {
                    return;
                }
                let Some(prompt) = self.last_turn_prompt.clone() else {
                    return;
                };
                let interval = session_repair::self_heal_interval(&self.user_aux);
                let attempts = self.heal.as_ref().map_or(0, |h| h.attempts);
                self.heal = Some(HealState::new(
                    prompt,
                    self.pre_turn_head.clone(),
                    interval,
                ));
                let secs = interval.as_secs();
                let notice = if attempts == 0 {
                    tr(self.locale, TextKey::SelfHealArmedFmt).replace("{secs}", &secs.to_string())
                } else {
                    tr(self.locale, TextKey::SelfHealRearmedFmt)
                        .replace("{secs}", &secs.to_string())
                        .replace("{n}", &attempts.to_string())
                };
                self.emit(ControllerEvent::SystemNotice(notice));
            }
            session_repair::TurnFailureClass::ContentPolicy => {
                let streak_starting = self.consecutive_policy_failures == 0;
                self.consecutive_policy_failures = self.consecutive_policy_failures.saturating_add(1);
                if streak_starting {
                    // Pin the rollback target at the start of the streak so a repair drops
                    // every poisoned input of the failing run, not just the latest turn.
                    self.policy_streak_target = self.pre_turn_head.clone();
                }
                if self.consecutive_policy_failures < session_repair::POLICY_FAILURE_THRESHOLD {
                    return;
                }
                let Some(target) = self
                    .policy_streak_target
                    .as_ref()
                    .or(self.pre_turn_head.as_ref())
                else {
                    return;
                };
                self.emit(ControllerEvent::RepairConfirmRequested(
                    session_repair::PendingRepair {
                        failures: self.consecutive_policy_failures,
                        target_event_id: target.to_string(),
                    },
                ));
            }
            session_repair::TurnFailureClass::Other => {
                self.consecutive_policy_failures = 0;
                self.policy_streak_target = None;
            }
        }
    }

    /// Rolls the conversation back to `target` (conversation only — workspace files are
    /// never touched) and updates metrics/history handles. `None` rolls back to the very
    /// beginning (empty log head / empty history) for streaks starting on the first turn.
    pub(super) async fn rollback_conversation_to(
        &mut self,
        target: Option<&qioqio_core::EventId>,
    ) -> anyhow::Result<RollbackResult> {
        let res = match target {
            None => {
                self.base_ctx.event_log.set_head(None).await?;
                *self.history_plugin.history_handle().write().await = Vec::new();
                let metrics = compute_lineage_metrics(
                    &[],
                    &self.profile.scenario.id,
                    &self.effective_default_role,
                    &self.default_model,
                );
                RollbackResult {
                    // The log has no events left; surface the cleared state as a fresh head.
                    target_id: qioqio_core::EventId::from_string("<session-start>".to_owned()),
                    entries: Vec::new(),
                    metrics,
                }
            }
            Some(target) => {
                rollback_session_tree(
                    self.base_ctx.session.as_ref(),
                    &self.history_plugin.history_handle(),
                    target.as_str(),
                    &self.profile.scenario.id,
                    &self.effective_default_role,
                    &self.default_model,
                )
                .await?
            }
        };
        self.acp_needs_session_reset = true;
        Ok(res)
    }

    /// Handles the user's answer to the content-policy repair prompt.
    pub(super) async fn handle_resolve_repair(&mut self, accept: bool) {
        let failures = self.consecutive_policy_failures;
        if accept {
            // `None` streak target means the failing streak began on the session's first
            // turn: rolling back to the very beginning (empty head) is the repair.
            let target = self.policy_streak_target.take();
            match self.rollback_conversation_to(target.as_ref()).await {
                Ok(res) => {
                    self.metrics = res.metrics.clone();
                    self.sync_metrics_snapshot();
                    self.consecutive_policy_failures = 0;
                    self.policy_streak_target = None;
                    self.emit(ControllerEvent::HistoryReplaced(res.entries.clone()));
                    self.emit(ControllerEvent::MetricsUpdated(res.metrics.clone()));
                    let files_note = tr(self.locale, TextKey::RepairDoneFmt)
                        .replace("{event}", res.target_id.as_str());
                    self.emit(ControllerEvent::SystemNotice(files_note));
                }
                Err(err) => {
                    self.emit(ControllerEvent::ErrorNotice(format!(
                        "repair rollback failed: {err}"
                    )));
                }
            }
        } else {
            self.emit(ControllerEvent::SystemNotice(
                tr(self.locale, TextKey::RepairDeclined)
                    .replace("{n}", &failures.to_string()),
            ));
        }
    }

    pub(super) async fn handle_blocked_net_event(&mut self, ev: BlockedNetEvent) {
        let _ = self
            .base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string(self.effective_default_role.clone()),
                ExecutorKind::Native,
                EventPayload::HookDecision {
                    stage: HookStage::WrapToolCall,
                    plugin_id: "scoped_net_proxy".to_owned(),
                    decision: "block".to_owned(),
                    reason: Some(format!("{} ({})", ev.target, ev.reason)),
                },
            ))
            .await;
        let banner = InterceptionBanner::from_net_event(&ev.target, &ev.reason);
        self.emit(ControllerEvent::InterceptionRequested(banner));
    }

    pub(super) async fn drain_net_interceptions(&mut self, proxy_reg_rx: &mut ProxyObserverRx) {
        while let Ok((p, rx)) = proxy_reg_rx.try_recv() {
            self.active_proxy = Some(p);
            self.active_proxy_rx = Some(rx);
        }
        loop {
            let next_ev = match self.active_proxy_rx.as_mut() {
                Some(rx) => match rx.try_recv() {
                    Ok(ev) => Some(ev),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(broadcast::error::TryRecvError::Empty) => None,
                    Err(broadcast::error::TryRecvError::Closed) => {
                        self.active_proxy_rx = None;
                        None
                    }
                },
                None => None,
            };
            let Some(ev) = next_ev else { break };
            self.handle_blocked_net_event(ev).await;
        }
    }

    pub(super) fn maybe_emit_m10_interception(&mut self, env: &EventEnvelope) {
        let EventPayload::HookDecision {
            plugin_id,
            decision,
            reason,
            ..
        } = &env.payload
        else {
            return;
        };
        if plugin_id == "scoped_net_proxy"
            || !matches!(decision.as_str(), "block" | "safety_violation")
        {
            return;
        }
        let reason_str = reason.clone().unwrap_or_else(|| decision.clone());
        let key = (plugin_id.clone(), reason_str.clone());
        if self.last_m10_block.as_ref() == Some(&key) {
            return;
        }
        self.last_m10_block = Some(key);
        self.emit(ControllerEvent::InterceptionRequested(
            InterceptionBanner::from_m10_block(plugin_id, &reason_str),
        ));
    }

    pub(super) async fn resolve_interception_choice(
        &mut self,
        banner: InterceptionBanner,
        choice: InterceptionChoice,
    ) -> Result<String> {
        if banner.kind == InterceptionKind::M10Policy {
            let _ = self
                .base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(self.effective_default_role.clone()),
                    ExecutorKind::Native,
                    EventPayload::HookDecision {
                        stage: HookStage::WrapToolCall,
                        plugin_id: banner.target.clone(),
                        decision: choice.audit_decision().to_owned(),
                        reason: Some("M10 policy remains enforced (no bypass)".to_owned()),
                    },
                ))
                .await;
            return Ok(tr(self.locale, TextKey::InterceptionM10AckFmt)
                .replace("{target}", &banner.target));
        }

        if choice == InterceptionChoice::KeepBlocked {
            let _ = self
                .base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(self.effective_default_role.clone()),
                    ExecutorKind::Native,
                    EventPayload::HookDecision {
                        stage: HookStage::WrapToolCall,
                        plugin_id: "scoped_net_proxy".to_owned(),
                        decision: choice.audit_decision().to_owned(),
                        reason: Some(banner.target.clone()),
                    },
                ))
                .await;
            return Ok(tr(self.locale, TextKey::InterceptionKeptBlockedFmt)
                .replace("{target}", &banner.target));
        }

        let host = extract_target_host(&banner.target).map_err(|_| {
            anyhow!(
                "{}",
                tr(self.locale, TextKey::InterceptionRejectedDomainErr)
                    .replace("{target}", &banner.target)
            )
        })?;
        let proxy_opt = match &self.active_proxy {
            Some(p) => Some(p.clone()),
            None => self
                .persistent_sandbox
                .current_handle(&self.session_id)
                .await
                .and_then(|h| self.proxy_source.proxy_for_handle(&h.id)),
        };
        if let Some(proxy) = proxy_opt {
            handle_net_interception_choice(&proxy, &banner.target, choice).await?;
        }
        if choice == InterceptionChoice::AllowSession {
            if !self
                .profile
                .safety
                .allowed_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&host))
            {
                self.profile.safety.allowed_domains.push(host.clone());
            }
            if let Some(rp) = &self.runtime_policy {
                rp.sync_profile(self.profile.clone());
            }
            persist_allowed_domain(
                &self.qioqio_home,
                &self.workdir,
                self.active_scope,
                self.persist_user_config,
                &host,
            )?;
            if self
                .persistent_sandbox
                .current_handle(&self.session_id)
                .await
                .is_none()
            {
                self.rebuild_runtime_handles(false, true, false, false, false)
                    .await?;
            }
            self.emit_settings_synced();
        }
        let _ = self
            .base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string(self.effective_default_role.clone()),
                ExecutorKind::Native,
                EventPayload::HookDecision {
                    stage: HookStage::WrapToolCall,
                    plugin_id: "scoped_net_proxy".to_owned(),
                    decision: choice.audit_decision().to_owned(),
                    reason: Some(format!("host={host}")),
                },
            ))
            .await;
        let fmt_key = match choice {
            InterceptionChoice::AllowOnce => TextKey::InterceptionAllowedOnceFmt,
            InterceptionChoice::AllowSession => TextKey::InterceptionAllowedSessionFmt,
            InterceptionChoice::KeepBlocked => TextKey::InterceptionKeptBlockedFmt,
        };
        Ok(tr(self.locale, fmt_key).replace("{host}", &host))
    }

    pub(super) fn handle_turn_verified_m5(&mut self, lineage: &[EventEnvelope], verified: bool) {
        self.last_turn_verified = Some(verified);
        if !verified || !self.profile.evolution.distill_on_verified_recovery {
            return;
        }
        let latest_turn_slice = lineage
            .iter()
            .rposition(|ev| matches!(ev.payload, EventPayload::UserInput { .. }))
            .map(|idx| &lineage[idx..])
            .unwrap_or(&[]);
        if extract_latest_verified_recovery(latest_turn_slice, Some(true)).is_some() {
            self.emit(ControllerEvent::SystemNotice(
                tr(self.locale, TextKey::DistillRecoveryToast).to_owned(),
            ));
        }
    }
}

async fn recv_proxy_blocked(
    rx_opt: &mut Option<broadcast::Receiver<BlockedNetEvent>>,
) -> Option<BlockedNetEvent> {
    let Some(rx) = rx_opt.as_mut() else {
        return std::future::pending().await;
    };
    loop {
        match rx.recv().await {
            Ok(ev) => return Some(ev),
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                *rx_opt = None;
                return None;
            }
        }
    }
}

pub(super) async fn run_actor(
    mut state: ActorState,
    mut actor_rx: mpsc::UnboundedReceiver<ActorMessage>,
    mut obs_rx: mpsc::UnboundedReceiver<SessionObservation>,
    mut hitl_state_rx: mpsc::UnboundedReceiver<bool>,
    mut proxy_reg_rx: ProxyObserverRx,
    mut scenario_rx: mpsc::UnboundedReceiver<crate::policy::ScenarioSwitchEvent>,
) {
    let mut active_turn: Option<ActiveTurn> = None;
    loop {
        if let Some(active) = active_turn.as_mut() {
            tokio::select! {
                biased;
                maybe_sc = scenario_rx.recv() => if let Some(ev) = maybe_sc {
                    state.handle_scenario_switch_event(ev);
                },
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs && state.handle_observation(env).await {
                    state.refresh_hud_from_blackboard().await;
                    state.emit_hud_updated();
                },
                maybe_proxy = proxy_reg_rx.recv() => if let Some((p, rx)) = maybe_proxy {
                    state.active_proxy = Some(p);
                    state.active_proxy_rx = Some(rx);
                },
                maybe_blk = recv_proxy_blocked(&mut state.active_proxy_rx) => if let Some(ev) = maybe_blk {
                    state.handle_blocked_net_event(ev).await;
                },
                maybe_hitl = hitl_state_rx.recv() => if let Some(awaiting) = maybe_hitl {
                    state.emit(ControllerEvent::StatusChanged(if awaiting { RunUiState::AwaitingApproval } else { RunUiState::Running }));
                },
                done = &mut active.done_rx => {
                    active_turn = None;
                    while let Ok(ev) = scenario_rx.try_recv() {
                        state.handle_scenario_switch_event(ev);
                    }
                    finish_active_turn(&mut state, &mut obs_rx, &mut proxy_reg_rx, done).await;
                },
                maybe_msg = actor_rx.recv() => match maybe_msg {
                    Some(msg) => if handle_actor_msg(&mut state, &mut active_turn, &mut obs_rx, &mut proxy_reg_rx, msg).await { break; },
                    None => break,
                }
            }
        } else {
            let heal_deadline = state.heal.as_ref().map(|h| h.retry_at);
            tokio::select! {
                biased;
                maybe_sc = scenario_rx.recv() => if let Some(ev) = maybe_sc {
                    state.handle_scenario_switch_event(ev);
                },
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs && state.handle_observation(env).await {
                    state.refresh_hud_from_blackboard().await;
                    state.emit_hud_updated();
                },
                maybe_proxy = proxy_reg_rx.recv() => if let Some((p, rx)) = maybe_proxy {
                    state.active_proxy = Some(p);
                    state.active_proxy_rx = Some(rx);
                },
                maybe_blk = recv_proxy_blocked(&mut state.active_proxy_rx) => if let Some(ev) = maybe_blk {
                    state.handle_blocked_net_event(ev).await;
                },
                _ = hitl_state_rx.recv() => {},
                maybe_msg = actor_rx.recv() => match maybe_msg {
                    Some(msg) => if handle_actor_msg(&mut state, &mut active_turn, &mut obs_rx, &mut proxy_reg_rx, msg).await { break; },
                    None => break,
                },
                _ = tokio::time::sleep_until(heal_deadline.map_or_else(
                    tokio::time::Instant::now,
                    tokio::time::Instant::from_std,
                )), if heal_deadline.is_some() => {
                    run_self_heal_retry(&mut state, &mut active_turn).await;
                }
            }
        }
    }

    state.drain_observed(&mut obs_rx).await;
    let _ = state.persist_cli_runtime();
    qioqio_tools::explicit_read_grants::clear_session_read_grants(&state.session_id);
    if let Err(err) = state.persistent_sandbox.teardown_session(true).await {
        state.emit(ControllerEvent::ErrorNotice(format!(
            "Sandbox teardown error: {err}"
        )));
    }
    if let Ok(mut lock_slot) = state.shared_write_lock.write()
        && let Some(lock) = lock_slot.take()
    {
        lock.release();
    }
    let _ = state.shutdown_tx.send(true);
    state.emit(ControllerEvent::ShutdownComplete);
}

async fn finish_active_turn(
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<SessionObservation>,
    proxy_reg_rx: &mut ProxyObserverRx,
    done: std::result::Result<Result<AgentRunOutcome>, oneshot::error::RecvError>,
) {
    let _ = state.lease_manager.revoke_all().await;
    state.drain_observed(obs_rx).await;
    state.drain_net_interceptions(proxy_reg_rx).await;
    // Persist any operator-approved mid-turn budget extensions/removals back into the live
    // profile so subsequent turns inherit the updated session limits instead of reverting.
    let live_budget = state.base_ctx.session.budget_limits().await;
    state.profile.safety.budget.max_steps = live_budget.max_steps;
    state.profile.safety.budget.max_tokens = live_budget.max_tokens;
    state.profile.safety.budget.max_wall_secs = live_budget.max_wall_secs;
    if let Err(err) = sync_history_after_turn(
        state.base_ctx.event_log.as_ref(),
        state.base_ctx.session.as_ref(),
        &state.history_plugin.history_handle(),
    )
    .await
    {
        state.emit(ControllerEvent::ErrorNotice(format!(
            "History sync failed: {err}"
        )));
    }
    let mut latest_lineage = Vec::new();
    if let Ok(head) = state.base_ctx.event_log.head().await {
        if let Some(hid) = &head
            && let Ok(lineage) = state.base_ctx.event_log.lineage(hid).await
        {
            state.metrics = compute_lineage_metrics(
                &lineage,
                &state.profile.scenario.id,
                &state.effective_default_role,
                &state.default_model,
            );
            latest_lineage = lineage;
        } else {
            state.metrics.head_event_id = None;
        }
        state.sync_metrics_snapshot();
    }
    let is_hosted = state.scenario_switch.hosted_state().is_some();
    // Hosted sessions (Desktop & Multi-Agent Room Host) explicitly drain any late steering
    // messages after receiving `HostedTurnFinished` and run a follow-up turn; only non-hosted
    // CLI runs clear leftover steering here.
    let leftover = if is_hosted {
        Vec::new()
    } else {
        state
            .base_ctx
            .session
            .drain_steering()
            .await
            .unwrap_or_default()
    };
    let (telemetry_verified, telemetry_steps) = match &done {
        Ok(Ok(outcome)) => (Some(outcome.verified), outcome.steps),
        _ => (None, 0),
    };
    let hosted_finish = is_hosted.then(|| {
        match &done {
            Ok(Ok(outcome)) => Ok(outcome.clone()),
            Ok(Err(err)) => Err(err.to_string()),
            Err(_) => Err("Turn task terminated unexpectedly.".to_owned()),
        }
    });
    match done {
        Ok(Ok(outcome)) => {
            // A completed turn (verified or not) ends any pending self-heal cycle and
            // resets the consecutive policy-failure streak.
            if state.heal.take().is_some() {
                state.emit(ControllerEvent::SystemNotice(
                    tr(state.locale, TextKey::SelfHealRecovered).to_owned(),
                ));
            }
            state.consecutive_policy_failures = 0;
            state.policy_streak_target = None;
            state.handle_turn_verified_m5(&latest_lineage, outcome.verified);
            if !outcome.verified {
                state.emit(ControllerEvent::SystemNotice(format!(
                    "Turn finished without verification: {:?}",
                    outcome.termination
                )));
            }
            if !leftover.is_empty() {
                state.emit(ControllerEvent::SystemNotice(format!(
                    "{} unconsumed steering message(s) cleared.",
                    leftover.len()
                )));
            }
        }
        Ok(Err(err)) => {
            state.last_turn_verified = Some(false);
            if matches!(err.downcast_ref::<CoreError>(), Some(CoreError::Cancelled)) {
                state.emit(ControllerEvent::SystemNotice("Turn cancelled.".to_owned()));
            } else {
                state.emit(ControllerEvent::ErrorNotice(err.to_string()));
                state.handle_turn_failure_recovery(&err);
            }
        }
        Err(_) => {
            state.last_turn_verified = Some(false);
            state.emit(ControllerEvent::ErrorNotice(
                "Turn task terminated unexpectedly.".to_owned(),
            ));
        }
    }
    state.capture_post_turn_snapshot().await;
    state.refresh_hud_from_blackboard().await;
    state.emit_hud_updated();
    if let Some(started) = state.turn_started_at.take() {
        let bell_on = state.user_aux.bell_on_idle.unwrap_or(true);
        if should_notify_idle(started.elapsed(), bell_on) {
            state.emit(ControllerEvent::NotifyIdle(format_osc9_and_bell(
                "qioqio-harness",
                tr(state.locale, TextKey::NotifyTurnDone),
            )));
        }
    }
    state.emit(ControllerEvent::MetricsUpdated(state.metrics.clone()));
    if let Some(finish) = hosted_finish {
        state.emit(ControllerEvent::HostedTurnFinished(finish));
    }
    state.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
    state.record_turn_skill_telemetry(telemetry_verified, telemetry_steps).await;
    state.maybe_emit_curate_hint().await;
}

pub(super) async fn cancel_and_drain(
    active_turn: &mut Option<ActiveTurn>,
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<SessionObservation>,
) {
    if let Some(active) = active_turn.take() {
        let _ = active.cancel_tx.send(true);
        let _ = active.done_rx.await;
        state.drain_observed(obs_rx).await;
    }
    state.heal = None;
    let _ = state.lease_manager.revoke_all().await;
}

/// Fires when the self-heal retry deadline elapses with no active turn: rolls the failed
/// turn's dangling events back (conversation only — files are never touched), then
/// re-drives the pending prompt. Re-arms on failure, so retries continue indefinitely
/// while `self_heal` stays enabled.
async fn run_self_heal_retry(state: &mut ActorState, active_turn: &mut Option<ActiveTurn>) {
    let Some(mut heal) = state.heal.take() else {
        return;
    };
    if !session_repair::self_heal_enabled(&state.user_aux) {
        state.emit(ControllerEvent::SystemNotice(
            tr(state.locale, TextKey::SelfHealCancelled).to_owned(),
        ));
        return;
    }
    if active_turn.is_some() {
        // A turn is running again (e.g. steering spawned one); keep the heal armed for
        // the next idle window.
        state.heal = Some(heal);
        return;
    }

    // `None` rollback_target = the failed turn was the session's very first: clear the
    // head entirely so the retry does not duplicate the poisoned input. Always roll back
    // (conversation only — files are never touched).
    match state.rollback_conversation_to(heal.rollback_target.as_ref()).await {
        Ok(res) => {
            state.metrics = res.metrics.clone();
            state.sync_metrics_snapshot();
            state.emit(ControllerEvent::HistoryReplaced(res.entries));
            state.emit(ControllerEvent::MetricsUpdated(res.metrics));
        }
        Err(err) => {
            // Retry anyway: a duplicated UserInput is recoverable, a dropped
            // self-heal cycle is not.
            state.emit(ControllerEvent::ErrorNotice(format!(
                "self-heal rollback failed: {err}"
            )));
        }
    }

    let next_attempt = heal.attempts + 1;
    state.emit(ControllerEvent::SystemNotice(
        tr(state.locale, TextKey::SelfHealRetryFmt)
            .replace("{n}", &next_attempt.to_string()),
    ));
    let prompt = heal.prompt.clone();
    state.capture_turn_spawn_state(&prompt).await;
    heal.rearm(session_repair::self_heal_interval(&state.user_aux));
    state.heal = Some(heal);
    state.emit(ControllerEvent::StatusChanged(RunUiState::Running));
    *active_turn = Some(state.spawn_turn(prompt));
}

async fn handle_actor_msg(
    state: &mut ActorState,
    active_turn: &mut Option<ActiveTurn>,
    obs_rx: &mut mpsc::UnboundedReceiver<SessionObservation>,
    proxy_reg_rx: &mut ProxyObserverRx,
    msg: ActorMessage,
) -> bool {
    match msg {
        ActorMessage::HostedPrompt { prompt, metadata } => {
            state.heal = None;
            if active_turn.is_none() && state.scenario_switch.hosted_state().is_some() {
                state.capture_turn_spawn_state(&prompt).await;
                state.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                *active_turn = Some(state.spawn_turn_with_metadata(prompt, metadata));
            }
            false
        }
        ActorMessage::RollbackToHead { target, reply } => {
            let res = if active_turn.is_some() {
                Err(anyhow!(
                    "cannot rollback session while a turn is running; cancel the active turn first"
                ))
            } else {
                state.heal = None;
                match state.rollback_conversation_to(target.as_ref()).await {
                    Ok(res) => {
                        state.metrics = res.metrics.clone();
                        state.sync_metrics_snapshot();
                        state.last_turn_verified = None;
                        state.emit(ControllerEvent::HistoryReplaced(res.entries.clone()));
                        state.emit(ControllerEvent::MetricsUpdated(res.metrics.clone()));
                        Ok(res)
                    }
                    Err(err) => Err(err),
                }
            };
            let _ = reply.send(res);
            false
        }
        ActorMessage::Slash { cmd, reply } => {
            let res = match cmd {
                SlashCommand::Plan(arg) => {
                    state.execute_plan_slash(arg.as_deref(), active_turn).await
                }
                other => state.run_slash(other, active_turn.is_some()).await,
            };
            state.drain_observed(obs_rx).await;
            let _ = reply.send(res);
            false
        }
        ActorMessage::CompactStructured {
            target_tokens,
            keep_recent,
            request_id,
            reply,
        } => {
            let res = if active_turn.is_some() {
                Err(anyhow!(
                    "cannot compact context while a turn is running; wait for idle or cancel the active turn first"
                ))
            } else {
                state
                    .run_compact_structured(target_tokens, keep_recent, request_id)
                    .await
            };
            state.drain_observed(obs_rx).await;
            if matches!(&res, Ok(out) if out.compacted) {
                state.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
            }
            let _ = reply.send(res);
            false
        }
        ActorMessage::ResolveInterception {
            banner,
            choice,
            reply,
        } => {
            let res = state.resolve_interception_choice(banner, choice).await;
            state.drain_observed(obs_rx).await;
            let _ = reply.send(res);
            false
        }
        ActorMessage::Command(ControllerCommand::CancelTurn) => {
            if let Some(active) = active_turn {
                let _ = active.cancel_tx.send(true);
            }
            if state.heal.take().is_some() {
                state.emit(ControllerEvent::SystemNotice(
                    tr(state.locale, TextKey::SelfHealCancelled).to_owned(),
                ));
            }
            false
        }
        ActorMessage::Command(ControllerCommand::ResolveRepair { accept }) => {
            state.handle_resolve_repair(accept).await;
            false
        }
        ActorMessage::ReloadMcp { reply } => {
            if active_turn.is_some() {
                let _ = reply.send(Err(anyhow!(
                    "cannot reload MCP servers while a turn is active; wait for completion or cancel first"
                )));
                return false;
            }
            if let Some(old_mgr) = state.managed_mcp_manager.take() {
                let _ = old_mgr.shutdown_all().await;
            }
            if let Ok(mut reg) = state.tool_registry.write() {
                for name in state.managed_mcp_tools.drain(..) {
                    reg.unregister(&name);
                }
            }
            let conn = crate::wiring::mcp_loader::connect_managed_mcp_servers(
                &state.qioqio_home,
                &state.workdir,
                state.untrusted_repo,
                &state.tool_registry,
            )
            .await;
            let servers_n = conn.connected_servers.len();
            let tools_n = conn.registered_tools.len();
            let warns_n = conn.warnings.len();
            for w in &conn.warnings {
                state.emit(ControllerEvent::SystemNotice(format!("Warning: {w}")));
            }
            state.managed_mcp_manager = Some(conn.manager);
            state.managed_mcp_tools = conn.registered_tools;
            let summary = if warns_n > 0 {
                format!("Reloaded {servers_n} MCP server(s) ({tools_n} tools), {warns_n} warning(s)")
            } else {
                format!("Reloaded {servers_n} MCP server(s) ({tools_n} tools)")
            };
            state.emit(ControllerEvent::SystemNotice(summary.clone()));
            let _ = reply.send(Ok(summary));
            false
        }
        ActorMessage::Command(ControllerCommand::CycleMode) => {
            let next = state.interaction_mode.cycle_next();
            if let Err(err) = state
                .switch_interaction_mode(next, true, active_turn.is_some())
                .await
            {
                state.emit(ControllerEvent::ErrorNotice(err.to_string()));
            }
            false
        }
        ActorMessage::Command(ControllerCommand::SwitchMode(mode)) => {
            if let Err(err) = state
                .switch_interaction_mode(mode, true, active_turn.is_some())
                .await
            {
                state.emit(ControllerEvent::ErrorNotice(err.to_string()));
            }
            false
        }
        ActorMessage::Command(ControllerCommand::UndoTurn05) => {
            match state.execute_turn05_undo(active_turn.is_some()).await {
                Ok(SlashOutcome::Output(msg)) => state.emit(ControllerEvent::SystemNotice(msg)),
                Ok(_) => {}
                Err(err) => state.emit(ControllerEvent::ErrorNotice(err.to_string())),
            }
            false
        }
        ActorMessage::Command(ControllerCommand::FocusHud(target)) => {
            state.handle_focus_hud_command(target);
            false
        }
        ActorMessage::Command(ControllerCommand::Shutdown) => {
            cancel_and_drain(active_turn, state, obs_rx).await;
            if let Some(mgr) = state.managed_mcp_manager.take() {
                let _ = mgr.shutdown_all().await;
            }
            true
        }
        ActorMessage::Command(ControllerCommand::ResumeContinue) => {
            if state.allow_resume_continue && active_turn.is_none() {
                state.allow_resume_continue = false;
                state.capture_turn_spawn_state("").await;
                state.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                *active_turn = Some(state.spawn_turn(String::new()));
            }
            false
        }
        ActorMessage::Command(ControllerCommand::SubmitInput(raw)) => {
            state
                .handle_submit_input(active_turn, obs_rx, proxy_reg_rx, raw)
                .await
        }
    }
}
