//! Native member execution runtime, shared M04 blackboard synchronization, and Lead M11 wiring.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use qioqio_core::{
    BlackboardEntry, BlackboardOp, BlackboardQuery, BlackboardStore, EventId, EventPayload,
    ExecutorKindTag, SteeringMessage,
};
use qioqio_daemon::local_session::{
    LocalSessionOutput, LocalWorkMode, RoomMemberSpec, RoomMemberState,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    PLUGIN_ID as M11_PLUGIN_ID, RoomMemberDispatcher, TeamRosterPreset,
};
use qioqio_profiles::ProfileConfig;
use qioqio_tools::SpawnSubagentTool;
use tokio::sync::{mpsc, watch};

use crate::interactive::backend_hook::{
    BackendActionResult, BackendHookContext, ControllerBackendHook, LiveBackendBinding, TeamPreset,
    TeamSwitchOutcome,
};
use crate::interactive::controller::{
    ActorMessage, ControllerEvent, InteractiveSessionController,
};
use crate::interactive::controller_spawn::spawn_hosted_controller;
use crate::interactive::file_picker::extract_and_expand_at_references;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::hosted_state::HostedSessionOptions;
use crate::interactive::live_backend_hook::LiveEngineBackendHook;
use crate::interactive::settings::parse_effort;

use super::RoomShared;
use super::member::{
    ActiveControlGuard, ActiveTurnControl, MemberRuntime, MemberSlot, RawTurnResult,
    outcome_to_raw, safe_member_dir_name,
};
use super::stream::{emit_observed_event_stream, encode_model_update};

pub(super) struct NativeMemberRuntime {
    pub(super) controller: InteractiveSessionController,
    pub(super) events: mpsc::UnboundedReceiver<ControllerEvent>,
    pub(super) hitl: mpsc::Receiver<HitlUiRequest>,
    pub(super) workdir: PathBuf,
    pub(super) generation: u64,
}

impl NativeMemberRuntime {
    pub(super) async fn shutdown(mut self) {
        self.hitl.close();
        while self.hitl.try_recv().is_ok() {}
        let sid = self.controller.session_id().clone();
        let _ = self.controller.shutdown().await;
        qioqio_tools::explicit_read_grants::clear_session_read_grants(&sid);
    }
}

