//! Native member execution runtime and Lead M11 wiring over the shared Room M04 blackboard.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use qioqio_core::{EventId, ExecutorKindTag, SteeringMessage};
use qioqio_daemon::local_session::{
    LocalSessionOutput, LocalWorkMode, RoomMemberSpec, RoomMemberState,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    PLUGIN_ID as M11_PLUGIN_ID, RoomMemberDispatcher, TeamRosterPreset,
    new_manage_room_member_memory_tool,
};
use qioqio_profiles::{BlackboardBackend, ProfileConfig, TopologyKind};
use qioqio_tools::SpawnSubagentTool;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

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
    pub(super) read_only: bool,
}

impl NativeMemberRuntime {
    pub(super) async fn shutdown(mut self) {
        self.hitl.close();
        while self.hitl.try_recv().is_ok() {}
        let sid = self.controller.session_id().clone();
        if let Some(hosted) = self
            .controller
            .hosted_scenario_switch
            .as_ref()
            .and_then(|sw| sw.hosted_state())
        {
            let paths = qioqio_tools::explicit_read_grants::list_session_external_read_paths(&sid);
            let allow_all =
                qioqio_tools::explicit_read_grants::is_session_external_reads_all_granted(&sid);
            if !paths.is_empty() || allow_all {
                let _ = hosted.save_external_read_grants(paths, allow_all);
            }
        }
        let _ = self.controller.shutdown().await;
        qioqio_tools::explicit_read_grants::clear_session_read_grants(&sid);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_native_member_turn(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    turn_id: &str,
    prompt_prefix: Option<String>,
    raw_prompt: String,
    turn_room_seq: u64,
    request_id: &str,
    force_read_only: bool,
    cancel_token: CancellationToken,
) -> Result<RawTurnResult> {
    let effective_read_only = spec.read_only || force_read_only;
    let shared_work_mode = shared.current_work_mode();
    let effective_work_mode = if effective_read_only || shared_work_mode == LocalWorkMode::Plan {
        LocalWorkMode::Plan
    } else {
        shared_work_mode
    };
    let generation = slot.runtime_generation.load(Ordering::SeqCst);
    let mut rt_guard = slot.runtime.lock().await;

    let needs_spawn = match rt_guard.as_ref() {
        Some(MemberRuntime::Native(native)) => {
            native.workdir != effective_workdir
                || native.generation != generation
                || native.read_only != effective_read_only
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
            effective_read_only,
            generation,
        )
        .await?;
        *rt_guard = Some(MemberRuntime::Native(Box::new(native)));
    }

    let Some(MemberRuntime::Native(native)) = rt_guard.as_mut() else {
        bail!("native runtime disappeared unexpectedly");
    };
    // Always synchronize live work mode onto warm Native runtimes before dispatching a turn.
    native.controller.set_shared_work_mode(effective_work_mode);

    // Expand `@file` references strictly on the user-originated `raw_prompt`, NEVER on
    // `<room_context>`, `<room_delta>`, or `<room_blackboard>` (prevents cross-agent read-grant
    // injection and spurious expansions when member handles match repo directory names).
    let expanded = extract_and_expand_at_references(native.controller.workdir(), &raw_prompt);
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
    let final_prompt = match prompt_prefix {
        Some(prefix) => format!("{prefix}\n\n{}", expanded.expanded_prompt),
        None => expanded.expanded_prompt,
    };

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let early_steers = slot.install_active_control(ActiveTurnControl {
        cancel_tx,
        native_controller: Some(native.controller.clone()),
        acp_steer_tx: None,
    });
    let _control_guard = ActiveControlGuard::new(Arc::clone(slot));
    for steer in early_steers {
        native
            .controller
            .session()
            .push_steering(SteeringMessage::new(steer.prompt, "user"))
            .await?;
    }

    // Drop any leftover controller events emitted before this turn (e.g. startup syncs or
    // cancelled/background notices) so a stale `HostedTurnFinished` can never be misread as
    // the result of the newly submitted prompt.
    while native.events.try_recv().is_ok() {}

    let redactor = native.controller.secret_redactor();
    let mut turn_metadata = BTreeMap::new();
    if turn_room_seq > 0 {
        turn_metadata.insert(
            qioqio_core::USER_INPUT_ROOM_FEED_SEQ_KEY.to_owned(),
            serde_json::json!(turn_room_seq),
        );
    }
    if !request_id.trim().is_empty() {
        turn_metadata.insert(
            qioqio_core::USER_INPUT_REQUEST_ID_KEY.to_owned(),
            serde_json::json!(request_id),
        );
    }
    native
        .controller
        .actor_tx
        .send(ActorMessage::HostedPrompt {
            prompt: redactor.redact_str(&final_prompt),
            metadata: turn_metadata,
        })
        .map_err(|_| anyhow!("member controller actor stopped"))?;

    pump_native_member_turn(
        shared,
        slot,
        spec,
        native,
        &redactor,
        turn_id,
        effective_read_only,
        &mut cancel_rx,
        cancel_token,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn pump_native_member_turn(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    native: &mut NativeMemberRuntime,
    redactor: &crate::policy::SecretRedactor,
    turn_id: &str,
    effective_read_only: bool,
    cancel_rx: &mut watch::Receiver<bool>,
    cancel_token: CancellationToken,
) -> Result<RawTurnResult> {
    let mut attempts: HashMap<EventId, u64> = HashMap::new();
    let mut cancelled = false;
    let mut cancel_closed = false;
    let mut hitl_closed = false;
    let mut last_state = RoomMemberState::Thinking;
    let mut total_tokens_in = 0u64;
    let mut total_tokens_out = 0u64;
    let mut total_cached_tokens = 0u64;
    let mut total_steps = 0u32;

    loop {
        tokio::select! {
            changed = cancel_rx.changed(), if !cancelled && !cancel_closed => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        cancelled = true;
                        shared.drop_pending_approvals_for_member(&spec.id);
                        let _ = native.controller.cancel_turn().await;
                    }
                    Ok(()) => {}
                    Err(_) => cancel_closed = true,
                }
            }
            _ = cancel_token.cancelled(), if !cancelled => {
                cancelled = true;
                shared.drop_pending_approvals_for_member(&spec.id);
                let _ = native.controller.cancel_turn().await;
            }
            // Keep draining `native.hitl` even after `cancelled == true` so any HITL request
            // already queued or emitted during shutdown drops its `oneshot::Sender` fail-closed
            // instead of deadlocking `ChannelHitlApprover` inside a blocked tool future.
            req = native.hitl.recv(), if !hitl_closed => {
                match req {
                    Some(req) if !cancelled => {
                        let live_mode = if effective_read_only {
                            LocalWorkMode::Plan
                        } else {
                            shared.current_work_mode()
                        };
                        shared.handle_member_hitl(
                            req,
                            &spec.id,
                            &spec.handle,
                            turn_id,
                            live_mode,
                        )?;
                    }
                    Some(_dropped_req_while_cancelled) => {}
                    None => hitl_closed = true,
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
                        emit_observed_event_stream(
                            shared,
                            &spec.id,
                            &spec.handle,
                            turn_id,
                            env.payload,
                            redactor,
                            &mut last_state,
                        );
                    }
                    ControllerEvent::HostedTurnFinished(result) => {
                        if cancelled {
                            return Ok(RawTurnResult {
                                final_text: String::new(),
                                tokens_in: total_tokens_in,
                                tokens_out: total_tokens_out,
                                cached_tokens: total_cached_tokens,
                                steps: total_steps,
                                cancelled: true,
                            });
                        }
                        let outcome = result.map_err(|msg| anyhow!("{msg}"))?;
                        let mut raw = outcome_to_raw(outcome);
                        total_tokens_in = total_tokens_in.saturating_add(raw.tokens_in);
                        total_tokens_out = total_tokens_out.saturating_add(raw.tokens_out);
                        total_cached_tokens = total_cached_tokens.saturating_add(raw.cached_tokens);
                        total_steps = total_steps.saturating_add(raw.steps);

                        // Safety net: if a same-channel steer arrived in the tiny window between
                        // engine loop exit and `HostedTurnFinished`, immediately continue with it.
                        let mut leftover: Vec<String> = native
                            .controller
                            .session()
                            .drain_steering()
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .map(|s| s.content)
                            .collect();
                        leftover.extend(
                            slot.take_pending_steers_for_current_channel()
                                .into_iter()
                                .map(|s| s.prompt),
                        );
                        if !leftover.is_empty() && !raw.cancelled {
                            last_state = RoomMemberState::Thinking;
                            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                                member_id: spec.id.clone(),
                                handle: spec.handle.clone(),
                                state: RoomMemberState::Thinking,
                                active_tool: None,
                                turn_id: Some(turn_id.to_owned()),
                            });
                            let follow_prompt = format!("[Steering Update]\n{}", leftover.join("\n"));
                            let latest_seq = shared.feed.lock().await.latest_seq();
                            let mut steer_meta = BTreeMap::new();
                            if latest_seq > 0 {
                                steer_meta.insert(
                                    qioqio_core::USER_INPUT_ROOM_FEED_SEQ_KEY.to_owned(),
                                    serde_json::json!(latest_seq),
                                );
                            }
                            native
                                .controller
                                .actor_tx
                                .send(ActorMessage::HostedPrompt {
                                    prompt: redactor.redact_str(&follow_prompt),
                                    metadata: steer_meta,
                                })
                                .map_err(|_| anyhow!("member controller actor stopped"))?;
                            continue;
                        }

                        raw.tokens_in = total_tokens_in;
                        raw.tokens_out = total_tokens_out;
                        raw.cached_tokens = total_cached_tokens;
                        raw.steps = total_steps;
                        return Ok(raw);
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
    effective_read_only: bool,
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

    let handle_role = spec.handle.trim().trim_start_matches('@').to_owned();
    let role_prompt = spec
        .role_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let hosted = HostedSessionOptions {
        work_mode: effective_work_mode,
        previous_scenario: shared.previous_scenario.clone(),
        profiles: member_profiles,
        read_only_only: effective_read_only && shared.current_work_mode() != LocalWorkMode::Plan,
        shared_blackboard: Some((
            shared.bb_path.clone(),
            BlackboardBackend::SqliteWal,
            Arc::clone(&shared.blackboard),
        )),
        room_member_role: Some((handle_role, role_prompt)),
    };

    let (controller, events, hitl) = spawn_hosted_controller(cfg, opts, hosted).await?;
    Ok(NativeMemberRuntime {
        controller,
        events,
        hitl,
        workdir: effective_workdir.to_path_buf(),
        generation,
        read_only: effective_read_only,
    })
}

fn apply_member_profile_overrides(profile: &mut ProfileConfig, spec: &RoomMemberSpec) {
    profile.scenario.topology = TopologyKind::Single;
    if let Some(provider) = spec.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !profile.model.provider.eq_ignore_ascii_case(provider) {
            profile.model.fallback_models.clear();
        }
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
    if let Some(cw) = spec.context_window.filter(|&n| n > 0) {
        profile.model.context_window = Some(cw);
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
                    .with_default_strategy(opts.subagent_default_strategy)
                    .with_room_isolation(true)
                    .with_budget_controls(opts.expose_subagent_budget_controls);
                let _ = reg.register_for_plugin(M11_PLUGIN_ID, Arc::new(tool));
                reg.unregister("manage_room_member_memory");
                let _ = reg.register_for_plugin(
                    M11_PLUGIN_ID,
                    new_manage_room_member_memory_tool(Some(Arc::clone(&self.dispatcher)), None),
                );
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
