use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    EventEnvelope, EventPayload, ExecutorKind, ExecutorKindTag, SandboxHandle,
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::auth::store::{set_toml_subtable_value, update_user_config};
use crate::i18n::{Locale, TextKey, tr};
use qioqio_plugins::m06_sandbox_isolation::SandboxStatus;
use crate::interactive::bang_exec::{BangCommand, parse_bang_command, run_bang_in_sandbox};
use crate::interactive::clipboard_notify::{encode_osc52, extract_last_code_or_reply};
use crate::interactive::controller::{ActiveTurn, ActorState, ControllerEvent, ProxyObserverRx};
use crate::interactive::file_picker::extract_and_expand_at_references;
use crate::interactive::history::{RunUiState, build_transcript_from_lineage};
use crate::interactive::hud::format_hud_plain;
use crate::interactive::rewind::{
    build_rewind_timeline, collect_files_touched_from_lineage, execute_rewind,
    load_files_touched, save_files_touched, save_turn_snapshots,
};
use crate::interactive::session_ops::{
    discover_sessions_with_home, switch_to_new_session, switch_to_resumed_session,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, parse_slash_command_localized};
use crate::interactive::swarm_control::capitalize_role;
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
        let max_steps = self.profile.safety.budget.max_steps;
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
                let step_lbl = if max_steps > 0 {
                    format!("step {step}/{max_steps}")
                } else {
                    format!("step {step}")
                };
                self.hud
                    .set_lane(&role_lbl, &format!("running {tool_name} ({step_lbl})"));
                self.hud.push_agent_line(
                    agent_key,
                    format!("tool -> {tool_name} ({step_lbl})"),
                );
                changed = true;
            }
            EventPayload::ToolResult {
                tool_name, output, ..
            } => {
                let status = if output.is_error { "ERR" } else { "ok" };
                self.hud
                    .push_agent_line(agent_key, format!("tool <- {tool_name}: {status}"));
                if !output.is_error && matches!(tool_name.as_str(), "todo" | "update_plan") {
                    let progress = parse_tool_todo_progress(&output.content)
                        .unwrap_or_else(|| crate::interactive::todos::TodoList::load(&self.session_dir).progress());
                    self.emit(ControllerEvent::TodoProgressUpdated(progress));
                }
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
                if !qioqio_core::is_plugin_context_source(source) {
                    self.hud
                        .push_agent_line(agent_key, format!("[steering:{source}] {content}"));
                    changed = true;
                }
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
        // Maintain the session-scoped file manifest (best-effort, structured tools only)
        // so a later rewind can report what this session touched.
        {
            let mut files = load_files_touched(&self.session_dir);
            let before = files.len();
            collect_files_touched_from_lineage(&lineage, &mut files);
            if files.len() != before
                && let Err(err) = save_files_touched(&self.session_dir, &files)
            {
                tracing::warn!(error = %err, "failed to persist files_touched.json");
            }
        }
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
            SlashCommand::Rewind { target, mode, force } => {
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
                            force,
                            &self.workdir,
                            &self.session_dir,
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
                        self.acp_needs_session_reset = true;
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
            SlashCommand::Sandbox(arg) => {
                let tail = arg.as_deref().map(str::trim).unwrap_or("");
                if tail.is_empty() {
                    let status = self.persistent_sandbox.sandbox_status();
                    self.emit(ControllerEvent::SandboxStatusChanged(status.clone()));
                    return Ok(SlashOutcome::Output(format_sandbox_status_text(
                        &status,
                        self.locale,
                    )));
                }
                let (cmd, rest) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
                match cmd.to_ascii_lowercase().as_str() {
                    "guard" | "ws" | "workspace_write" | "workspace-write" => {
                        let status = self
                            .persistent_sandbox
                            .set_sandbox_mode(qioqio_sandbox::SandboxMode::Guard);
                        self.telemetry.set_sandbox_mode("guard");
                        self.emit(ControllerEvent::SandboxStatusChanged(status.clone()));
                        Ok(SlashOutcome::Output(format_sandbox_switched_text(
                            &status,
                            self.locale,
                        )))
                    }
                    "strict" | "strict_untrusted" | "strict-untrusted" => {
                        let status = self
                            .persistent_sandbox
                            .set_sandbox_mode(qioqio_sandbox::SandboxMode::StrictUntrusted);
                        self.telemetry.set_sandbox_mode("strict");
                        self.emit(ControllerEvent::SandboxStatusChanged(status.clone()));
                        Ok(SlashOutcome::Output(format_sandbox_switched_text(
                            &status,
                            self.locale,
                        )))
                    }
                    "off" => {
                        let status = self
                            .persistent_sandbox
                            .set_sandbox_mode(qioqio_sandbox::SandboxMode::Off);
                        self.telemetry.set_sandbox_mode("off");
                        self.emit(ControllerEvent::SandboxStatusChanged(status.clone()));
                        Ok(SlashOutcome::Output(format_sandbox_switched_text(
                            &status,
                            self.locale,
                        )))
                    }
                    "cross-warn" => {
                        let arg = rest.trim().to_ascii_lowercase();
                        let enabled = match arg.as_str() {
                            "on" | "1" | "true" => Some(true),
                            "off" | "0" | "false" => Some(false),
                            _ => None,
                        };
                        let Some(enabled) = enabled else {
                            bail!("{}", tr(self.locale, TextKey::SandboxInvalidArgErr));
                        };
                        let status = self
                            .persistent_sandbox
                            .set_cross_workspace_write_prompt(enabled)?;
                        self.emit(ControllerEvent::SandboxStatusChanged(status.clone()));
                        Ok(SlashOutcome::Output(
                            tr(self.locale, TextKey::SandboxCrossWarnFmt)
                                .replace("{state}", if enabled { "on" } else { "off" }),
                        ))
                    }
                    "allow" => {
                        let path = rest.trim();
                        if path.is_empty() {
                            bail!(
                                "{}",
                                tr(self.locale, TextKey::SandboxInvalidArgErr)
                            );
                        }
                        let canon = self
                            .persistent_sandbox
                            .allow_session_path(Path::new(path))?;
                        let status = self.persistent_sandbox.sandbox_status();
                        self.emit(ControllerEvent::SandboxStatusChanged(status));
                        Ok(SlashOutcome::Output(
                            tr(self.locale, TextKey::SandboxAllowedFmt)
                                .replace("{path}", &canon.display().to_string()),
                        ))
                    }
                    _ => bail!("{}", tr(self.locale, TextKey::SandboxInvalidArgErr)),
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
            SlashCommand::Fork(label) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::ResumeActiveTurnRejected));
                }
                let (notice, entries, metrics) =
                    crate::interactive::session_ops::switch_to_forked_session(
                        self,
                        label.as_deref(),
                    )
                    .await?;
                Ok(SlashOutcome::HistorySynced {
                    notice,
                    entries,
                    metrics,
                })
            }
            SlashCommand::Rename(None) => {
                let meta =
                    crate::interactive::session_ops::read_session_metadata(&self.session_dir);
                let id = self
                    .session_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("session");
                let msg = match meta.title {
                    Some(t) => format!("Session '{id}' title: \"{t}\""),
                    None => format!("Session '{id}' has no title yet (use `/rename <title>`)."),
                };
                Ok(SlashOutcome::Output(msg))
            }
            SlashCommand::Rename(Some(title)) => {
                let meta =
                    crate::interactive::session_manage::rename_session(&self.session_dir, &title)?;
                let id = self
                    .session_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("session");
                Ok(SlashOutcome::Output(format!(
                    "Session '{id}' renamed to \"{}\".",
                    meta.title.unwrap_or(title)
                )))
            }
            SlashCommand::Init { force } => {
                let res =
                    crate::interactive::workspace_ops::scaffold_agents_md(&self.workdir, force)?;
                let verb = if res.overwritten { "Updated" } else { "Created" };
                Ok(SlashOutcome::Output(format!(
                    "{verb} {} (detected: {}).",
                    res.path.display(),
                    res.detected_stacks.join(", ")
                )))
            }
            SlashCommand::Export(path) => {
                let head = self.base_ctx.event_log.head().await?;
                let lineage = match &head {
                    Some(hid) => self.base_ctx.event_log.lineage(hid).await?,
                    None => Vec::new(),
                };
                let entries = build_transcript_from_lineage(&lineage);
                let meta =
                    crate::interactive::session_ops::read_session_metadata(&self.session_dir);
                let sid = self
                    .session_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(self.session_id.as_str());
                let out = crate::interactive::workspace_ops::export_transcript_markdown(
                    &self.workdir,
                    sid,
                    meta.title.as_deref(),
                    &entries,
                    path.as_deref(),
                )?;
                Ok(SlashOutcome::Output(format!(
                    "Exported {} transcript entry/entries to {}.",
                    entries.len(),
                    out.display()
                )))
            }
            SlashCommand::Memory(args) => {
                let out = crate::interactive::memory_cmd::execute_memory_slash(
                    &self.workdir,
                    &self.qioqio_home,
                    self.untrusted_repo,
                    args.as_deref(),
                )?;
                Ok(SlashOutcome::Output(out))
            }
            SlashCommand::AddDir(None) => {
                let status = self.persistent_sandbox.sandbox_status();
                Ok(SlashOutcome::Output(
                    crate::interactive::add_dir::format_allowed_dirs(
                        &self.workdir,
                        &status.session_allowed_paths,
                    ),
                ))
            }
            SlashCommand::AddDir(Some(raw_path)) => {
                let granted = crate::interactive::add_dir::grant_extra_dir(
                    &self.session_id,
                    &self.workdir,
                    &self.persistent_sandbox,
                    &raw_path,
                )?;
                let status = self.persistent_sandbox.sandbox_status();
                self.emit(ControllerEvent::SandboxStatusChanged(status));
                Ok(SlashOutcome::Output(format!(
                    "Added working directory: {} (read + write access granted for this session).",
                    granted.display()
                )))
            }
            SlashCommand::Todos(args) => {
                let (text, progress) =
                    crate::interactive::todos::execute_todos_slash(&self.session_dir, args.as_deref())?;
                self.emit(ControllerEvent::TodoProgressUpdated(progress));
                Ok(SlashOutcome::Output(text))
            }
            SlashCommand::Schedule(args) => {
                let text = crate::wiring::execute_schedule_slash(&self.workdir, args.as_deref()).await?;
                Ok(SlashOutcome::Output(text))
            }
            SlashCommand::Skills(args) => {
                let snap = self.telemetry.collect(None).await;
                let loaded: Vec<String> = snap
                    .skills
                    .loaded
                    .iter()
                    .map(|s| s.name.clone())
                    .collect();
                let out = crate::interactive::inspect_catalog::execute_skills_slash(
                    &self.workdir,
                    &self.qioqio_home,
                    &loaded,
                    args.as_deref(),
                )?;
                Ok(SlashOutcome::Output(out))
            }
            SlashCommand::Hooks => {
                self.telemetry.sync_profile(self.profile.clone());
                self.telemetry.set_plan_mode(self.plan_plugin.is_active());
                let snap = self.telemetry.collect(None).await;
                Ok(SlashOutcome::Output(
                    crate::interactive::inspect_catalog::format_hooks_report_with_workspace(
                        &self.profile,
                        &snap,
                        Some(&self.workdir),
                    ),
                ))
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
                self.prepare_distill_slash(raw_name.as_deref()).await
            }
            SlashCommand::ConfirmDistill(pending) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::DistillActiveTurnRejected));
                }
                self.confirm_distill_create_slash(&pending).await
            }
            SlashCommand::Curate(arg) => self.run_curate_slash(arg.as_deref(), has_active_turn).await,
            SlashCommand::ConfirmCurate(plan) => self.confirm_curate_slash(plan, has_active_turn).await,
            SlashCommand::Goal(text) => self.run_goal_slash(text.as_deref()).await,
            SlashCommand::ConfirmSkillPatch(pending) => {
                if has_active_turn {
                    bail!("{}", tr(self.locale, TextKey::DistillActiveTurnRejected));
                }
                self.confirm_skill_patch_slash(pending).await
            }
            SlashCommand::History(query) => self.run_history_slash(query),
            SlashCommand::Seed(raw) => self.execute_seed_slash(&raw).await,
            SlashCommand::Plan(arg) => {
                let mut no_turn = None;
                self.execute_plan_slash(arg.as_deref(), &mut no_turn).await
            }
            SlashCommand::Approve => self.execute_approve_slash(has_active_turn).await,
            SlashCommand::Mode(arg) => self.execute_mode_slash(arg.as_deref(), has_active_turn).await,
            SlashCommand::Scenario(arg) => self.execute_scenario_slash(arg.as_deref()).await,
            SlashCommand::Undo => self.execute_turn05_undo(has_active_turn).await,
            SlashCommand::Focus(target) => self.execute_focus_slash(target.as_deref()).await,
            SlashCommand::Kill(agent_id) => self.execute_kill_slash(&agent_id).await,
            SlashCommand::Spawn(raw) => self.execute_spawn_slash(&raw, has_active_turn).await,
            SlashCommand::Team(raw) => self.execute_team_slash(raw.as_deref(), has_active_turn).await,
            SlashCommand::Retest(target) => self.execute_retest_slash(target.as_deref()).await,
            SlashCommand::Graph => self.execute_graph_slash().await,
            SlashCommand::Detach => self.execute_detach_slash().await,
            _ => unreachable!("non-ux slash routed elsewhere"),
        }
    }

}