pub(super) async fn execute_native_member_turn(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    turn_id: &str,
    composed_prompt: String,
) -> Result<RawTurnResult> {
    let effective_work_mode = if spec.read_only || shared.work_mode == LocalWorkMode::Plan {
        LocalWorkMode::Plan
    } else {
        shared.work_mode
    };
    let generation = slot.runtime_generation.load(Ordering::SeqCst);
    let mut rt_guard = slot.runtime.lock().await;

    let needs_spawn = match rt_guard.as_ref() {
        Some(MemberRuntime::Native(native)) => {
            native.workdir != effective_workdir || native.generation != generation
        }
        _ => true,
    };
    if needs_spawn {
        if let Some(old) = rt_guard.take() {
            old.shutdown().await;
        }
        let native = spawn_native_member(
            shared,
            spec,
            effective_workdir,
            effective_work_mode,
            generation,
        )
        .await?;
        *rt_guard = Some(MemberRuntime::Native(Box::new(native)));
    }

    let Some(MemberRuntime::Native(native)) = rt_guard.as_mut() else {
        bail!("native runtime disappeared unexpectedly");
    };

    sync_blackboard_into(
        shared.blackboard.as_ref(),
        native.controller.blackboard().as_ref(),
    )
    .await;

    let expanded = extract_and_expand_at_references(native.controller.workdir(), &composed_prompt);
    if !expanded.references.is_empty() {
        let paths: Vec<_> = expanded
            .references
            .iter()
            .map(|r| r.canonical_path.clone())
            .collect();
        qioqio_tools::explicit_read_grants::grant_session_read_paths(
            native.controller.session_id(),
            paths,
        );
    }

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    {
        let mut active = slot
            .active_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = Some(ActiveTurnControl {
            cancel_tx,
            native_controller: Some(native.controller.clone()),
            acp_steer_tx: None,
        });
    }
    let _control_guard = ActiveControlGuard::new(Arc::clone(slot));

    let redactor = native.controller.secret_redactor();
    native
        .controller
        .actor_tx
        .send(ActorMessage::HostedPrompt(
            redactor.redact_str(&expanded.expanded_prompt),
        ))
        .map_err(|_| anyhow!("member controller actor stopped"))?;

    let mut attempts: HashMap<EventId, u64> = HashMap::new();
    let mut cancelled = false;
    let mut last_state = RoomMemberState::Thinking;

    loop {
        tokio::select! {
            _ = cancel_rx.changed(), if !cancelled => {
                if *cancel_rx.borrow() {
                    cancelled = true;
                    let _ = native.controller.cancel_turn().await;
                }
            }
            req = native.hitl.recv() => {
                if let Some(req) = req
                    && !cancelled
                {
                    shared.handle_member_hitl(
                        req,
                        &spec.id,
                        &spec.handle,
                        turn_id,
                        effective_work_mode,
                    )?;
                }
            }
            ev = native.events.recv() => {
                let ev = ev.context("member controller event channel closed")?;
                match ev {
                    ControllerEvent::ModelStream { request_id, update } => {
                        if let Some((payload, is_text)) =
                            encode_model_update(&mut attempts, request_id, update)
                        {
                            if is_text && last_state != RoomMemberState::Streaming {
                                last_state = RoomMemberState::Streaming;
                                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                                    member_id: spec.id.clone(),
                                    handle: spec.handle.clone(),
                                    state: RoomMemberState::Streaming,
                                    active_tool: None,
                                    turn_id: Some(turn_id.to_owned()),
                                });
                            }
                            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                                member_id: spec.id.clone(),
                                turn_id: turn_id.to_owned(),
                                payload,
                            });
                        }
                    }
                    ControllerEvent::EventObserved(env) => {
                        if let EventPayload::BlackboardMutation {
                            ref key,
                            op,
                            ref author,
                            ..
                        } = env.payload
                        {
                            if op == BlackboardOp::Delete {
                                let _ = shared.blackboard.delete(key, author).await;
                            } else {
                                mirror_blackboard_key(
                                    native.controller.blackboard().as_ref(),
                                    shared.blackboard.as_ref(),
                                    key,
                                )
                                .await;
                            }
                        }
                        emit_observed_event_stream(
                            shared,
                            &spec.id,
                            &spec.handle,
                            turn_id,
                            env.payload,
                            &redactor,
                            &mut last_state,
                        );
                    }
                    ControllerEvent::HostedTurnFinished(result) => {
                        sync_blackboard_into(
                            native.controller.blackboard().as_ref(),
                            shared.blackboard.as_ref(),
                        )
                        .await;
                        if cancelled {
                            return Ok(RawTurnResult {
                                final_text: String::new(),
                                tokens_in: 0,
                                tokens_out: 0,
                                steps: 0,
                                cancelled: true,
                            });
                        }
                        let outcome = result.map_err(|msg| anyhow!("{msg}"))?;
                        return Ok(outcome_to_raw(outcome));
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn spawn_native_member(
    shared: &Arc<RoomShared>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    effective_work_mode: LocalWorkMode,
    generation: u64,
) -> Result<NativeMemberRuntime> {
    let member_dir = shared
        .session_dir
        .join("members")
        .join(safe_member_dir_name(&spec.id));
    fs::create_dir_all(&member_dir)
        .with_context(|| format!("create member dir '{}'", member_dir.display()))?;

    let mut cfg = shared.base_config.clone();
    cfg.workdir = effective_workdir.to_path_buf();
    cfg.session_dir = Some(member_dir.clone());
    cfg.resume = member_dir
        .join("events.jsonl")
        .is_file()
        .then(|| member_dir.join("events.jsonl"));
    cfg.initial_prompt = None;

    apply_member_profile_overrides(&mut cfg.profile, spec);
    let mut member_profiles = shared.profiles.clone();
    for prof in member_profiles.values_mut() {
        apply_member_profile_overrides(prof, spec);
    }

    let mut opts = shared.base_options.clone();
    if spec.is_lead
        && let Some(dispatcher) = shared.room_dispatcher.get()
    {
        opts.backend_hook = Arc::new(RoomLeadBackendHook {
            inner: LiveEngineBackendHook::new(),
            dispatcher: Arc::clone(dispatcher),
        });
    } else {
        opts.backend_hook = Arc::new(LiveEngineBackendHook::new());
    }

    let hosted = HostedSessionOptions {
        work_mode: effective_work_mode,
        previous_scenario: shared.previous_scenario.clone(),
        profiles: member_profiles,
        read_only_only: spec.read_only && shared.work_mode != LocalWorkMode::Plan,
    };

    let (controller, events, hitl) = spawn_hosted_controller(cfg, opts, hosted).await?;
    Ok(NativeMemberRuntime {
        controller,
        events,
        hitl,
        workdir: effective_workdir.to_path_buf(),
        generation,
    })
}

fn apply_member_profile_overrides(profile: &mut ProfileConfig, spec: &RoomMemberSpec) {
    if let Some(provider) = spec.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        profile.model.provider = provider.to_owned();
    }
    if let Some(model_id) = spec.model_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        profile.model.default_model = model_id.to_owned();
        for binding in profile.roles.values_mut() {
            if binding.model.is_some() {
                binding.model = Some(model_id.to_owned());
            }
        }
    }
    if let Some(effort_raw) = spec.effort.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(eff) = parse_effort(effort_raw)
    {
        profile.model.reasoning_effort = Some(eff);
    }

    let handle_role = spec.handle.trim().trim_start_matches('@').to_owned();
    if !handle_role.is_empty() {
        profile.scenario.default_role = handle_role.clone();
    }
    let role_prompt = spec
        .role_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    for role_key in ["worker", handle_role.as_str()] {
        if role_key.is_empty() {
            continue;
        }
        let binding = profile.roles.entry(role_key.to_owned()).or_default();
        binding.executor = ExecutorKindTag::Native;
        if let Some(m) = spec.model_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            binding.model = Some(m.to_owned());
        }
        if let Some(rp) = &role_prompt {
            binding.role_prompt = Some(rp.clone());
        }
    }

    if !profile
        .plugins
        .enabled
        .iter()
        .any(|p| p == "m04_state_blackboard")
    {
        profile.plugins.enabled.push("m04_state_blackboard".to_owned());
    }
    if spec.is_lead && !profile.plugins.enabled.iter().any(|p| p == M11_PLUGIN_ID) {
        profile.plugins.enabled.push(M11_PLUGIN_ID.to_owned());
    }
}

