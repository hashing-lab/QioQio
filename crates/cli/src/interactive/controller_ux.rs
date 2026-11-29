use std::collections::BTreeMap;

use anyhow::{Result, bail};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    EventEnvelope, EventPayload, ExecutorKind, ExecutorKindTag, SandboxHandle,
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::auth::store::{set_toml_subtable_value, update_user_config};
use crate::i18n::{TextKey, tr};
use crate::interactive::bang_exec::{BangCommand, parse_bang_command, run_bang_in_sandbox};
use crate::interactive::clipboard_notify::{encode_osc52, extract_last_code_or_reply};
use crate::interactive::controller::{ActiveTurn, ActorState, ControllerEvent, ProxyObserverRx};
use crate::interactive::distill::{
    PendingDistillSkill, build_distilled_skill_md, default_skill_name,
    extract_latest_verified_recovery, maybe_polish_skill_md_with_llm, resolve_distill_target_path,
    validate_skill_name, write_distilled_skill,
};
use crate::interactive::file_picker::expand_at_file_references;
use crate::interactive::history::{RunUiState, build_transcript_from_lineage};
use crate::interactive::hud::format_hud_plain;
use crate::interactive::rewind::{
    build_rewind_timeline, execute_rewind, save_turn_snapshots,
};
use crate::interactive::session_ops::{
    discover_sessions_with_home, switch_to_new_session, switch_to_resumed_session,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, parse_slash_command_localized};
use crate::interactive::swarm_control::capitalize_role;
use crate::wiring::is_offline_env;
use qioqio_core::SteeringMessage;

impl ActorState {

    pub(super) fn emit_hud_updated(&self) {
        self.emit(ControllerEvent::HudUpdated(self.hud.clone()));
    }

    pub(super) fn sync_hud_budget(&mut self) {
        let limits = self.profile.safety.budget.to_budget_limits();
        let wall_secs = self
            .turn_started_at
            .map_or(0, |started| started.elapsed().as_secs());
        self.hud.set_budget_progress(
            self.metrics.step_count,
            limits.max_steps,
            wall_secs,
            limits.max_wall_secs,
            self.metrics.usage.total_tokens(),
            limits.max_tokens,
        );
        if let Some((saved_bytes, compressed_calls)) =
            self.output_compressor.as_ref().map(|m| m.compression_stats())
        {
            self.hud.m13_saved_bytes = saved_bytes;
            self.hud.m13_compressed_calls = compressed_calls;
        }
    }

    pub(super) async fn refresh_hud_from_blackboard(&mut self) {
        let entries = self
            .base_ctx
            .blackboard
            .list(BlackboardQuery {
                layer: None,
                kind: None,
                prefix: None,
                top_k: 256,
            })
            .await
            .unwrap_or_default();
        let findings = entries
            .iter()
            .filter(|e| e.kind == BlackboardEntryKind::Finding)
            .count();
        self.hud.set_blackboard_counts(entries.len(), findings);
        self.hud.bb_keys_preview = entries.iter().take(8).map(|e| e.key.clone()).collect();

        let intents = self
            .base_ctx
            .blackboard
            .list_intents()
            .await
            .unwrap_or_default();
        let lock = intents
            .into_iter()
            .next()
            .map(|c| format!("{}:{}", c.owner, c.key));
        self.hud.set_intent_lock(lock.as_deref());
        self.sync_hud_budget();
    }

    fn format_lane_role_label(&self, env: &EventEnvelope) -> String {
        let raw_role = env.agent_id.as_str();
        let base = capitalize_role(raw_role);
        match &env.executor_kind {
            ExecutorKind::Acp { adapter } => format!("{base} [acp:{adapter}]"),
            ExecutorKind::GenericCli { command } => format!("{base} [cli:{command}]"),
            ExecutorKind::Native => {
                if let Some(binding) = self.profile.roles.get(raw_role)
                    && binding.executor == ExecutorKindTag::Acp
                {
                    let adapter = binding
                        .acp_template
                        .as_deref()
                        .unwrap_or("acp");
                    return format!("{base} [acp:{adapter}]");
                }
                base
            }
        }
    }