/// Renders `/sandbox` status: badge, tier, OS backend, and session write grants.
fn format_sandbox_status_text(status: &SandboxStatus, locale: Locale) -> String {
    let badge = status.mode.badge(status.backend == "os");
    let grants = if status.session_allowed_paths.is_empty() {
        tr(locale, TextKey::SandboxNoGrants).to_owned()
    } else {
        status.session_allowed_paths.join(", ")
    };
    tr(locale, TextKey::SandboxStatusFmt)
        .replace("{badge}", &badge)
        .replace("{mode}", &status.mode.to_string())
        .replace("{backend}", &status.backend)
        .replace("{grants}", &grants)
}

fn format_sandbox_switched_text(status: &SandboxStatus, locale: Locale) -> String {
    let badge = status.mode.badge(status.backend == "os");
    tr(locale, TextKey::SandboxSwitchedFmt)
        .replace("{badge}", &badge)
        .replace("{mode}", &status.mode.to_string())
}

fn parse_tool_todo_progress(raw: &str) -> Option<Option<(usize, usize)>> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    if let Some(prog) = val.get("progress") {
        let total = prog.get("total").and_then(serde_json::Value::as_u64)? as usize;
        let done = prog.get("done").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
        return Some((total > 0).then_some((done, total)));
    }
    let arr = val
        .get("todos")
        .or_else(|| val.get("steps"))
        .and_then(serde_json::Value::as_array)?;
    if arr.is_empty() {
        return Some(None);
    }
    let done = arr
        .iter()
        .filter(|item| {
            matches!(
                item.get("status")
                    .and_then(serde_json::Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("completed" | "done" | "finished")
            )
        })
        .count();
    Some(Some((done, arr.len())))
}

mod submit;
