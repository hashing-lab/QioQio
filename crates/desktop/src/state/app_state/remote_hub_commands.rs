//! Command handlers and capability catalog builders for Mobile & Browser Remote Hub RPCs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::Context;
use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteAgentOption, RemoteApprovalDecision, RemoteHostCatalog,
    RemoteModelOption, RemoteScenarioOption, RemoteThreadSummary, fs_browse,
};

use crate::domain::{
    ApprovalDecision, CANONICAL_DESKTOP_SCENARIOS, DEFAULT_DESKTOP_SCENARIO_ID, NO_PROJECT_ID,
    Thread, TimelineItem, ToastLevel, WorkMode, WorkspaceStrategy, scenario_description,
    scenario_display_label,
};
use crate::i18n::tr;
use crate::infra::config::DesktopConfig;
use crate::infra::env_check::is_forbidden_abuse_provider_id;
use crate::infra::git::{
    compute_canonical_worktree_path, detect_git_branch, git_restore_checkpoint, git_worktree_add,
    resolve_existing_dir,
};
use crate::infra::service::AgentBackend;
use crate::state::remote_bridge::DesktopRemoteCommand;

use super::{AppState, DesktopStore};

/// Returns the canonical wire slug for an [`AgentBackend`].
#[must_use]
pub(crate) fn agent_backend_slug(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Native => "native",
        AgentBackend::AcpClaudeCode => "claude_code",
        AgentBackend::AcpCodex => "codex",
        AgentBackend::AcpAntigravity => "antigravity",
        AgentBackend::AcpZcode => "zcode",
        AgentBackend::AcpPi => "pi_agent",
    }
}

/// Resolves an incoming remote `agent_backend` identifier accepting both canonical slugs
/// (`"native"`, `"claude_code"`, `"codex"`, `"antigravity"`, `"zcode"`, `"pi_agent"`) and
/// human-readable `display_name()` labels (`"QioQio"`, `"Claude Code"`, etc.) case-insensitively.
#[must_use]
pub(crate) fn resolve_agent_backend_input(raw: &str) -> Option<AgentBackend> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(backend) = AgentBackend::from_alias(trimmed) {
        return Some(backend);
    }
    AgentBackend::ALL
        .into_iter()
        .find(|b| b.display_name().eq_ignore_ascii_case(trimmed))
}

fn parse_work_mode_input(raw: &str) -> DaemonResult<WorkMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "act" => Ok(WorkMode::Act),
        "plan" => Ok(WorkMode::Plan),
        "auto" => Ok(WorkMode::Auto),
        other => Err(DaemonError::InvalidTarget(format!(
            "unsupported work_mode '{other}'"
        ))),
    }
}

/// Collects local (non-remote, non-sentinel) Desktop project root paths.
#[must_use]
pub(crate) fn local_project_roots(store: &DesktopStore) -> Vec<String> {
    store
        .projects
        .iter()
        .filter(|p| !p.is_no_project_sentinel() && !p.is_remote())
        .map(|p| p.root_path.clone())
        .collect()
}

/// Resolves the effective local on-disk working directory for `thread`, if any.
#[must_use]
pub(crate) fn resolve_thread_workdir(store: &DesktopStore, thread: &Thread) -> Option<PathBuf> {
    if thread.project_id == NO_PROJECT_ID {
        let dir = DesktopConfig::session_scratch_dir(&thread.id);
        return dir.is_dir().then_some(dir);
    }
    let project = store.projects.iter().find(|p| p.id == thread.project_id)?;
    if project.is_remote() {
        return None;
    }
    let project_root = resolve_existing_dir(&project.root_path);
    if let WorkspaceStrategy::Worktree { path, .. } = &thread.workspace_strategy {
        if let Some(abs) = resolve_existing_dir(path) {
            return Some(abs);
        }
        if let Some(ref root) = project_root {
            let joined = root.join(path);
            if joined.is_dir() {
                return Some(joined);
            }
        }
    }
    project_root
}