async fn sync_blackboard_into(src: &dyn BlackboardStore, dst: &dyn BlackboardStore) {
    let Ok(entries) = src
        .list(BlackboardQuery {
            top_k: 64,
            ..Default::default()
        })
        .await
    else {
        return;
    };
    for entry in entries {
        let should_copy = match dst.read(&entry.key).await {
            Ok(Some(existing)) => entry.updated_at > existing.updated_at,
            Ok(None) => true,
            Err(_) => false,
        };
        if should_copy {
            let mut copy = BlackboardEntry::new(
                entry.key,
                entry.layer,
                entry.kind,
                entry.value,
                entry.author,
            );
            copy.updated_at = entry.updated_at;
            let _ = dst.write(copy).await;
        }
    }
}

async fn mirror_blackboard_key(src: &dyn BlackboardStore, dst: &dyn BlackboardStore, key: &str) {
    if let Ok(Some(entry)) = src.read(key).await {
        let _ = dst.write(entry).await;
    }
}

/// Wrapper backend hook installed on Lead Native members to bind `RoomMemberDispatcher`
/// onto M11 and re-expose `spawn_subagent(..., isolation="shared"|"worktree")` cleanly.
struct RoomLeadBackendHook {
    inner: LiveEngineBackendHook,
    dispatcher: Arc<dyn RoomMemberDispatcher>,
}

#[async_trait]
impl ControllerBackendHook for RoomLeadBackendHook {
    fn bind_live_runtime(&self, binding: LiveBackendBinding) {
        if let Some(m11) = &binding.orchestrator {
            m11.set_room_dispatcher(Some(Arc::clone(&self.dispatcher)));
            if let Some(tool_registry) = &binding.base_ctx.tool_registry
                && let Ok(mut reg) = tool_registry.write()
            {
                reg.unregister("spawn_subagent");
                let opts = m11.runtime_options();
                let tool = SpawnSubagentTool::new(m11.subagent_delegate())
                    .with_caps(opts.subagent_max_steps, opts.subagent_max_token_budget_pct)
                    .with_max_wall_secs_cap(opts.default_hypothesis_timeout_secs)
                    .with_room_isolation(true);
                let _ = reg.register_for_plugin(M11_PLUGIN_ID, Arc::new(tool));
            }
        }
        self.inner.bind_live_runtime(binding);
    }

    fn active_roster(&self) -> Option<TeamRosterPreset> {
        self.inner.active_roster()
    }

    fn register_subagent_channel(
        &self,
        agent_id: &str,
        cancel: tokio_util::sync::CancellationToken,
        steering_tx: mpsc::UnboundedSender<SteeringMessage>,
    ) {
        self.inner
            .register_subagent_channel(agent_id, cancel, steering_tx);
    }

    async fn steer_agent(
        &self,
        agent_id: &str,
        msg: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.inner.steer_agent(agent_id, msg, ctx).await
    }

    async fn kill_agent(
        &self,
        agent_id: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.inner.kill_agent(agent_id, ctx).await
    }

    async fn switch_team(
        &self,
        preset: TeamPreset,
        ctx: &BackendHookContext,
    ) -> Result<TeamSwitchOutcome, String> {
        self.inner.switch_team(preset, ctx).await
    }

    async fn retest(
        &self,
        target_id: Option<&str>,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.inner.retest(target_id, ctx).await
    }

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String> {
        self.inner.render_graph(ctx).await
    }

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String> {
        self.inner.detach(ctx).await
    }
}
