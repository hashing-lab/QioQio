//! The Desktop stdio adapter for the same interactive runtime used by CLI chat.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, Read as _};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    EventEnvelope, EventPayload, ExecutorKind, ExecutorKindTag, SessionId, SteeringMessage,
};
use qioqio_daemon::local_session::{
    LocalApproval, LocalBackgroundJob, LocalBlackboardEntry, LocalSessionAction, LocalSessionInput,
    LocalSessionOutput, LocalSessionStart, LocalSessionStatus, LocalWorkMode,
};
use qioqio_plugins::m14_frontier_ledger::is_entry_stale;
use qioqio_plugins::m10_safety_guard::{
    ApprovalResponse, AskUserResponse, parse_read_scope_approval_question,
};
use qioqio_profiles::AcpPermissionPolicyConfig;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::policy::{ScenarioSwitchController, SecretRedactor};
use crate::ui_core::ApprovalTier;
use crate::ui_core::semantic_blocks::classify_hitl_approval;
use crate::wiring::stream_json::{write_line, write_model_update, write_persisted_event};

use super::controller::{
    ActorMessage, ControllerConfig, ControllerEvent, ControllerSpawnOptions,
    InteractiveSessionController,
};
use super::controller_spawn::spawn_hosted_controller;
use super::file_picker::extract_and_expand_at_references;
use super::hitl::HitlUiRequest;
use super::hosted_state::HostedSessionOptions;

pub(super) async fn serve(
    mut config: ControllerConfig,
    options: ControllerSpawnOptions,
    profiles: BTreeMap<String, qioqio_profiles::ProfileConfig>,
) -> Result<()> {
    let mut input = read_stdio();
    let start: LocalSessionStart = next_message(&mut input)
        .await?
        .context("Desktop session start frame missing")?;
    if let LocalSessionAction::RoomSession {
        members,
        default_target_member_id,
    } = start.action
    {
        return super::room_host::serve_room(
            config,
            options,
            profiles,
            start.work_mode,
            start.previous_scenario,
            members,
            default_target_member_id,
            input,
        )
        .await;
    }
    let Some(session_dir) = &config.session_dir else {
        bail!("Desktop sessions require --session-dir");
    };
    if config.resume.is_none() && session_dir.join("events.jsonl").is_file() {
        config.resume = Some(session_dir.join("events.jsonl"));
    }
    config.initial_prompt = None;
    let hosted = HostedSessionOptions {
        work_mode: start.work_mode,
        previous_scenario: start.previous_scenario,
        profiles,
        read_only_only: false,
        shared_blackboard: None,
        room_member_role: None,
    };
    let (controller, events, hitl) = spawn_hosted_controller(config, options, hosted).await?;
    let switch = controller
        .hosted_scenario_switch
        .clone()
        .context("Desktop scenario controller missing")?;
    let redactor = controller.secret_redactor();
    let mut host = LocalHost {
        controller,
        switch,
        redactor,
        events,
        hitl,
        input,
    };
    let result = host.run(start.action).await;
    // Closing approval replies before shutdown also releases callers suspended in M06.
    host.hitl.close();
    while host.hitl.try_recv().is_ok() {}
    let _ = host.persist_external_read_grants();
    host.controller.shutdown().await?;
    qioqio_tools::explicit_read_grants::clear_session_read_grants(host.controller.session_id());
    result?;
    write_line(&LocalSessionOutput::LocalDone)
}

struct LocalHost {
    controller: InteractiveSessionController,
    switch: Arc<ScenarioSwitchController>,
    redactor: SecretRedactor,
    events: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl: mpsc::Receiver<HitlUiRequest>,
    input: mpsc::Receiver<Result<String>>,
}

impl LocalHost {
    async fn run(&mut self, action: LocalSessionAction) -> Result<()> {
        self.write_status().await?;
        match action {
            LocalSessionAction::Turn {
                prompt,
                client_msg_id,
            } => self.run_turn(prompt, client_msg_id).await,
            LocalSessionAction::SwitchScenario { scenario } => self.select_scenario(scenario).await,
            LocalSessionAction::ReadBlackboard => self.write_blackboard().await,
            LocalSessionAction::WriteBlackboard { key, value } => {
                self.save_user_note(key, value).await?;
                self.write_blackboard().await?;
                self.write_status().await
            }
            LocalSessionAction::RoomSession { .. } => {
                bail!("RoomSession is dispatched before LocalHost initialization")
            }
        }
    }