/// Builds the live [`RemoteHostCatalog`] from `DesktopStore`'s real providers, subscriptions,
/// model catalog, ACP config options, local ACP probe statuses, and canonical scenarios.
#[must_use]
pub(crate) fn build_remote_host_catalog(store: &DesktopStore) -> RemoteHostCatalog {
    let locale = store.active_locale();

    let scenarios = CANONICAL_DESKTOP_SCENARIOS
        .iter()
        .map(|&id| RemoteScenarioOption {
            id: id.to_owned(),
            label: scenario_display_label(id, locale),
            description: scenario_description(id, locale).to_owned(),
        })
        .collect();

    let agents = AgentBackend::ALL
        .into_iter()
        .map(|backend| {
            let available = if backend == AgentBackend::Native {
                true
            } else {
                store
                    .local_acp_backends
                    .iter()
                    .any(|s| s.backend == backend && (s.installed || s.via_npx_fallback))
            };
            RemoteAgentOption {
                id: agent_backend_slug(backend).to_owned(),
                label: backend.display_name().to_owned(),
                available,
            }
        })
        .collect();

    let mut ready_provider_ids: HashSet<&str> = HashSet::new();
    for prov in &store.live_providers {
        if prov.enabled
            && (prov.key_stored || prov.is_local())
            && !is_forbidden_abuse_provider_id(&prov.id)
            && !is_forbidden_abuse_provider_id(&prov.name)
        {
            ready_provider_ids.insert(prov.id.as_str());
        }
    }
    for sub in &store.live_subscriptions {
        if sub.enabled
            && sub.token_stored
            && !is_forbidden_abuse_provider_id(&sub.id)
            && !is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            ready_provider_ids.insert(sub.id.as_str());
            ready_provider_ids.insert(sub.adapter_id.as_str());
        }
    }

    let mut models: Vec<RemoteModelOption> = Vec::new();
    let mut seen_gateway_models: HashSet<String> = HashSet::new();

    for m in &store.live_model_catalog {
        if !m.enabled || ready_provider_ids.is_empty() || is_forbidden_abuse_provider_id(&m.id) {
            continue;
        }
        let matching_provider = if m.providers.is_empty() {
            Some("Gateway".to_owned())
        } else {
            m.providers
                .iter()
                .find(|pid| ready_provider_ids.contains(pid.as_str()))
                .cloned()
        };
        let Some(provider) = matching_provider else {
            continue;
        };
        if seen_gateway_models.insert(m.id.clone()) {
            let label = if m.label.trim().is_empty() {
                m.id.clone()
            } else {
                m.label.trim().to_owned()
            };
            models.push(RemoteModelOption {
                id: m.id.clone(),
                label,
                provider,
                agent_backend: None,
            });
        }
    }

    for sub in &store.live_subscriptions {
        if !sub.enabled
            || !sub.token_stored
            || is_forbidden_abuse_provider_id(&sub.id)
            || is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            continue;
        }
        let provider_label = if sub.label.trim().is_empty() {
            sub.adapter_id.clone()
        } else {
            sub.label.trim().to_owned()
        };
        let sub_models = sub.available_models.iter().cloned().chain(
            sub.discovered_models
                .iter()
                .filter(|m| m.available)
                .map(|m| m.id.clone()),
        );
        for mid in sub_models {
            if is_forbidden_abuse_provider_id(&mid) {
                continue;
            }
            if seen_gateway_models.insert(mid.clone()) {
                models.push(RemoteModelOption {
                    id: mid.clone(),
                    label: mid,
                    provider: provider_label.clone(),
                    agent_backend: None,
                });
            }
        }
    }

    for prov in &store.live_providers {
        if !prov.enabled
            || (!prov.key_stored && !prov.is_local())
            || is_forbidden_abuse_provider_id(&prov.id)
            || is_forbidden_abuse_provider_id(&prov.name)
        {
            continue;
        }
        let provider_label = prov.display_name().trim().to_owned();
        if let Some(ref discovered) = prov.discovered_models {
            for mid in discovered {
                if is_forbidden_abuse_provider_id(mid) {
                    continue;
                }
                if seen_gateway_models.insert(mid.clone()) {
                    models.push(RemoteModelOption {
                        id: mid.clone(),
                        label: mid.clone(),
                        provider: provider_label.clone(),
                        agent_backend: None,
                    });
                }
            }
        }
    }

    let mut seen_acp_models: HashSet<(String, &'static str)> = HashSet::new();
    for backend in AgentBackend::ALL {
        if backend == AgentBackend::Native {
            continue;
        }
        let slug = agent_backend_slug(backend);
        for choice in store.dynamic_acp_models_for_backend(backend) {
            if backend != AgentBackend::AcpAntigravity
                && is_forbidden_abuse_provider_id(&choice.value)
            {
                continue;
            }
            if seen_acp_models.insert((choice.value.clone(), slug)) {
                let label = if choice.label.trim().is_empty() {
                    choice.value.clone()
                } else {
                    choice.label.trim().to_owned()
                };
                let provider = choice
                    .group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| backend.display_name())
                    .to_owned();
                models.push(RemoteModelOption {
                    id: choice.value,
                    label,
                    provider,
                    agent_backend: Some(slug.to_owned()),
                });
            }
        }
    }

    RemoteHostCatalog {
        models,
        agents,
        scenarios,
        work_modes: vec!["act".to_owned(), "plan".to_owned(), "auto".to_owned()],
        default_scenario: DEFAULT_DESKTOP_SCENARIO_ID.to_owned(),
    }
}