    pub(super) fn update_hud_for_observed_event(&mut self, env: &EventEnvelope) -> bool {
        let role_lbl = self.format_lane_role_label(env);
        let max_steps = self.profile.safety.budget.max_steps.max(1);
        let mut need_bb_refresh = false;
        let mut changed = false;

        let agent_key = env.agent_id.as_str();
        match &env.payload {
            EventPayload::ModelRequest { .. } => {
                self.hud.set_lane(&role_lbl, "thinking");
                self.hud.push_agent_line(agent_key, "thinking...");
                changed = true;
            }
            EventPayload::ToolCall { tool_name, .. } => {
                let step = self.metrics.step_count.saturating_add(1);
                self.hud
                    .set_lane(&role_lbl, &format!("running {tool_name} (step {step}/{max_steps})"));
                self.hud.push_agent_line(
                    agent_key,
                    format!("tool -> {tool_name} (step {step}/{max_steps})"),
                );
                changed = true;
            }
            EventPayload::ToolResult {
                tool_name, output, ..
            } => {
                let status = if output.is_error { "ERR" } else { "ok" };
                self.hud
                    .push_agent_line(agent_key, format!("tool <- {tool_name}: {status}"));
                changed = true;
            }
            EventPayload::ModelResponse {
                usage,
                content,
                tool_calls,
                ..
            } => {
                self.hud.last_input_tokens = usage.input_tokens;
                if tool_calls.is_empty() {
                    self.hud.set_lane(&role_lbl, "✓");
                }
                if !content.trim().is_empty() {
                    let preview: String = content.trim().lines().next().unwrap_or("").chars().take(160).collect();
                    self.hud.push_agent_line(agent_key, preview);
                }
                changed = true;
            }
            EventPayload::SteeringInject { content, source } => {
                self.hud
                    .push_agent_line(agent_key, format!("[steering:{source}] {content}"));
                changed = true;
            }
            EventPayload::ExternalAgentOutput {
                executor_id,
                content,
                is_final,
                ..
            } => {
                let st = if *is_final {
                    "✓".to_owned()
                } else {
                    format!("running {executor_id}")
                };
                self.hud.set_lane(&role_lbl, &st);
                if !content.trim().is_empty() {
                    let preview: String = content.trim().lines().next().unwrap_or("").chars().take(160).collect();
                    self.hud
                        .push_agent_line(agent_key, format!("[{executor_id}] {preview}"));
                }
                changed = true;
            }
            EventPayload::VerificationResult {
                verifier,
                passed,
                summary,
                ..
            } => {
                self.hud.set_lane(&role_lbl, if *passed { "✓" } else { "✗" });
                let tag = if *passed { "PASS" } else { "FAIL" };
                self.hud
                    .push_agent_line(agent_key, format!("[verify {verifier}:{tag}] {summary}"));
                changed = true;
            }
            EventPayload::BlackboardMutation { .. } => {
                need_bb_refresh = true;
                changed = true;
            }
            _ => {}
        }

        if changed {
            self.sync_hud_budget();
            if !need_bb_refresh {
                self.emit_hud_updated();
            }
        }
        need_bb_refresh
    }

    pub(super) async fn sandbox_handle_for_rewind(&self) -> SandboxHandle {
        if let Some(h) = self.persistent_sandbox.current_handle(&self.session_id).await {
            return h;
        }
        SandboxHandle {
            id: self.session_id.as_str().to_owned(),
            kind: self.profile.sandbox.kind,
            workspace_root: self.workdir.clone(),
            work_dir: self.workdir.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![self.workdir.clone()],
            denied_paths: Vec::new(),
            network_allowed: self.profile.sandbox.network_allowed,
            metadata: BTreeMap::new(),
        }
    }