    async fn select_scenario(&mut self, scenario: String) -> Result<()> {
        let switch = Arc::clone(&self.switch);
        let session_id = self.controller.session_id().clone();
        let change = switch.switch_by_user(&scenario, &session_id);
        tokio::pin!(change);
        let mut approvals = HashMap::new();
        loop {
            tokio::select! {
                result = &mut change => {
                    if let Err(message) = result {
                        write_line(&LocalSessionOutput::LocalNotice {
                            message: self.redactor.redact_str(&message),
                        })?;
                    }
                    return self.write_status().await;
                }
                Some(req) = self.hitl.recv() => self.show_approval(req, &mut approvals)?,
                control = next_message(&mut self.input) => {
                    let control = control?;
                    if let Some(LocalSessionInput::SetWorkMode { work_mode }) = control {
                        self.apply_live_work_mode(work_mode, &mut approvals).await?;
                    } else if resolve_control(control, &mut approvals) {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn prepare_turn_prompt(&self, prompt: &str) -> Result<String> {
        let profile = self.switch.current_profile();
        if (self.controller.is_plan_mode() || profile.sandbox.read_only_rootfs)
            && profile.roles.values().any(|role| match role.executor {
                ExecutorKindTag::Native => false,
                ExecutorKindTag::Acp => !matches!(
                    role.resolve_acp(&profile.acp_templates)
                        .ok()
                        .and_then(|resolved| resolved.acp_permission_policy),
                    Some(
                        AcpPermissionPolicyConfig::ApproveSafeOnly
                            | AcpPermissionPolicyConfig::ApproveSafeAndBlackboard
                            | AcpPermissionPolicyConfig::DenyAll
                    )
                ),
                ExecutorKindTag::GenericCli => true,
            })
        {
            bail!("Select the native backend to run a read-only Desktop session");
        }
        let session_id = self.controller.session_id();
        let expanded = extract_and_expand_at_references(self.controller.workdir(), prompt);
        if !expanded.references.is_empty() {
            let paths: Vec<_> = expanded
                .references
                .iter()
                .map(|r| r.canonical_path.clone())
                .collect();
            self.switch
                .hosted_state()
                .context("Desktop session state missing")?
                .save_read_grants(paths.iter().cloned())?;
            qioqio_tools::explicit_read_grants::grant_session_read_paths(session_id, paths);
        }
        Ok(expanded.expanded_prompt)
    }

    async fn run_turn(&mut self, prompt: String, client_msg_id: Option<String>) -> Result<()> {
        if prompt.trim().is_empty() {
            bail!("Desktop turn prompt is empty");
        }
        self.switch.route_hosted_plugins(&prompt);
        self.write_status().await?;
        let expanded_prompt = self.prepare_turn_prompt(&prompt)?;
        self.write_blackboard().await?;
        // Drain any leftover controller events before starting the new hosted turn so stale
        // `HostedTurnFinished` notifications cannot bleed across turns.
        while self.events.try_recv().is_ok() {}
        let mut turn_metadata = BTreeMap::new();
        if let Some(msg_id) = client_msg_id.filter(|s| !s.trim().is_empty()) {
            turn_metadata.insert(
                qioqio_core::USER_INPUT_CLIENT_MSG_ID_KEY.to_owned(),
                json!(msg_id),
            );
        }
        self.controller
            .actor_tx
            .send(ActorMessage::HostedPrompt {
                prompt: self.redactor.redact_str(&expanded_prompt),
                metadata: turn_metadata,
            })
            .map_err(|_| anyhow!("Desktop session controller stopped"))?;

        let mut approvals = HashMap::new();
        let children = &self.switch.hosted_state().context("Missing Desktop session")?.children;
        let mut attempts = HashMap::new();
        let mut cancelled = false;
        let mut hitl_closed = false;
        let mut last_bg_jobs: Vec<LocalBackgroundJob> = Vec::new();
        let mut bg_poll = tokio::time::interval(std::time::Duration::from_secs(2));
        bg_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = bg_poll.tick(), if !cancelled => {
                    self.write_background_jobs_if_changed(&mut last_bg_jobs).await?;
                    children.report_all(&self.redactor).await?;
                }
                event = self.events.recv() => match event.context("Desktop session controller stopped")? {
                    ControllerEvent::ModelStream { request_id, update } => {
                        write_model_update(&mut attempts, request_id, update)?;
                    }
                    ControllerEvent::EventObserved(event) => {
                        if let EventPayload::UserInput { metadata, .. } = &event.payload {
                            write_line(&LocalSessionOutput::UserInputPersisted {
                                client_msg_id: metadata
                                    .get(qioqio_core::USER_INPUT_CLIENT_MSG_ID_KEY)
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                event_id: event.id.as_str().to_owned(),
                                parent_event_id: event
                                    .parent_id
                                    .as_ref()
                                    .map(|p| p.as_str().to_owned()),
                            })?;
                        }
                        if let EventPayload::BlackboardMutation { key, op, .. } = &event.payload {
                            let kind = self.controller.blackboard().read(key).await?.map(|entry| entry.kind);
                            write_line(&LocalSessionOutput::LocalBlackboardMutation {
                                key: self.redactor.redact_str(key),
                                kind,
                                op: *op,
                            })?;
                            self.write_blackboard().await?;
                            self.write_status().await?;
                        }
                        if let EventPayload::ExternalAgentOutput { executor_id, stream, .. } = &event.payload {
                            match stream.as_str() {
                                "subagent_progress" => children.report(executor_id, false, &self.redactor).await?,
                                "subagent_settled" => children.report(executor_id, true, &self.redactor).await?,
                                _ => {}
                            }
                        }
                        let should_refresh_bg = matches!(
                            &event.payload,
                            EventPayload::ToolResult { .. } | EventPayload::ToolCall { .. }
                        );
                        write_persisted_event(event.payload, &self.redactor, false)?;
                        if should_refresh_bg {
                            self.write_background_jobs_if_changed(&mut last_bg_jobs).await?;
                        }
                    }
                    ControllerEvent::ScenarioSwitched { .. } => self.write_status().await?,
                    ControllerEvent::HostedTurnFinished(result) => {
                        let _ = self.persist_external_read_grants();
                        self.write_background_jobs_if_changed(&mut last_bg_jobs).await?;
                        self.write_blackboard().await?;
                        self.write_status().await?;
                        if cancelled {
                            return Ok(());
                        }
                        let outcome = result.map_err(|message| anyhow!("{}", self.redactor.redact_str(&message)))?;
                        let redacted = self.redactor.redact_value(serde_json::to_value(outcome)?);
                        return write_line(&json!({ "type": "final_result", "result": redacted }));
                    }
                    ControllerEvent::SystemNotice(message) | ControllerEvent::ErrorNotice(message) => {
                        write_line(&LocalSessionOutput::LocalNotice {
                            message: self.redactor.redact_str(&message),
                        })?;
                    }
                    _ => (),
                },
                request = self.hitl.recv(), if !cancelled && !hitl_closed => {
                    match request {
                        Some(req) => self.show_approval(req, &mut approvals)?,
                        None => hitl_closed = true,
                    }
                }
                control = next_message(&mut self.input), if !cancelled => {
                    let control = control?;
                    if let Some(LocalSessionInput::MessageChild { session_id, request_id, message }) = control {
                        let delivery = children.send(&session_id, &request_id, &self.redactor.redact_str(&message)).await;
                        write_line(&LocalSessionOutput::LocalChildReceipt { session_id, request_id, delivery })?;
                    } else if let Some(LocalSessionInput::InspectBackgroundJob { job_id, tail_lines }) = control {
                        self.inspect_background_job(&job_id, tail_lines, &mut last_bg_jobs).await?;
                    } else if let Some(LocalSessionInput::KillBackgroundJob { job_id }) = control {
                        self.kill_background_job(&job_id, &mut last_bg_jobs).await?;
                    } else if let Some(LocalSessionInput::Steer { prompt }) = control {
                        let trimmed = prompt.trim();
                        if !trimmed.is_empty() {
                            let redacted = self.redactor.redact_str(trimmed);
                            self.controller
                                .session()
                                .push_steering(SteeringMessage::new(redacted, "user"))
                                .await?;
                        }
                    } else if let Some(LocalSessionInput::SetWorkMode { work_mode }) = control {
                        self.apply_live_work_mode(work_mode, &mut approvals).await?;
                    } else if resolve_control(control, &mut approvals) {
                        cancelled = true;
                        // Release any pending HITL/AskUser reply channels so blocked tool calls
                        // fail-closed immediately instead of deadlocking while waiting to cancel.
                        approvals.clear();
                        self.controller.cancel_turn().await?;
                    }
                }
            }
        }
    }

    async fn collect_background_jobs(&self) -> Vec<LocalBackgroundJob> {
        let mux = self.controller.mux_manager();
        let sid = self.controller.session_id().as_str().to_owned();
        mux.list_background_jobs_for_session(Some(&sid))
            .await
            .into_iter()
            .map(|job| LocalBackgroundJob {
                id: job.id,
                command: self.redactor.redact_str(&job.command),
                alive: job.alive,
                exit_code: job.exit_code,
                created_at_ms: job.created_at_ms,
                finished_at_ms: job.finished_at_ms,
                last_line: self.redactor.redact_str(&job.last_line),
                is_auto_background: job.is_auto_background,
            })
            .collect()
    }

    async fn write_background_jobs_if_changed(
        &self,
        last_sent: &mut Vec<LocalBackgroundJob>,
    ) -> Result<()> {
        let jobs = self.collect_background_jobs().await;
        if jobs != *last_sent {
            *last_sent = jobs.clone();
            write_line(&LocalSessionOutput::LocalBackgroundJobs { jobs })?;
        }
        Ok(())
    }

    async fn inspect_background_job(
        &self,
        job_id: &str,
        tail_lines: Option<usize>,
        last_sent: &mut Vec<LocalBackgroundJob>,
    ) -> Result<()> {
        let mux = self.controller.mux_manager();
        let sid = self.controller.session_id().as_str().to_owned();
        let jobs = self.collect_background_jobs().await;
        let alive = jobs.iter().any(|j| j.id == job_id && j.alive);
        if jobs != *last_sent {
            *last_sent = jobs.clone();
            write_line(&LocalSessionOutput::LocalBackgroundJobs { jobs })?;
        }
        match mux
            .capture_pane_for_session(job_id, tail_lines.or(Some(200)), Some(&sid))
            .await
        {
            Ok(raw) => write_line(&LocalSessionOutput::LocalBackgroundJobOutput {
                job_id: job_id.to_owned(),
                output: self.redactor.redact_str(&raw),
                alive,
                error: None,
            }),
            Err(err) => write_line(&LocalSessionOutput::LocalBackgroundJobOutput {
                job_id: job_id.to_owned(),
                output: String::new(),
                alive,
                error: Some(self.redactor.redact_str(&err.to_string())),
            }),
        }
    }

    async fn kill_background_job(
        &self,
        job_id: &str,
        last_sent: &mut Vec<LocalBackgroundJob>,
    ) -> Result<()> {
        let mux = self.controller.mux_manager();
        let sid = self.controller.session_id().as_str().to_owned();
        let error = mux
            .kill_session_for_session(job_id, Some(&sid))
            .await
            .err()
            .map(|e| self.redactor.redact_str(&e.to_string()));
        let jobs = self.collect_background_jobs().await;
        *last_sent = jobs.clone();
        write_line(&LocalSessionOutput::LocalBackgroundJobs { jobs })?;
        write_line(&LocalSessionOutput::LocalBackgroundJobOutput {
            job_id: job_id.to_owned(),
            output: String::new(),
            alive: false,
            error,
        })
    }

    async fn write_status(&self) -> Result<()> {
        let snapshot = self.controller.collect_telemetry().await;
        let context = crate::ui_core::ContextInspectorData::from_telemetry(&snapshot);
        let mut context_breakdown: Vec<_> = context.cost_rows().iter().map(
            |(label, tokens, pct)| format!("{label} · {tokens} tokens ({pct:.1}%)"),
        ).collect();
        context_breakdown.push(format!(".spills saved {} bytes", context.spill_saved_bytes));
        let progress = snapshot.modules.frontier_progress;
        let facts_count = self
            .controller
            .blackboard()
            .list(BlackboardQuery {
                kind: Some(BlackboardEntryKind::Fact),
                top_k: 256,
                ..Default::default()
            })
            .await?
            .len();
        write_line(&LocalSessionOutput::LocalStatus {
            status: LocalSessionStatus {
                scenario: snapshot.modules.scenario,
                scenario_locked_by_user: self.switch.is_user_locked(),
                work_mode: self.work_mode(),
                enabled_modules: snapshot.modules.enabled,
                context_used_tokens: snapshot.context.used_tokens,
                context_window_tokens: snapshot.context.window_tokens,
                context_breakdown,
                prefix_guard_epochs: snapshot.context.prefix_guard_epochs,
                frontier_covered: progress.as_ref().map_or(0, |p| p.covered),
                frontier_total: progress.map_or(0, |p| p.total),
                facts_count,
                findings_count: snapshot.modules.blackboard_findings_count,
            },
        })
    }

    fn work_mode(&self) -> LocalWorkMode {
        if self.controller.is_plan_mode() {
            return LocalWorkMode::Plan;
        }
        match self.controller.interaction_mode() {
            super::mode_switch::InteractionMode::Auto => LocalWorkMode::Auto,
            super::mode_switch::InteractionMode::FullAccess => LocalWorkMode::FullAccess,
            _ => LocalWorkMode::Act,
        }
    }

    async fn apply_live_work_mode(
        &self,
        work_mode: LocalWorkMode,
        pending: &mut HashMap<String, PendingReply>,
    ) -> Result<()> {
        self.controller.set_shared_work_mode(work_mode);
        if work_mode == LocalWorkMode::FullAccess {
            let approval_ids: Vec<String> = pending
                .iter()
                .filter_map(|(id, reply)| match reply {
                    PendingReply::Approval(_) => Some(id.clone()),
                    PendingReply::Question { is_approval: true, .. } => Some(id.clone()),
                    PendingReply::Question { is_approval: false, .. } => None,
                })
                .collect();
            for id in approval_ids {
                if let Some(reply) = pending.remove(&id) {
                    match reply {
                        PendingReply::Approval(reply) => {
                            let _ = reply.send(ApprovalResponse {
                                approved: true,
                                note: Some("full-access-mode".to_owned()),
                            });
                        }
                        PendingReply::Question { reply, options, .. } => {
                            let _ = reply.send(AskUserResponse {
                                answered: !options.is_empty(),
                                answer: options.into_iter().next().unwrap_or_default(),
                            });
                        }
                    }
                }
            }
        }
        self.write_status().await
    }

    async fn write_blackboard(&self) -> Result<()> {
        let entries = self
            .controller
            .blackboard()
            .list(BlackboardQuery {
                top_k: 64,
                ..Default::default()
            })
            .await?;
        let entries = entries
            .into_iter()
            .map(|entry| {
                let stale = is_entry_stale(&entry);
                let preview = entry
                    .value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| entry.value.to_string());
                LocalBlackboardEntry {
                    key: self.redactor.redact_str(&entry.key),
                    owner: self.redactor.redact_str(entry.author.as_str()),
                    status: if stale {
                        "stale".to_owned()
                    } else {
                        match entry.layer {
                            BlackboardLayer::Core => "core",
                            BlackboardLayer::Working => "working",
                            BlackboardLayer::Archive => "archive",
                        }
                        .to_owned()
                    },
                    kind: entry.kind,
                    preview: self
                        .redactor
                        .redact_str(&preview)
                        .chars()
                        .take(160)
                        .collect(),
                }
            })
            .collect();
        write_line(&LocalSessionOutput::LocalBlackboard { entries })
    }

    async fn save_user_note(&self, key: String, value: String) -> Result<()> {
        let key = key.trim();
        if key.is_empty() || key.len() > 256 {
            bail!("Blackboard key must contain between 1 and 256 bytes");
        }
        let layer = BlackboardLayer::Working;
        let kind = BlackboardEntryKind::Hint;
        let author = AgentId::from_string("user");
        self.controller
            .blackboard()
            .write(BlackboardEntry::new(
                key,
                layer,
                kind,
                Value::String(self.redactor.redact_str(value.trim())),
                author.clone(),
            ))
            .await?;
        self.controller
            .session()
            .append_event(EventEnvelope::new(
                None,
                author.clone(),
                ExecutorKind::Native,
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::Write,
                    key: key.to_owned(),
                    layer,
                    author,
                },
            ))
            .await?;
        write_line(&LocalSessionOutput::LocalBlackboardMutation {
            key: self.redactor.redact_str(key),
            kind: Some(kind),
            op: BlackboardOp::Write,
        })
    }

    fn show_approval(
        &self,
        request: HitlUiRequest,
        pending: &mut HashMap<String, PendingReply>,
    ) -> Result<()> {
        let mode = self.work_mode();
        let auto = mode == LocalWorkMode::Auto;
        let full_access = mode == LocalWorkMode::FullAccess;
        let id = format!("local-hitl-{}", SessionId::new());
        let (approval, reply) = match request {
            HitlUiRequest::Approve { request, reply } => {
                let high_risk = classify_hitl_approval(&request) == ApprovalTier::HighRisk;
                if full_access {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("full-access-mode".to_owned()),
                    });
                    return Ok(());
                }
                if auto && !high_risk && request.tool_name != "switch_scenario" {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("auto-mode-standard".to_owned()),
                    });
                    return Ok(());
                }
                let target = crate::ui_core::semantic_blocks::summarize_tool_target(
                    &request.tool_name,
                    &request.arguments,
                );
                (
                    LocalApproval {
                        id,
                        high_risk,
                        tool: Some(request.tool_name),
                        question: self.redactor.redact_str(&request.reason),
                        target: Some(self.redactor.redact_str(&target)),
                        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
                        multi_select: false,
                        default_choice: Some(usize::from(high_risk)),
                        allow_once_choice: Some(0),
                        member_id: None,
                        member_handle: None,
                    },
                    PendingReply::Approval(reply),
                )
            }
            HitlUiRequest::AskUser { request, reply } => {
                let sandbox = request.question.starts_with("Sandbox ")
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "1) Allow once");
                let read_scope = parse_read_scope_approval_question(&request.question).filter(
                    |_| {
                        request
                            .options
                            .first()
                            .is_some_and(|option| option == "1) Allow once")
                    },
                );
                let high_risk_confirmation = request.high_risk
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "y) Confirm Allow");
                let is_approval = sandbox || read_scope.is_some() || high_risk_confirmation;
                // Limit-override prompts (`BUDGET_OVERRIDE_APPROVAL_PREFIX`) intentionally stay as
                // fused Composer `AskUserCard`s (`allow_once_choice: None`) so all 3 choices
                // (Extend / Remove for session / Stop) plus free-text guidance render inline in
                // the chat composer, while `high_risk: true` prevents Auto mode from auto-skipping.
                if (full_access && is_approval)
                    || (auto && !request.high_risk && (sandbox || read_scope.is_some()))
                {
                    let _ = reply.send(AskUserResponse {
                        answered: true,
                        answer: request.options[0].clone(),
                    });
                    return Ok(());
                }
                let default_choice = request.default_option.as_ref().and_then(|default| {
                    request.options.iter().position(|option| option == default)
                });
                let (tool, target) = if let Some((read_tool, read_target)) = read_scope {
                    (Some(read_tool), Some(self.redactor.redact_str(&read_target)))
                } else {
                    ((sandbox || high_risk_confirmation).then(|| "sandbox".to_owned()), None)
                };
                (
                    LocalApproval {
                        id,
                        high_risk: request.high_risk,
                        tool,
                        question: self.redactor.redact_str(&request.question),
                        target,
                        options: request
                            .options
                            .iter()
                            .map(|s| self.redactor.redact_str(s))
                            .collect(),
                        multi_select: !is_approval && request.multi_select,
                        default_choice,
                        allow_once_choice: is_approval.then_some(0),
                        member_id: None,
                        member_handle: None,
                    },
                    PendingReply::Question {
                        reply,
                        options: request.options,
                        is_approval,
                    },
                )
            }
        };
        pending.insert(approval.id.clone(), reply);
        write_line(&LocalSessionOutput::LocalApproval { approval })
    }

    fn persist_external_read_grants(&self) -> Result<()> {
        let Some(hosted) = self.switch.hosted_state() else {
            return Ok(());
        };
        let sid = self.controller.session_id();
        let paths = qioqio_tools::explicit_read_grants::list_session_external_read_paths(sid);
        let allow_all =
            qioqio_tools::explicit_read_grants::is_session_external_reads_all_granted(sid);
        if !paths.is_empty() || allow_all {
            hosted.save_external_read_grants(paths, allow_all)?;
        }
        Ok(())
    }
}

