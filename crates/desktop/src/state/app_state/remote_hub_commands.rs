//! Non-intrusive background RPC command handlers for Mobile & Browser Remote Hub.
//!
//! Every remote command mutates and dispatches strictly against its target `thread_id` without
//! changing Desktop's `active_thread_id`, `primary_mode`, navigation stack, composer chips, or
//! embedded terminal focus.

use std::path::Path;

use chrono::Utc;
use gpui_kit::Context;
use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteApprovalDecision, RemoteContextChip, RemoteThreadSummary,
    fs_browse,
};
use uuid::Uuid;

use crate::domain::{
    ApprovalDecision, DEFAULT_DESKTOP_SCENARIO_ID, NO_PROJECT_ID, PlanStatus, Project,
    SessionStatus, Thread, TimelineItem, WorkMode, WorkspaceStrategy,
    normalize_desktop_scenario_id, read_project_profile_module_option_overrides,
    read_project_profile_module_overrides,
};
use crate::infra::config::DesktopConfig;
use crate::infra::env_check::is_forbidden_abuse_provider_id;
use crate::infra::git::{
    compute_canonical_worktree_path, detect_git_branch, git_worktree_add, inspect_workspace_git,
    resolve_existing_dir,
};
use crate::infra::service::AgentBackend;
use crate::state::remote_bridge::DesktopRemoteCommand;

use super::remote_hub_catalog::{
    local_project_roots, parse_reasoning_effort_input, parse_work_mode_input,
    resolve_agent_backend_input,
};
use super::remote_hub_thread_ops::convert_remote_chips;
use super::{AppState, local_hhmm_now};