impl AppState {
    /// Adds a local directory to `RemoteHubDesktopSettings.allowed_browse_roots`, saves
    /// `desktop.toml`, and refreshes the active `DesktopRemoteBridge` snapshot.
    pub fn add_remote_browse_root(&mut self, path: &Path, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let Ok(canon) = std::fs::canonicalize(path) else {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Invalid Directory", "目录无效"),
                Some(path.display().to_string()),
            );
            cx.notify();
            return;
        };
        if !canon.is_dir() {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Path Is Not a Directory", "所选路径不是目录"),
                Some(canon.display().to_string()),
            );
            cx.notify();
            return;
        }
        if canon.components().any(|c| match c {
            std::path::Component::Normal(s) => s.to_str().is_some_and(fs_browse::is_sensitive_name),
            _ => false,
        }) {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Sensitive Directory Blocked",
                    "禁止添加敏感目录",
                ),
                Some(canon.display().to_string()),
            );
            cx.notify();
            return;
        }
        let canon_str = canon.to_string_lossy().into_owned();
        if !self
            .store
            .config
            .remote_hub
            .allowed_browse_roots
            .iter()
            .any(|existing| existing == &canon_str)
        {
            self.store
                .config
                .remote_hub
                .allowed_browse_roots
                .push(canon_str.clone());
            let _ = self.store.config.save(&self.store.config_path);
            if let Some(ref hub) = self.store.desktop_remote_hub {
                hub.bridge.sync_from_store(&self.store);
            }
            self.store.push_toast(
                ToastLevel::Success,
                tr(locale, "Added Browse Root", "已添加远程浏览根目录"),
                Some(canon_str),
            );
        }
        cx.notify();
    }

    /// Removes a configured directory from `RemoteHubDesktopSettings.allowed_browse_roots`, saves
    /// `desktop.toml`, and refreshes the active `DesktopRemoteBridge` snapshot.
    pub fn remove_remote_browse_root(&mut self, root: &str, cx: &mut Context<Self>) {
        let before = self.store.config.remote_hub.allowed_browse_roots.len();
        self.store
            .config
            .remote_hub
            .allowed_browse_roots
            .retain(|entry| entry != root);
        if self.store.config.remote_hub.allowed_browse_roots.len() != before {
            let _ = self.store.config.save(&self.store.config_path);
            if let Some(ref hub) = self.store.desktop_remote_hub {
                hub.bridge.sync_from_store(&self.store);
            }
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                tr(locale, "Removed Browse Root", "已移除远程浏览根目录"),
                Some(root.to_owned()),
            );
        }
        cx.notify();
    }

    pub(super) fn handle_remote_bridge_command(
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
                reply,
            } => {
                let res = self.execute_remote_set_thread_config(
                    &thread_id,
                    scenario,
                    work_mode,
                    model_id,
                    agent_backend,
                );
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::SendPrompt {
                thread_id,
                prompt,
                reply,
            } => {
                if !self.store.threads.iter().any(|t| t.id == thread_id) {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(format!(
                        "thread '{thread_id}' not found"
                    ))));
                    return;
                }
                let clean = prompt.trim().to_owned();
                if clean.is_empty() {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(
                        "prompt must not be empty".to_owned(),
                    )));
                    return;
                }
                if self.store.active_thread_id.as_deref() != Some(thread_id.as_str()) {
                    self.store.select_thread(&thread_id);
                }
                self.submit_prompt_and_stream(clean, cx);
                let _ = reply.send(Ok(()));
            }
            DesktopRemoteCommand::ResolveApproval {
                thread_id,
                card_id,
                decision,
                reply,
            } => {
                if !self.store.threads.iter().any(|t| t.id == thread_id) {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(format!(
                        "thread '{thread_id}' not found"
                    ))));
                    return;
                }
                if !card_id.starts_with("local-hitl-")
                    && self.store.active_thread_id.as_deref() != Some(thread_id.as_str())
                {
                    self.store.select_thread(&thread_id);
                }
                let mapped = match decision {
                    RemoteApprovalDecision::AllowOnce => ApprovalDecision::AllowOnce,
                    RemoteApprovalDecision::AllowSession => ApprovalDecision::AllowSession,
                    RemoteApprovalDecision::Deny => ApprovalDecision::Deny,
                };
                self.store.resolve_approval(&card_id, mapped);
                let _ = reply.send(Ok(()));
            }
            DesktopRemoteCommand::AnswerQuestion {
                thread_id,
                card_id,
                selected_ids,
                custom_note,
                reply,
            } => {
                if let Some(items) = self.store.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut() {
                        if let TimelineItem::AskUserCard {
                            id,
                            selected_ids: cur_sel,
                            custom_note: cur_note,
                            submitted,
                            ..
                        } = item
                            && id == &card_id
                            && !*submitted
                        {
                            *cur_sel = selected_ids.clone();
                            *cur_note = custom_note.clone();
                        }
                    }
                }
                if !card_id.starts_with("local-hitl-")
                    && self.store.active_thread_id.as_deref() != Some(thread_id.as_str())
                {
                    self.store.select_thread(&thread_id);
                }
                self.store.submit_ask_user(&card_id);
                let _ = reply.send(Ok(()));
            }
            DesktopRemoteCommand::ResolvePlan {
                thread_id,
                card_id,
                approve,
                reply,
            } => {
                let res = self.execute_remote_resolve_plan(&thread_id, &card_id, approve);
                let _ = reply.send(res);
            }
            DesktopRemoteCommand::RewindThread {
                thread_id,
                target_message_id,
                revert_files,
                reply,
            } => {
                let res = self.execute_remote_rewind_thread(
                    &thread_id,
                    &target_message_id,
                    revert_files,
                    cx,
                );
                let _ = reply.send(res);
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
                if self.store.active_thread_id.as_deref() != Some(thread_id.as_str()) {
                    self.store.select_thread(&thread_id);
                }
                self.request_context_compaction(None, cx);
                let _ = reply.send(Ok(()));
            }
        }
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

        let tid = if let Some(raw_dir) = workdir_override {
            let proj_roots = local_project_roots(&self.store);
            let allowed_roots = fs_browse::resolve_allowed_roots(
                &self.store.config.remote_hub.allowed_browse_roots,
                &proj_roots,
            );
            let canonical_dir = fs_browse::validate_contained_path(Path::new(raw_dir), &allowed_roots)?;
            // `add_project_from_path` already creates and selects a new `"New thread"`.
            self.store.add_project_from_path(&canonical_dir);
            let created_tid = self.store.active_thread_id.clone().ok_or_else(|| {
                DaemonError::Backend("failed creating thread for workspace directory".to_owned())
            })?;
            if let Some(title) = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == created_tid)
            {
                t.title = title.to_owned();
                let _ = self.store.db.upsert_thread(t);
            }
            created_tid
        } else {
            if let Some(ref pid) = req.project_id
                && pid != NO_PROJECT_ID
                && !self.store.projects.iter().any(|p| &p.id == pid)
            {
                return Err(DaemonError::InvalidTarget(format!(
                    "project '{pid}' not found"
                )));
            }
            let clean_title = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            self.store.create_thread(req.project_id.clone(), clean_title)
        };

        if self.store.active_thread_id.as_deref() != Some(tid.as_str()) {
            self.store.select_thread(&tid);
        }

        let scenario = req
            .scenario
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DESKTOP_SCENARIO_ID);
        self.store.set_thread_scenario(&tid, scenario);

        if let Some(mode) = requested_mode {
            self.store.set_active_work_mode(mode);
        }
        if let Some(backend) = requested_agent
            && !self.store.request_agent_backend_switch(backend)
        {
            return Err(DaemonError::InvalidTarget(
                "cannot switch agent on non-empty thread".to_owned(),
            ));
        }
        if let Some(ref model) = requested_model {
            self.store.set_active_model(model);
        }

        if req.use_git_worktree
            && let Some(repo_dir) = self
                .store
                .threads
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| self.store.projects.iter().find(|p| p.id == t.project_id))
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
            if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
                t.workspace_strategy = WorkspaceStrategy::Worktree {
                    branch,
                    path: created_wt.display().to_string(),
                };
                let _ = self.store.db.upsert_thread(t);
            }
            self.store.sync_terminal_cwd_to_active_project();
        }

        if let Some(prompt) = req
            .initial_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            self.store.select_thread(&tid);
            self.submit_prompt_and_stream(prompt, cx);
        }

        self.project_remote_thread_summary(&tid)
    }

    fn execute_remote_set_thread_config(
        &mut self,
        thread_id: &str,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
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

        if self.store.active_thread_id.as_deref() != Some(thread_id) {
            self.store.select_thread(thread_id);
        }

        if let Some(sc) = scenario.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            self.store.set_thread_scenario(thread_id, sc);
        }
        if let Some(mode) = parsed_mode {
            self.store.set_active_work_mode(mode);
        }
        if let Some(backend) = parsed_agent
            && !self.store.request_agent_backend_switch(backend)
        {
            return Err(DaemonError::InvalidTarget(
                "cannot switch agent on non-empty thread".to_owned(),
            ));
        }
        if let Some(ref model) = clean_model {
            self.store.set_active_model(model);
        }

        self.project_remote_thread_summary(thread_id)
    }

    fn execute_remote_resolve_plan(
        &mut self,
        thread_id: &str,
        card_id: &str,
        approve: bool,
    ) -> DaemonResult<()> {
        let Some(items) = self.store.timelines.get(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let has_plan_card = items.iter().any(|item| {
            matches!(item, TimelineItem::ProposedPlanCard { id, .. } if id == card_id)
        });
        if !has_plan_card {
            return Err(DaemonError::InvalidTarget(format!(
                "plan card '{card_id}' not found in thread '{thread_id}'"
            )));
        }
        if self.store.active_thread_id.as_deref() != Some(thread_id) {
            self.store.select_thread(thread_id);
        }
        self.store.resolve_plan(card_id, approve);
        Ok(())
    }

    fn execute_remote_rewind_thread(
        &mut self,
        thread_id: &str,
        target_message_id: &str,
        revert_files: bool,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        let Some(thread) = self.store.threads.iter().find(|t| t.id == thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let Some(items) = self.store.timelines.get(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let Some(msg_idx) = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == target_message_id)
        }) else {
            return Err(DaemonError::InvalidTarget(format!(
                "user message '{target_message_id}' not found in thread '{thread_id}'"
            )));
        };

        let checkpoint_git_ref = if revert_files {
            items[..msg_idx].iter().rev().find_map(|item| match item {
                TimelineItem::CheckpointMarker { git_ref, .. } => Some(git_ref.clone()),
                _ => None,
            })
        } else {
            None
        };
        let workdir = if revert_files && checkpoint_git_ref.is_some() {
            resolve_thread_workdir(&self.store, thread)
        } else {
            None
        };

        if self.store.active_thread_id.as_deref() != Some(thread_id) {
            self.store.select_thread(thread_id);
        }
        if self
            .store
            .revert_thread_to_user_message(target_message_id)
            .is_none()
        {
            return Err(DaemonError::InvalidTarget(format!(
                "failed reverting thread '{thread_id}' to '{target_message_id}'"
            )));
        }

        if revert_files
            && let (Some(wd), Some(gref)) = (workdir, checkpoint_git_ref)
        {
            let rt = self.store.runtime.clone();
            let restore_res = rt
                .block_on(rt.spawn_blocking(move || git_restore_checkpoint(&wd, &gref)))
                .map_err(|err| DaemonError::Backend(format!("git restore task failed: {err}")))?;
            if let Err(err) = restore_res {
                return Err(DaemonError::Backend(format!(
                    "failed restoring git checkpoint: {err}"
                )));
            }
            self.refresh_live_git_diff(cx);
        }

        Ok(())
    }

    fn project_remote_thread_summary(
        &self,
        thread_id: &str,
    ) -> DaemonResult<RemoteThreadSummary> {
        let Some(ref hub) = self.store.desktop_remote_hub else {
            return Err(DaemonError::Backend(
                "desktop remote hub is not running".to_owned(),
            ));
        };
        hub.bridge.sync_from_store(&self.store);
        hub.bridge
            .thread_summary_sync(thread_id)
            .ok_or_else(|| DaemonError::Backend(format!("failed projecting thread '{thread_id}'")))
    }
}