enum PendingReply {
    Approval(oneshot::Sender<ApprovalResponse>),
    Question {
        reply: oneshot::Sender<AskUserResponse>,
        options: Vec<String>,
        is_approval: bool,
    },
}

fn resolve_control(
    input: Option<LocalSessionInput>,
    pending: &mut HashMap<String, PendingReply>,
) -> bool {
    match input {
        Some(LocalSessionInput::Resolve {
            request_id,
            choice,
            answer,
        }) => {
            if let Some(reply) = pending.remove(&request_id) {
                match reply {
                    PendingReply::Approval(reply) => {
                        let _ = reply.send(ApprovalResponse {
                            approved: choice == Some(0),
                            note: (choice != Some(0)).then(|| "denied by operator".to_owned()),
                        });
                    }
                    PendingReply::Question { reply, options, .. } => {
                        let resolved = answer
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .or_else(|| choice.and_then(|idx| options.get(idx)).cloned());
                        let _ = reply.send(AskUserResponse {
                            answered: resolved.is_some(),
                            answer: resolved.unwrap_or_default(),
                        });
                    }
                }
            }
            false
        }
        Some(
            LocalSessionInput::MessageChild { .. }
            | LocalSessionInput::InspectBackgroundJob { .. }
            | LocalSessionInput::KillBackgroundJob { .. }
            | LocalSessionInput::Steer { .. }
            | LocalSessionInput::SetWorkMode { .. }
            | LocalSessionInput::RoomSend { .. }
            | LocalSessionInput::RoomSteer { .. }
            | LocalSessionInput::RoomCancelMember { .. }
            | LocalSessionInput::RoomUpsertMember { .. }
            | LocalSessionInput::RoomRemoveMember { .. }
            | LocalSessionInput::RoomResetMember { .. }
            | LocalSessionInput::RoomSetDefaultTarget { .. }
            | LocalSessionInput::RoomRewind { .. },
        ) => false,
        Some(LocalSessionInput::Cancel | LocalSessionInput::RoomClose) | None => {
            true
        }
    }
}

fn read_stdio() -> mpsc::Receiver<Result<String>> {
    let (tx, rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let max = qioqio_daemon::MAX_FRAME_BYTES;
            let mut line = String::new();
            let frame = match stdin.by_ref().take((max + 1) as u64).read_line(&mut line) {
                Ok(0) => break,
                Ok(bytes) if bytes <= max => Ok(line),
                Ok(_) => Err(anyhow!("Desktop stdin frame is too large")),
                Err(err) => Err(err.into()),
            };
            let stop = frame.is_err();
            if tx.blocking_send(frame).is_err() || stop {
                break;
            }
        }
    });
    rx
}

pub(super) async fn next_message<T: serde::de::DeserializeOwned>(
    input: &mut mpsc::Receiver<Result<String>>,
) -> Result<Option<T>> {
    input
        .recv()
        .await
        .map(|frame| serde_json::from_str(&frame?).context("invalid Desktop stdin frame"))
        .transpose()
}