impl AppState {
    pub(crate) fn handle_remote_bridge_command(
        &mut self,
        cmd: DesktopRemoteCommand,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            DesktopRemoteCommand::CreateThread { req, reply } => {
                let res = self.execute_remote_create_thread(req, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::SetThreadConfig {
                thread_id,
                scenario,
                work_mode,
                model_id,
                agent_backend,
                reasoning_effort,
                reply,
            } => {
                let res = self.execute_remote_set_thread_config(
                    &thread_id,
                    scenario,
                    work_mode,
                    model_id,
                    agent_backend,
                    reasoning_effort,
                );
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::UpdateThreadMeta {
                thread_id,
                update,
                reply,
            } => {
                let res = self.execute_remote_update_thread_meta(&thread_id, update, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::DeleteThread { thread_id, reply } => {
                let res = self.execute_remote_delete_thread(&thread_id, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::ManageQueue {
                thread_id,
                action,
                msg_id,
                reply,
            } => {
                let res = self.execute_remote_manage_queue(&thread_id, action, msg_id, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::DismissErrorBanner {
                thread_id,
                banner_id,
                reply,
            } => {
                let res = self.execute_remote_dismiss_error_banner(&thread_id, &banner_id, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::SendPrompt {
                thread_id,
                prompt,
                chips,
                target_member_ids,
                reply,
            } => {
                let res = self.execute_remote_send_prompt(
                    &thread_id,
                    &prompt,
                    chips,
                    target_member_ids,
                    cx,
                );
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::ResolveApproval {
                thread_id,
                card_id,
                decision,
                reply,
            } => {
                let res = self.execute_remote_resolve_approval(&thread_id, &card_id, decision);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::AnswerQuestion {
                thread_id,
                card_id,
                selected_ids,
                custom_note,
                reply,
            } => {
                let res = self.execute_remote_answer_question(
                    &thread_id,
                    &card_id,
                    selected_ids,
                    custom_note,
                );
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::ResolvePlan {
                thread_id,
                card_id,
                approve,
                reply,
            } => {
                let res = self.execute_remote_resolve_plan(&thread_id, &card_id, approve, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::RewindThread {
                thread_id,
                target_message_id,
                revert_files,
                reply,
            } => {
                self.execute_remote_rewind_thread(
                    &thread_id,
                    &target_message_id,
                    revert_files,
                    reply,
                    cx,
                );
            }
            DesktopRemoteCommand::CancelTurn { thread_id, reply } => {
                if !self.store.threads.iter().any(|t| t.id == thread_id) {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(format!(
                        "thread '{thread_id}' not found"
                    ))));
                    return;
                }
                self.store.stop_thread(&thread_id);
                let _ = reply.send(Ok(()));
            }
            DesktopRemoteCommand::CompactThread { thread_id, reply } => {
                if !self.store.threads.iter().any(|t| t.id == thread_id) {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(format!(
                        "thread '{thread_id}' not found"
                    ))));
                    return;
                }
                if self.store.is_room_thread(&thread_id) {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(
                        "multi-agent rooms manage memory per member and do not support single-session compaction".to_owned(),
                    )));
                    return;
                }
                self.request_context_compaction_for_thread(thread_id, None, cx);
                let _ = reply.send(Ok(()));
            }
            DesktopRemoteCommand::GitThreadAction {
                thread_id,
                action,
                path,
                message,
                branch,
                stage_all_if_none,
                reply,
            } => {
                let res = self.execute_remote_git_action(
                    &thread_id,
                    action,
                    path,
                    message,
                    branch,
                    stage_all_if_none,
                    cx,
                );
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::MutateThreadTask {
                thread_id,
                action,
                item_id,
                title,
                reply,
            } => {
                let res =
                    self.execute_remote_mutate_task(&thread_id, action, item_id, title, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::RewindSessionEvent {
                thread_id,
                event_id,
                reply,
            } => {
                let res = self.execute_remote_rewind_session_event(&thread_id, &event_id, cx);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::UpsertSchedule { schedule, reply } => {
                self.execute_remote_upsert_schedule(schedule, reply, cx);
            }
            DesktopRemoteCommand::ScheduleAction {
                schedule_id,
                action,
                reply,
            } => {
                self.execute_remote_schedule_action(&schedule_id, action, reply, cx);
            }
            DesktopRemoteCommand::ToggleModule {
                module_id,
                scope,
                project_id,
                thread_id,
                reply,
            } => {
                let res = self.execute_remote_toggle_module(
                    &module_id,
                    scope,
                    project_id,
                    thread_id,
                    cx,
                );
                let _ = reply.send(res);
            }
        }
    }

    fn execute_remote_send_prompt(
        &mut self,
        thread_id: &str,
        raw_prompt: &str,
        remote_chips: Vec<RemoteContextChip>,
        target_member_ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }
        let clean = raw_prompt.trim().to_owned();
        let chips = convert_remote_chips(remote_chips);
        if clean.is_empty() && chips.is_empty() {
            return Err(DaemonError::InvalidTarget(
                "prompt must not be empty".to_owned(),
            ));
        }
        if let Some(detail) = self.store.workspace_storage_error.clone() {
            return Err(DaemonError::Backend(format!(
                "workspace storage unavailable: {detail}"
            )));
        }
        self.store.invalidate_composer_suggestion(thread_id);

        if chips.is_empty()
            && let Some(cmd) = clean.split_whitespace().next()
            && cmd.starts_with('/')
            && let Some(handled) = self.try_handle_remote_slash(thread_id, cmd, &clean, cx)
        {
            return handled;
        }

        if self.store.is_room_thread(thread_id) {
            if self.store.rewind_in_flight.contains(thread_id) {
                return Err(DaemonError::InvalidTarget(
                    "rewind in progress for this room".to_owned(),
                ));
            }
            let target_override =
                (!target_member_ids.is_empty()).then_some(target_member_ids.as_slice());
            let Some(plan) = self.store.prepare_room_message_with_options(
                thread_id,
                &clean,
                Some(chips),
                target_override,
            ) else {
                return Err(DaemonError::InvalidTarget(
                    "no matching room recipient available for prompt".to_owned(),
                ));
            };
            self.execute_room_dispatch_plan(plan, cx);
            return Ok(());
        }

        let thread_backend = self.store.thread_agent_backend(thread_id);
        if !clean.starts_with('/') && thread_backend == AgentBackend::Native {
            let model_id = self
                .store
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| self.store.config.default_model_id.clone());
            if !self.store.has_gateway_pool_model(&model_id)
                && let Some(owner_acp) = self.store.find_cross_acp_model_owner(&model_id)
            {
                return Err(DaemonError::InvalidTarget(format!(
                    "model '{model_id}' requires the {} agent",
                    owner_acp.short_label()
                )));
            }
        }

        let maybe_job = self
            .store
            .prepare_turn_for_thread_with_chips(thread_id, &clean, chips)
            .map_err(DaemonError::Backend)?;
        cx.notify();
        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
        Ok(())
    }

    fn try_handle_remote_slash(
        &mut self,
        thread_id: &str,
        cmd: &str,
        trimmed: &str,
        cx: &mut Context<Self>,
    ) -> Option<DaemonResult<()>> {
        match cmd {
            "/plan" | "/act" | "/auto" | "/full-access" | "/full_access" => {
                let mode = match cmd {
                    "/plan" => WorkMode::Plan,
                    "/act" => WorkMode::Act,
                    "/auto" => WorkMode::Auto,
                    _ => WorkMode::FullAccess,
                };
                self.set_thread_work_mode_by_id(thread_id, mode);
                cx.notify();
                Some(Ok(()))
            }
            "/mode" => {
                let arg = trimmed.strip_prefix("/mode").unwrap_or("").trim();
                let current = self
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .map(|t| t.work_mode)
                    .unwrap_or(self.store.config.default_work_mode);
                let next = match arg.to_ascii_lowercase().as_str() {
                    "act" => Ok(WorkMode::Act),
                    "plan" => Ok(WorkMode::Plan),
                    "auto" => Ok(WorkMode::Auto),
                    "full_access" | "full-access" | "fullaccess" | "yolo" => {
                        Ok(WorkMode::FullAccess)
                    }
                    "next" => Ok(current.next()),
                    other => Err(DaemonError::InvalidTarget(format!(
                        "unsupported /mode argument '{other}'"
                    ))),
                };
                match next {
                    Ok(mode) => {
                        self.set_thread_work_mode_by_id(thread_id, mode);
                        cx.notify();
                        Some(Ok(()))
                    }
                    Err(err) => Some(Err(err)),
                }
            }
            "/scenario" => {
                let target = trimmed.strip_prefix("/scenario").unwrap_or("").trim();
                if target.is_empty() {
                    return Some(Err(DaemonError::InvalidTarget(
                        "usage: /scenario <id>".to_owned(),
                    )));
                }
                self.store.set_thread_scenario(thread_id, target);
                cx.notify();
                Some(Ok(()))
            }
            "/compact" => {
                let arg = trimmed.strip_prefix("/compact").unwrap_or("").trim();
                let target_tokens = if arg.is_empty() {
                    None
                } else {
                    match arg.parse::<usize>().ok().filter(|n| *n > 0) {
                        Some(n) => Some(n),
                        None => {
                            return Some(Err(DaemonError::InvalidTarget(
                                "invalid /compact token budget".to_owned(),
                            )));
                        }
                    }
                };
                self.request_context_compaction_for_thread(
                    thread_id.to_owned(),
                    target_tokens,
                    cx,
                );
                Some(Ok(()))
            }
            _ => None,
        }
    }

    fn set_thread_work_mode_by_id(&mut self, thread_id: &str, mode: WorkMode) {
        self.store.set_thread_work_mode_only(thread_id, mode);
    }

    fn set_thread_status_by_id(&mut self, thread_id: &str, status: SessionStatus) {
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = status;
            t.updated_at = local_hhmm_now();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.store.db.upsert_thread(t);
            self.store.refresh_db_stats();
        }
    }

    fn execute_remote_resolve_approval(
        &mut self,
        thread_id: &str,
        card_id: &str,
        decision: RemoteApprovalDecision,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }
        let mapped = match decision {
            RemoteApprovalDecision::AllowOnce => ApprovalDecision::AllowOnce,
            RemoteApprovalDecision::AllowSession => ApprovalDecision::AllowSession,
            RemoteApprovalDecision::Deny => ApprovalDecision::Deny,
        };
        if self.store.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.store.resolve_local_approval(card_id, mapped);
            return Ok(());
        }
        if let Some(items) = self.store.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
                if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                    && id == card_id
                {
                    *resolution = Some(mapped);
                }
            }
            let _ = self.store.db.replace_thread_timeline(thread_id, items);
        }
        if self.store.active_thread_id.as_deref() == Some(thread_id)
            && let Some(bridge) = &self.store.active_harness_bridge
        {
            let approved = !matches!(mapped, ApprovalDecision::Deny);
            let _ = bridge.resolve_hitl(card_id, approved, Some(mapped.label().to_owned()));
        }
        let next_status = match mapped {
            ApprovalDecision::Deny => SessionStatus::Idle,
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowSessionAll
            | ApprovalDecision::AllowFullAccess => SessionStatus::Completed,
        };
        self.set_thread_status_by_id(thread_id, next_status);
        Ok(())
    }

    fn execute_remote_answer_question(
        &mut self,
        thread_id: &str,
        card_id: &str,
        selected_ids: Vec<String>,
        custom_note: String,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }
        if let Some(items) = self.store.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id,
                    selected_ids: cur_sel,
                    custom_note: cur_note,
                    submitted,
                    ..
                } = item
                    && id == card_id
                    && !*submitted
                {
                    *cur_sel = selected_ids.clone();
                    *cur_note = custom_note.clone();
                }
            }
        }
        if self.store.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.store
                .submit_local_answer(card_id, Some(custom_note.as_str()));
            return Ok(());
        }
        let mut daemon_answer: Option<String> = None;
        if let Some(items) = self.store.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id,
                    options,
                    selected_ids: cur_sel,
                    custom_note: cur_note,
                    submitted,
                    ..
                } = item
                    && id == card_id
                {
                    let selected_labels: Vec<String> = options
                        .iter()
                        .filter(|opt| cur_sel.iter().any(|sel| sel == &opt.id))
                        .map(|opt| opt.label.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    daemon_answer = match (selected_labels.is_empty(), cur_note.trim().is_empty()) {
                        (false, false) => {
                            Some(format!("{} — {}", selected_labels.join(", "), cur_note.trim()))
                        }
                        (false, true) => Some(selected_labels.join(", ")),
                        (true, false) => Some(cur_note.trim().to_owned()),
                        (true, true) => None,
                    };
                    *submitted = true;
                }
            }
            let _ = self.store.db.replace_thread_timeline(thread_id, items);
        }
        if card_id.starts_with("hitl-")
            && self.store.active_thread_id.as_deref() == Some(thread_id)
            && let Some(bridge) = &self.store.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, true, daemon_answer);
        }
        self.set_thread_status_by_id(thread_id, SessionStatus::Completed);
        Ok(())
    }

    fn execute_remote_create_thread(
        &mut self,
        req: qioqio_daemon::RemoteCreateThreadRequest,
        cx: &mut Context<Self>,
    ) -> DaemonResult<RemoteThreadSummary> {
        let requested_mode = req
            .work_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_work_mode_input)
            .transpose()?;

        let requested_agent = req
            .agent_backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                resolve_agent_backend_input(raw).ok_or_else(|| {
                    DaemonError::InvalidTarget(format!("unknown agent_backend '{raw}'"))
                })
            })
            .transpose()?;

        let requested_model = req
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref model) = requested_model
            && requested_agent != Some(AgentBackend::AcpAntigravity)
            && is_forbidden_abuse_provider_id(model)
        {
            return Err(DaemonError::Unauthorized(
                "forbidden provider or model id".to_owned(),
            ));
        }

        let workdir_override = req
            .workdir_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (proj_id, canonical_override_dir) = if let Some(raw_dir) = workdir_override {
            let proj_roots = local_project_roots(&self.store);
            let allowed_roots = fs_browse::resolve_allowed_roots(
                &self.store.config.remote_hub.allowed_browse_roots,
                &proj_roots,
            );
            let canonical_dir =
                fs_browse::validate_contained_path(Path::new(raw_dir), &allowed_roots)?;
            let pid = self.ensure_local_project_without_focus(&canonical_dir);
            (pid, Some(canonical_dir))
        } else if let Some(ref pid) = req.project_id {
            if pid == NO_PROJECT_ID {
                self.store.ensure_no_project_sentinel();
                (NO_PROJECT_ID.to_owned(), None)
            } else if self.store.projects.iter().any(|p| &p.id == pid) {
                (pid.clone(), None)
            } else {
                return Err(DaemonError::InvalidTarget(format!(
                    "project '{pid}' not found"
                )));
            }
        } else {
            let pid = self
                .store
                .active_thread()
                .map(|t| t.project_id.clone())
                .or_else(|| self.store.user_projects().next().map(|p| p.id.clone()))
                .unwrap_or_else(|| {
                    self.store.ensure_no_project_sentinel();
                    NO_PROJECT_ID.to_owned()
                });
            (pid, None)
        };

        let tid = format!("th-{}", &Uuid::new_v4().to_string()[..8]);
        if proj_id == NO_PROJECT_ID {
            let _ = DesktopConfig::ensure_session_scratch_dir(&tid);
        }

        let backend = requested_agent.unwrap_or(AgentBackend::Native);
        let model_id = requested_model.unwrap_or_else(|| {
            if backend == AgentBackend::Native {
                self.store.config.default_model_id.clone()
            } else {
                self.store.effective_turn_model_id(&tid, backend)
            }
        });
        let context_limit_tokens = self.store.known_model_context_limit(&model_id);
        let scenario = normalize_desktop_scenario_id(
            req.scenario
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_DESKTOP_SCENARIO_ID),
        );
        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("New thread")
            .to_owned();
        let now_ms = Utc::now().timestamp_millis();

        let mut workspace_strategy = WorkspaceStrategy::Local;
        if req.use_git_worktree
            && let Some(repo_dir) = self
                .store
                .projects
                .iter()
                .find(|p| p.id == proj_id)
                .filter(|p| !p.is_no_project_sentinel() && !p.is_remote())
                .and_then(|p| resolve_existing_dir(&p.root_path))
                .filter(|dir| detect_git_branch(dir).is_some())
        {
            let prefix = self.store.config.worktree_prefix.clone();
            let wt_root = self.store.config.resolve_worktree_root_dir();
            let short_id = &tid[..tid.len().min(12)];
            let branch = format!("{prefix}{short_id}");
            let wt_path = compute_canonical_worktree_path(&wt_root, &repo_dir, &branch);
            let created_wt = git_worktree_add(&repo_dir, &branch, &wt_path).map_err(|err| {
                DaemonError::Backend(format!("git worktree setup failed: {err}"))
            })?;
            workspace_strategy = WorkspaceStrategy::Worktree {
                branch,
                path: created_wt.display().to_string(),
            };
        }

        let title_source = if super::DesktopStore::is_default_draft_title(&title) {
            crate::domain::ThreadTitleSource::Provisional
        } else {
            crate::domain::ThreadTitleSource::UserLocked
        };
        let thread = Thread {
            id: tid.clone(),
            project_id: proj_id.clone(),
            title,
            title_source,
            pinned: false,
            status: SessionStatus::Idle,
            work_mode: requested_mode.unwrap_or(self.store.config.default_work_mode),
            workspace_strategy,
            model_id,
            agent_backend: backend,
            reasoning_effort: self.store.config.default_reasoning_effort,
            context_used_tokens: 0,
            context_limit_tokens,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "just now".to_string(),
            created_at_ms: now_ms,
            last_activity_ms: now_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: true,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: Some(scenario),
            room_config: None,
            synced_event_head_id: None,
            resume_pending: false,
        };
        let _ = self.store.db.upsert_thread(&thread);
        if let Some(proj) = self.store.projects.iter_mut().find(|p| p.id == proj_id) {
            proj.collapsed = false;
        }
        self.store.threads.insert(0, thread);
        self.store.timelines.insert(tid.clone(), Vec::new());
        self.store.diffs.insert(tid.clone(), Vec::new());
        self.store.thread_backends.insert(tid.clone(), backend);
        if let Some(ref canonical_dir) = canonical_override_dir {
            let snap = inspect_workspace_git(canonical_dir);
            self.store.apply_git_snapshot(&tid, snap);
        }
        self.store.refresh_db_stats();

        if let Some(prompt) = req
            .initial_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            self.execute_remote_send_prompt(&tid, &prompt, Vec::new(), Vec::new(), cx)?;
        }

        self.project_remote_thread_summary(&tid)
    }

    fn ensure_local_project_without_focus(&mut self, canonical: &Path) -> String {
        let root_str = canonical.display().to_string();
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("local-project")
            .to_string();
        let detected_branch = detect_git_branch(canonical).unwrap_or_else(|| "main".into());

        if let Some(existing) = self
            .store
            .projects
            .iter_mut()
            .find(|p| p.root_path == root_str)
        {
            existing.default_branch = detected_branch;
            existing.collapsed = false;
            if existing.module_overrides.is_empty() {
                existing.module_overrides = read_project_profile_module_overrides(canonical);
            }
            return existing.id.clone();
        }

        let id = format!("proj-{}", &Uuid::new_v4().to_string()[..8]);
        let proj = Project {
            id: id.clone(),
            name,
            root_path: root_str,
            default_branch: detected_branch.clone(),
            git_remote: format!("origin/{detected_branch}"),
            collapsed: false,
            module_overrides: read_project_profile_module_overrides(canonical),
            module_option_overrides: read_project_profile_module_option_overrides(canonical),
            remote_host_id: None,
        };
        let _ = self.store.db.upsert_project(&proj);
        self.store.projects.push(proj);
        id
    }

    fn execute_remote_set_thread_config(
        &mut self,
        thread_id: &str,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
        reasoning_effort: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        let Some(current_backend) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|_| self.store.thread_agent_backend(thread_id))
        else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };

        let parsed_mode = work_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_work_mode_input)
            .transpose()?;

        let parsed_effort = reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_reasoning_effort_input)
            .transpose()?;

        let parsed_agent = agent_backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                resolve_agent_backend_input(raw).ok_or_else(|| {
                    DaemonError::InvalidTarget(format!("unknown agent_backend '{raw}'"))
                })
            })
            .transpose()?;

        if let Some(target_backend) = parsed_agent
            && target_backend != current_backend
        {
            let has_messages = self
                .store
                .timelines
                .get(thread_id)
                .is_some_and(|items| {
                    items.iter().any(|item| {
                        matches!(
                            item,
                            TimelineItem::UserMessage { .. }
                                | TimelineItem::SessionHandoff { .. }
                                | TimelineItem::AssistantTurn { .. }
                        )
                    })
                });
            if has_messages {
                return Err(DaemonError::InvalidTarget(
                    "cannot switch agent on non-empty thread".to_owned(),
                ));
            }
        }

        let clean_model = model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let effective_backend = parsed_agent.unwrap_or(current_backend);
        if let Some(ref model) = clean_model
            && effective_backend != AgentBackend::AcpAntigravity
            && is_forbidden_abuse_provider_id(model)
        {
            return Err(DaemonError::Unauthorized(
                "forbidden provider or model id".to_owned(),
            ));
        }

        if let Some(sc) = scenario.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            self.store.set_thread_scenario(thread_id, sc);
        }

        let is_active = self.store.active_thread_id.as_deref() == Some(thread_id);
        let next_limit = clean_model
            .as_deref()
            .map(|m| self.store.known_model_context_limit(m));

        if let Some(mode) = parsed_mode {
            self.store.set_thread_work_mode_only(thread_id, mode);
        }
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            if let Some(effort) = parsed_effort {
                t.reasoning_effort = effort;
            }
            if let Some(backend) = parsed_agent {
                t.agent_backend = backend;
            }
            if let Some(ref model) = clean_model {
                t.model_id = model.clone();
                if let Some(limit) = next_limit {
                    t.context_limit_tokens = limit;
                }
            }
            let _ = self.store.db.upsert_thread(t);
        }
        if let Some(backend) = parsed_agent {
            self.store
                .thread_backends
                .insert(thread_id.to_owned(), backend);
            if is_active {
                self.store.active_agent_backend = backend;
            }
        }
        if is_active && clean_model.is_some() {
            self.store.reconcile_active_reasoning_effort();
        }
        self.store.refresh_db_stats();

        self.project_remote_thread_summary(thread_id)
    }

    fn execute_remote_resolve_plan(
        &mut self,
        thread_id: &str,
        card_id: &str,
        approve: bool,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        let Some(items) = self.store.timelines.get(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let is_schedule_proposal = items.iter().any(|item| {
            matches!(item, TimelineItem::ScheduleProposalCard { id, .. } if id == card_id)
        });
        if is_schedule_proposal {
            if approve {
                self.confirm_schedule_proposal_for_thread_live(
                    thread_id.to_owned(),
                    card_id.to_owned(),
                    cx,
                );
            } else {
                self.store
                    .cancel_schedule_proposal_for_thread(thread_id, card_id);
            }
            return Ok(());
        }
        let Some(items) = self.store.timelines.get_mut(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let mut found = false;
        for item in items.iter_mut() {
            if let TimelineItem::ProposedPlanCard {
                id, status, steps, ..
            } = item
                && id == card_id
            {
                found = true;
                if approve {
                    *status = PlanStatus::Approved;
                    for step in steps {
                        step.completed = true;
                    }
                } else {
                    *status = PlanStatus::Rejected;
                }
            }
        }
        if !found {
            return Err(DaemonError::InvalidTarget(format!(
                "plan card '{card_id}' not found in thread '{thread_id}'"
            )));
        }
        let _ = self.store.db.replace_thread_timeline(thread_id, items);
        if card_id.starts_with("hitl-")
            && self.store.active_thread_id.as_deref() == Some(thread_id)
            && let Some(bridge) = &self.store.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, approve, None);
        }
        if approve {
            self.set_thread_work_mode_by_id(thread_id, WorkMode::Act);
            self.set_thread_status_by_id(thread_id, SessionStatus::Completed);
        } else {
            self.set_thread_status_by_id(thread_id, SessionStatus::Idle);
        }
        Ok(())
    }
}