    pub(super) async fn capture_post_turn_snapshot(&mut self) {
        let head = self.base_ctx.event_log.head().await.ok().flatten();
        if self.has_real_snapshot_provider
            && let Some(hid) = &head
        {
            let handle = self.sandbox_handle_for_rewind().await;
            let label = format!("turn-{}", self.turn_index);
            match self
                .snapshot_provider
                .fork_snapshot(&handle, Some(&label))
                .await
            {
                Ok(info) => {
                    self.turn_snapshots
                        .insert(hid.as_str().to_owned(), info.id);
                    if let Err(err) = save_turn_snapshots(&self.session_dir, &self.turn_snapshots) {
                        tracing::warn!(error = %err, "failed to persist rewind_snapshots.json");
                    }
                }
                Err(err) => {
                    tracing::debug!(error = %err, "skipping post-turn snapshot capture");
                }
            }
        }
        let lineage = match &head {
            Some(hid) => self.base_ctx.event_log.lineage(hid).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let timeline = build_rewind_timeline(&lineage, &self.turn_snapshots);
        self.emit(ControllerEvent::RewindTimelineUpdated(timeline));
    }

    pub(super) async fn handle_bang_input(
        &mut self,
        cmd: BangCommand,
        proxy_reg_rx: &mut ProxyObserverRx,
    ) {
        let (shell_cmd, inject_ctx) = match cmd {
            BangCommand::InjectContext(c) => (c, true),
            BangCommand::LocalOnly(c) => (c, false),
        };
        self.emit(ControllerEvent::StatusChanged(RunUiState::Running));
        let res = run_bang_in_sandbox(
            &shell_cmd,
            inject_ctx,
            self.locale,
            &self.profile,
            &self.workdir,
            &self.session_id,
            &self.persistent_sandbox,
            self.base_ctx.sandbox.as_ref(),
            Some((&self.proxy_source, &self.proxy_reg_tx)),
            &self.base_ctx.env,
            &self.secret_redactor,
        )
        .await;
        self.drain_net_interceptions(proxy_reg_rx).await;
        match res {
            Ok(out) => {
                if inject_ctx {
                    self.pending_bang_outputs.push(out.context_entry);
                }
                self.emit(ControllerEvent::SystemNotice(out.display_text));
            }
            Err(err) => {
                self.emit(ControllerEvent::ErrorNotice(err.to_string()));
            }
        }
        self.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
    }

    pub(super) async fn run_ux_slash(
        &mut self,
        cmd: SlashCommand,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        match cmd {
            SlashCommand::BbWrite { key, value } => {
                let trimmed_key = key.trim();
                if trimmed_key.is_empty() {
                    bail!("usage: /bb write <key> <value>");
                }
                let parsed_val: Value = serde_json::from_str(&value)
                    .unwrap_or_else(|_| Value::String(value.clone()));
                let entry = BlackboardEntry::new(
                    trimmed_key.to_owned(),
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Fact,
                    parsed_val,
                    AgentId::from_string("user"),
                );
                let version = self.base_ctx.blackboard.write(entry).await?;
                let _ = self
                    .base_ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        AgentId::from_string("user"),
                        ExecutorKind::Native,
                        EventPayload::BlackboardMutation {
                            op: BlackboardOp::Write,
                            key: trimmed_key.to_owned(),
                            layer: BlackboardLayer::Working,
                            author: AgentId::from_string("user"),
                        },
                    ))
                    .await;
                self.refresh_hud_from_blackboard().await;
                self.emit_hud_updated();
                Ok(SlashOutcome::Output(format!(
                    "{} {} (v{})",
                    tr(self.locale, TextKey::BbWrittenFmt),
                    trimmed_key,
                    version
                )))
            }
            SlashCommand::Hud(arg) => {
                let next = match arg.as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref() {
                    Some("on") => Some(true),
                    Some("off") => Some(false),
                    Some("status") => None,
                    Some("toggle") | None => Some(!self.hud.enabled),
                    Some(other) => bail!("usage: /hud [on|off|toggle|status] (got '{other}')"),
                };
                if let Some(enabled) = next {
                    self.hud.enabled = enabled;
                    self.user_aux.hud_enabled = Some(enabled);
                    if self.persist_user_config {
                        let _ = update_user_config(&self.qioqio_home, |tbl| {
                            set_toml_subtable_value(
                                tbl,
                                "ux",
                                "hud_enabled",
                                toml::Value::Boolean(enabled),
                            );
                        });
                    }
                    self.emit_settings_synced();
                }
                self.refresh_hud_from_blackboard().await;
                self.emit_hud_updated();
                Ok(SlashOutcome::Output(format_hud_plain(
                    &self.hud,
                    &self.metrics,
                    self.locale,
                )))
            }
            SlashCommand::Rewind { target, mode } => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::RewindActiveTurnRejected));
                }
                let head = self.base_ctx.event_log.head().await?;
                let lineage = match &head {
                    Some(hid) => self.base_ctx.event_log.lineage(hid).await?,
                    None => Vec::new(),
                };
                let timeline = build_rewind_timeline(&lineage, &self.turn_snapshots);
                if timeline.is_empty() {
                    return Ok(SlashOutcome::Output(
                        tr(self.locale, TextKey::RewindEmpty).to_owned(),
                    ));
                }
                match (target, mode) {
                    (Some(tgt), Some(m)) => {
                        let handle = self.sandbox_handle_for_rewind().await;
                        let (outcome, updated_tl) = execute_rewind(
                            self.base_ctx.session.as_ref(),
                            &self.history_plugin.history_handle(),
                            &self.snapshot_provider,
                            self.has_real_snapshot_provider,
                            &handle,
                            &self.turn_snapshots,
                            &tgt,
                            m,
                            &self.profile.scenario.id,
                            &self.effective_default_role,
                            &self.default_model,
                            self.locale,
                        )
                        .await?;
                        if let SlashOutcome::HistorySynced { ref metrics, .. } = outcome {
                            self.metrics = metrics.clone();
                            self.sync_metrics_snapshot();
                            self.last_turn_verified = None;
                        }
                        self.emit(ControllerEvent::RewindTimelineUpdated(updated_tl));
                        Ok(outcome)
                    }
                    (tgt, None) => Ok(SlashOutcome::OpenRewind {
                        nodes: timeline,
                        preselected_target: tgt,
                    }),
                    (None, Some(_)) => Ok(SlashOutcome::OpenRewind {
                        nodes: timeline,
                        preselected_target: None,
                    }),
                }
            }
            SlashCommand::New => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::ResumeActiveTurnRejected));
                }
                let (notice, entries, metrics) = switch_to_new_session(self).await?;
                Ok(SlashOutcome::HistorySynced {
                    notice,
                    entries,
                    metrics,
                })
            }
            SlashCommand::Resume(None) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::ResumeActiveTurnRejected));
                }
                let sessions =
                    discover_sessions_with_home(&self.workdir, &self.session_dir, Some(&self.qioqio_home));
                if sessions.is_empty() {
                    Ok(SlashOutcome::Output(
                        tr(self.locale, TextKey::ResumeNoSessions).to_owned(),
                    ))
                } else {
                    Ok(SlashOutcome::OpenSessionPicker(sessions))
                }
            }
            SlashCommand::Resume(Some(target)) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::ResumeActiveTurnRejected));
                }
                let (notice, entries, metrics) = switch_to_resumed_session(self, &target).await?;
                Ok(SlashOutcome::HistorySynced {
                    notice,
                    entries,
                    metrics,
                })
            }
            SlashCommand::Copy => {
                let head = self.base_ctx.event_log.head().await?;
                let lineage = match &head {
                    Some(hid) => self.base_ctx.event_log.lineage(hid).await?,
                    None => Vec::new(),
                };
                let entries = build_transcript_from_lineage(&lineage);
                if let Some(payload) = extract_last_code_or_reply(entries.iter()) {
                    let seq = encode_osc52(&payload);
                    let notice = tr(self.locale, TextKey::Osc52CopiedFmt)
                        .replace("{chars}", &payload.chars().count().to_string());
                    Ok(SlashOutcome::Osc52Copy { seq, notice })
                } else {
                    Ok(SlashOutcome::Output(
                        tr(self.locale, TextKey::Osc52NothingToCopy).to_owned(),
                    ))
                }
            }
            SlashCommand::Distill(raw_name) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::DistillActiveTurnRejected));
                }
                let explicit_name = match raw_name.as_deref() {
                    Some(raw) => match validate_skill_name(raw) {
                        Ok(valid) => Some(valid),
                        Err(_) => {
                            bail!(
                                "{}",
                                tr(self.locale, TextKey::DistillInvalidNameErr)
                                    .replace("{name}", raw.trim())
                            );
                        }
                    },
                    None => None,
                };
                let head = self.base_ctx.event_log.head().await?;
                let lineage = match &head {
                    Some(hid) => self.base_ctx.event_log.lineage(hid).await?,
                    None => Vec::new(),
                };
                let Some(trace) = extract_latest_verified_recovery(&lineage, self.last_turn_verified) else {
                    bail!("{}", tr(self.locale, TextKey::DistillNoRecoveryErr));
                };
                let skill_name = explicit_name.unwrap_or_else(|| default_skill_name(&trace));
                let (target_path, already_exists) =
                    resolve_distill_target_path(&self.workdir, &skill_name)?;
                let draft = build_distilled_skill_md(&skill_name, &trace, &self.secret_redactor)?;
                let markdown = if !is_offline_env()
                    && self.mock_script.is_none()
                    && let Some((llm, _)) = self.role_llms.get(&self.effective_default_role)
                {
                    maybe_polish_skill_md_with_llm(
                        llm,
                        &self.default_model,
                        &skill_name,
                        &draft,
                        &self.secret_redactor,
                    )
                    .await
                } else {
                    draft
                };
                Ok(SlashOutcome::ConfirmDistill(PendingDistillSkill {
                    skill_name,
                    target_path,
                    already_exists,
                    markdown,
                }))
            }
            SlashCommand::ConfirmDistill(pending) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::DistillActiveTurnRejected));
                }
                let written = write_distilled_skill(&self.workdir, &pending)?;
                let active_work_dir = self
                    .persistent_sandbox
                    .current_handle(&self.session_id)
                    .await
                    .map(|h| h.work_dir)
                    .unwrap_or_else(|| self.workdir.clone());
                if let Some(m02) = &self.progressive_skills {
                    m02.refresh_index(&self.base_ctx.workspace_root, &active_work_dir)
                        .await;
                }
                let msg = tr(self.locale, TextKey::DistillWrittenFmt)
                    .replace("{name}", &pending.skill_name)
                    .replace("{path}", &written.display().to_string());
                Ok(SlashOutcome::Output(msg))
            }
            SlashCommand::History(query) => self.run_history_slash(query),
            SlashCommand::Seed(raw) => self.execute_seed_slash(&raw).await,
            SlashCommand::Plan(arg) => {
                let mut no_turn = None;
                self.execute_plan_slash(arg.as_deref(), &mut no_turn).await
            }
            SlashCommand::Approve => self.execute_approve_slash(has_active_turn).await,
            SlashCommand::Mode(arg) => self.execute_mode_slash(arg.as_deref(), has_active_turn).await,
            SlashCommand::Undo => self.execute_turn05_undo(has_active_turn).await,
            SlashCommand::Focus(target) => self.execute_focus_slash(target.as_deref()).await,
            SlashCommand::Kill(agent_id) => self.execute_kill_slash(&agent_id).await,
            SlashCommand::Team(raw) => self.execute_team_slash(raw.as_deref(), has_active_turn).await,
            SlashCommand::Retest(target) => self.execute_retest_slash(target.as_deref()).await,
            SlashCommand::Graph => self.execute_graph_slash().await,
            SlashCommand::Detach => self.execute_detach_slash().await,
            _ => unreachable!("non-ux slash routed elsewhere"),
        }
    }

    pub(super) async fn handle_submit_input(
        &mut self,
        active_turn: &mut Option<ActiveTurn>,
        obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
        proxy_reg_rx: &mut ProxyObserverRx,
        raw: String,
    ) -> bool {
        if raw.trim().is_empty() {
            return false;
        }
        if let Some(bang) = parse_bang_command(&raw) {
            match bang {
                Err(()) => self.emit(ControllerEvent::ErrorNotice(
                    tr(self.locale, TextKey::BangEmptyRejected).to_owned(),
                )),
                Ok(_cmd) if active_turn.is_some() => self.emit(ControllerEvent::ErrorNotice(
                    tr(self.locale, TextKey::SettingsActiveTurnRejected).to_owned(),
                )),
                Ok(cmd) => self.handle_bang_input(cmd, proxy_reg_rx).await,
            }
            return false;
        }
        if self.handle_memory_hash_input(&raw) {
            return false;
        }
        match parse_slash_command_localized(&raw, self.locale) {
            Err(msg) => {
                self.emit(ControllerEvent::ErrorNotice(msg));
                false
            }
            Ok(Some(cmd)) => {
                let slash_res = match cmd {
                    SlashCommand::Plan(arg) => {
                        self.execute_plan_slash(arg.as_deref(), active_turn).await
                    }
                    other => self.run_slash(other, active_turn.is_some()).await,
                };
                match slash_res {
                Ok(SlashOutcome::Exit) => {
                    crate::interactive::controller_runtime::cancel_and_drain(
                        active_turn,
                        self,
                        obs_rx,
                    )
                    .await;
                    true
                }
                Ok(SlashOutcome::Output(text)) => {
                    self.drain_observed(obs_rx);
                    self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
                    self.emit(ControllerEvent::SystemNotice(text));
                    false
                }
                Ok(SlashOutcome::Osc52Copy { seq, notice }) => {
                    self.emit(ControllerEvent::Osc52Sequence(seq));
                    self.emit(ControllerEvent::SystemNotice(notice));
                    false
                }
                Ok(SlashOutcome::ConfirmNlDiff(diff)) => {
                    self.emit(ControllerEvent::NlDiffConfirmRequested(diff));
                    false
                }
                Ok(SlashOutcome::ConfirmDistill(pending)) => {
                    self.emit(ControllerEvent::DistillConfirmRequested(pending));
                    false
                }
                Ok(SlashOutcome::ClearView) => {
                    self.emit(ControllerEvent::HistoryReplaced(Vec::new()));
                    self.emit(ControllerEvent::SystemNotice(
                        tr(self.locale, TextKey::ViewCleared).to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::ToggleMouse) => {
                    self.emit(ControllerEvent::SystemNotice(
                        "Mouse capture toggle requested.".to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::OpenSetup) => {
                    self.emit(ControllerEvent::SystemNotice(
                        tr(self.locale, TextKey::SetupBanner).to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::OpenRewind { .. })
                | Ok(SlashOutcome::OpenSessionPicker(_))
                | Ok(SlashOutcome::OpenHistorySearch { .. }) => false,
                Ok(SlashOutcome::HistorySynced {
                    notice,
                    entries,
                    metrics,
                }) => {
                    self.emit(ControllerEvent::HistoryReplaced(entries));
                    self.emit(ControllerEvent::MetricsUpdated(metrics));
                    self.emit(ControllerEvent::SystemNotice(notice));
                    false
                }
                Err(err) => {
                    self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                    false
                }
            }
            }
            Ok(None) => {
                if self
                    .try_handle_at_agent_steering(&raw, active_turn.is_some())
                    .await
                {
                    return false;
                }
                if active_turn.is_some() {
                    if let Err(err) = self
                        .base_ctx
                        .session
                        .push_steering(SteeringMessage::new(raw, "user"))
                        .await
                    {
                        self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                    }
                } else {
                    self.prepare_turn05_before_spawn(&raw).await;
                    let with_files = expand_at_file_references(&self.workdir, &raw);
                    let effective_prompt = if self.pending_bang_outputs.is_empty() {
                        with_files
                    } else {
                        let prefix = std::mem::take(&mut self.pending_bang_outputs).join("\n\n");
                        format!("{prefix}\n\n{with_files}")
                    };
                    self.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                    *active_turn = Some(self.spawn_turn(effective_prompt));
                }
                false
            }
        }
    }
}
