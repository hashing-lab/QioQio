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
use crate::interactive::history::{RunUiState, compute_lineage_metrics, sync_history_after_turn};
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, InterceptionKind, extract_target_host,
    handle_net_interception_choice, persist_allowed_domain,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome};

impl ActorState {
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
    mut obs_rx: mpsc::UnboundedReceiver<EventEnvelope>,
    mut hitl_state_rx: mpsc::UnboundedReceiver<bool>,
    mut proxy_reg_rx: ProxyObserverRx,
) {
    let mut active_turn: Option<ActiveTurn> = None;
    loop {
        if let Some(active) = active_turn.as_mut() {
            tokio::select! {
                biased;
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs && state.handle_observed_event(env) {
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
                    finish_active_turn(&mut state, &mut obs_rx, &mut proxy_reg_rx, done).await;
                },
                maybe_msg = actor_rx.recv() => match maybe_msg {
                    Some(msg) => if handle_actor_msg(&mut state, &mut active_turn, &mut obs_rx, &mut proxy_reg_rx, msg).await { break; },
                    None => break,
                }
            }
        } else {
            tokio::select! {
                biased;
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs && state.handle_observed_event(env) {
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
                }
            }
        }
    }

    state.drain_observed(&mut obs_rx);
    if let Err(err) = state.persistent_sandbox.teardown_session(true).await {
        state.emit(ControllerEvent::ErrorNotice(format!(
            "Sandbox teardown error: {err}"
        )));
    }
    let _ = state.shutdown_tx.send(true);
    state.emit(ControllerEvent::ShutdownComplete);
}

async fn finish_active_turn(
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    proxy_reg_rx: &mut ProxyObserverRx,
    done: std::result::Result<Result<AgentRunOutcome>, oneshot::error::RecvError>,
) {
    let _ = state.lease_manager.revoke_all().await;
    state.drain_observed(obs_rx);
    state.drain_net_interceptions(proxy_reg_rx).await;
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
    let leftover = state
        .base_ctx
        .session
        .drain_steering()
        .await
        .unwrap_or_default();
    let (telemetry_verified, telemetry_steps) = match &done {
        Ok(Ok(outcome)) => (Some(outcome.verified), outcome.steps),
        _ => (None, 0),
    };
    match done {
        Ok(Ok(outcome)) => {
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
    state.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
    state.record_turn_skill_telemetry(telemetry_verified, telemetry_steps).await;
    state.maybe_emit_curate_hint().await;
}

pub(super) async fn cancel_and_drain(
    active_turn: &mut Option<ActiveTurn>,
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
) {
    if let Some(active) = active_turn.take() {
        let _ = active.cancel_tx.send(true);
        let _ = active.done_rx.await;
        state.drain_observed(obs_rx);
    }
    let _ = state.lease_manager.revoke_all().await;
}

async fn handle_actor_msg(
    state: &mut ActorState,
    active_turn: &mut Option<ActiveTurn>,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    proxy_reg_rx: &mut ProxyObserverRx,
    msg: ActorMessage,
) -> bool {
    match msg {
        ActorMessage::Slash { cmd, reply } => {
            let res = match cmd {
                SlashCommand::Plan(arg) => {
                    state.execute_plan_slash(arg.as_deref(), active_turn).await
                }
                other => state.run_slash(other, active_turn.is_some()).await,
            };
            state.drain_observed(obs_rx);
            let _ = reply.send(res);
            false
        }
        ActorMessage::ResolveInterception {
            banner,
            choice,
            reply,
        } => {
            let res = state.resolve_interception_choice(banner, choice).await;
            state.drain_observed(obs_rx);
            let _ = reply.send(res);
            false
        }
        ActorMessage::Command(ControllerCommand::CancelTurn) => {
            if let Some(active) = active_turn {
                let _ = active.cancel_tx.send(true);
            }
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
            true
        }
        ActorMessage::Command(ControllerCommand::SubmitInput(raw)) => {
            state
                .handle_submit_input(active_turn, obs_rx, proxy_reg_rx, raw)
                .await
        }
    }
}
