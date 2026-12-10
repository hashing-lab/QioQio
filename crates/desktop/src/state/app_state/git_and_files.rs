use super::*;

impl AppState {
    pub fn new(store: DesktopStore) -> Self {
        Self { store }
    }

    /// Confirms switching agents from an active session: creates a brand-new thread bound to the
    /// target agent in the same workspace, preserves the original thread intact, and automatically
    /// sends the compressed conversation handoff prompt into the new session.
    /// Silently probes installed non-Antigravity ACP backends (currently ZCode) at startup
    /// so ZCode's account-backed ACP models (e.g. `account:bigmodel-individual-coding-plan\...`)
    /// are surfaced in QioQio's unified model picker without decrypting private credentials.
    /// Hard redline: NEVER probes `AgentBackend::AcpAntigravity` for cross-agent pooling.
    pub fn probe_installed_cross_agent_acp_models(&mut self, cx: &mut Context<Self>) {
        if self.store.disable_auto_acp_probe || self.store.config.use_in_memory_db {
            return;
        }
        if crate::infra::service::find_tool_binary(AgentBackend::AcpZcode.primary_binary())
            .is_some()
        {
            self.probe_acp_models_for_backend(AgentBackend::AcpZcode, false, cx);
        }
    }

    /// Probes live ACP `session/new` `configOptions` (including available models & default)
    /// for `backend` in the background so the model picker reflects ONLY real models offered by
    /// the installed ACP adapter (never static fallbacks).
    pub fn probe_acp_models_for_backend(
        &mut self,
        backend: AgentBackend,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if backend == AgentBackend::Native || self.store.disable_auto_acp_probe {
            return;
        }
        if self.store.acp_probe_in_flight.contains(&backend) {
            return;
        }
        if !force && self.store.acp_config_options.contains_key(&backend) {
            self.store.sync_active_thread_model_for_acp(backend);
            return;
        }
        let workdir = self
            .store
            .active_workdir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let rt = self.store.runtime.clone();
        self.store.acp_probe_in_flight.insert(backend);
        self.store.acp_probe_errors.remove(&backend);
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res =
                crate::state::live_turn::probe_acp_backend_config_options(backend, &workdir).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    this.store.acp_probe_in_flight.remove(&backend);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.acp_probe_in_flight.remove(&backend);
                match res {
                    Ok(options) => {
                        this.store.acp_probe_errors.remove(&backend);
                        this.store.acp_config_options.insert(backend, options);
                        this.store.sync_active_thread_model_for_acp(backend);
                    }
                    Err(err) => {
                        this.store.acp_probe_errors.insert(backend, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Confirms and executes the pending Undo operation, restoring the prompt + attachments to the
    /// composer and optionally restoring tracked Git files back to the pre-turn checkpoint.
    pub fn confirm_pending_undo(&mut self, cx: &mut Context<Self>) -> Option<RevertedPrompt> {
        let pending = self.store.pending_undo_confirm.take()?;
        if self.store.active_thread_id.as_deref() != Some(pending.thread_id.as_str()) {
            self.store.select_thread(&pending.thread_id);
        }
        let reverted = self.store.revert_thread_to_user_message(&pending.msg_id);
        if pending.revert_files
            && let (Some(turn_idx), Some(git_ref)) =
                (pending.checkpoint_turn, pending.checkpoint_git_ref)
        {
            self.restore_checkpoint_live(turn_idx, git_ref, cx);
        }
        cx.notify();
        reverted
    }

    pub fn confirm_agent_switch_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.store.pending_agent_switch.take() else {
            return;
        };
        let handoff_prompt = self.store.build_session_handoff_prompt(
            &req.source_thread_id,
            req.from_backend,
            req.to_backend,
        );
        let src_thread = self
            .store
            .threads
            .iter()
            .find(|t| t.id == req.source_thread_id)
            .cloned();
        let proj_id = src_thread.as_ref().map(|t| t.project_id.clone());
        let carried_mode = src_thread
            .as_ref()
            .map(|t| t.work_mode)
            .unwrap_or(self.store.config.default_work_mode);
        let base_title: String = req.source_title.chars().take(40).collect();
        let new_title = format!("{base_title} · {}", req.to_backend.short_label());

        self.store.active_agent_backend = req.to_backend;
        if req.to_backend != AgentBackend::Native {
            self.store.model_picker_provider = None;
        }
        let new_tid = self.store.create_thread(proj_id, Some(new_title));
        self.store
            .set_thread_agent_backend(&new_tid, req.to_backend);
        self.store.sync_active_thread_model_for_acp(req.to_backend);
        self.store.reconcile_active_reasoning_effort();
        self.probe_acp_models_for_backend(req.to_backend, false, cx);
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == new_tid) {
            t.work_mode = carried_mode;
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.primary_mode = PrimaryMode::Workspace;
        self.store.push_toast(
            ToastLevel::Success,
            format!("Switched to {} in new session", req.to_backend.display_name()),
            Some("Session handoff event recorded with compressed context".to_owned()),
        );
        let maybe_job = self.store.submit_session_handoff(&req, &handoff_prompt);
        cx.notify();
        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
    }

    pub fn submit_prompt_and_stream(&mut self, raw_text: String, cx: &mut Context<Self>) {
        self.store.close_workspace_shelf_popovers();
        if let Some(tid) = self.store.active_thread_id.clone() {
            self.store.invalidate_composer_suggestion(&tid);
        }
        let trimmed = raw_text.trim();
        if let Some(cmd) = trimmed.split_whitespace().next() {
            match cmd {
                "/compare" => {
                    let arg = trimmed.strip_prefix("/compare").unwrap_or("").trim().to_owned();
                    self.spawn_parallel_worktree_compare(arg, cx);
                    return;
                }
                "/spawn" => {
                    let arg = trimmed.strip_prefix("/spawn").unwrap_or("").trim();
                    let locale = self.store.active_locale();
                    let parsed = match super::parse_spawn_slash_args(arg) {
                        Ok(p) => p,
                        Err(reason) => {
                            let usage = crate::i18n::tr(
                                locale,
                                "Usage: /spawn [--role <role>] [--exec] [--executor <native|acp:...|cli:...>] [--steps <1..=12>] <task>",
                                "用法：/spawn [--role <角色>] [--exec] [--executor <native|acp:...|cli:...>] [--steps <1..=12>] <子任务>",
                            );
                            let detail = if reason == "missing task" {
                                usage.to_owned()
                            } else {
                                format!("{reason} · {usage}")
                            };
                            self.store.push_toast(
                                ToastLevel::Warning,
                                crate::i18n::tr(
                                    locale,
                                    "Spawn Subagent",
                                    "创建子代理 (/spawn)",
                                ),
                                Some(detail),
                            );
                            cx.notify();
                            return;
                        }
                    };
                    let active_tid = self.store.active_thread_id.clone();
                    let m11_enabled = self
                        .store
                        .resolve_modules_for_context(
                            crate::domain::ModuleScope::Session,
                            None,
                            active_tid.as_deref(),
                        )
                        .into_iter()
                        .find(|m| m.spec.id == "m11_multi_agent_orchestrator")
                        .is_none_or(|m| m.effective);
                    if !m11_enabled {
                        self.store.push_toast(
                            ToastLevel::Warning,
                            crate::i18n::tr(
                                locale,
                                "Subagent module (M11) is disabled",
                                "子代理模块（M11）已在当前会话中关闭",
                            ),
                            Some(
                                crate::i18n::tr(
                                    locale,
                                    "Re-enable M11 Multi-Agent Orchestrator in Settings → Modules or right-click this thread → Modules.",
                                    "请在「设置 → 模块」或右键当前会话 →「模块」中重新开启 M11 多智能体协同编排。",
                                )
                                .to_owned(),
                            ),
                        );
                        cx.notify();
                        return;
                    }
                    let active_work_mode = self
                        .store
                        .active_thread()
                        .map(|t| t.work_mode)
                        .unwrap_or(self.store.config.default_work_mode);
                    if active_work_mode == WorkMode::Plan && parsed.strategy == "compile_exec" {
                        self.store.push_toast(
                            ToastLevel::Warning,
                            crate::i18n::tr(
                                locale,
                                "Plan mode is read-only",
                                "规划模式为只读模式",
                            ),
                            Some(
                                crate::i18n::tr(
                                    locale,
                                    "Omit --exec for a read-only subagent, or switch to Act/Auto mode first.",
                                    "请去掉 --exec 以只读方式创建子代理，或先切换至 Act / Auto 模式。",
                                )
                                .to_owned(),
                            ),
                        );
                        cx.notify();
                        return;
                    }
                    let agent_prompt = super::build_spawn_subagent_prompt(&parsed);
                    let maybe_job = self
                        .store
                        .submit_composer_text_with_prompt_override(trimmed, Some(&agent_prompt));
                    cx.notify();
                    if let Some(job) = maybe_job {
                        self.dispatch_turn_job(job, cx);
                    }
                    return;
                }
                "/distill" => {
                    let arg = trimmed.strip_prefix("/distill").unwrap_or("").trim().to_owned();
                    if let Err(err) = self.store.distill_active_thread_to_skill(&arg) {
                        self.store.push_toast(
                            ToastLevel::Warning,
                            "Skill Distill",
                            Some(err),
                        );
                    }
                    cx.notify();
                    return;
                }
                "/checkpoint" => {
                    self.create_checkpoint_live(cx);
                    return;
                }
                "/agent" => {
                    let arg = trimmed.strip_prefix("/agent").unwrap_or("").trim();
                    if let Some(backend) = AgentBackend::from_alias(arg) {
                        if self.store.request_agent_backend_switch(backend) {
                            self.probe_acp_models_for_backend(backend, false, cx);
                        }
                    } else {
                        self.store.push_toast(
                            ToastLevel::Info,
                            format!(
                                "Current agent: {}",
                                self.store.active_agent_backend.display_name()
                            ),
                            Some(
                                "Usage: /agent native|claude|codex|antigravity|zcode|pi"
                                    .to_string(),
                            ),
                        );
                    }
                    cx.notify();
                    return;
                }
                "/daemon" => {
                    self.start_or_connect_qioqiod(cx);
                    return;
                }
                "/compact" => {
                    let arg = trimmed.strip_prefix("/compact").unwrap_or("").trim();
                    let target_tokens = if arg.is_empty() {
                        None
                    } else {
                        match arg.parse::<usize>().ok().filter(|n| *n > 0) {
                            Some(n) => Some(n),
                            None => {
                                let locale = self.store.active_locale();
                                self.store.push_toast(
                                    ToastLevel::Warning,
                                    crate::i18n::tr(
                                        locale,
                                        "Invalid /compact token budget",
                                        "/compact 目标 token 预算无效",
                                    ),
                                    Some(
                                        crate::i18n::tr(
                                            locale,
                                            "Usage: /compact [positive_integer_tokens]",
                                            "用法：/compact [正整数 tokens]",
                                        )
                                        .to_owned(),
                                    ),
                                );
                                cx.notify();
                                return;
                            }
                        }
                    };
                    self.request_context_compaction(target_tokens, cx);
                    return;
                }
                "/doctor" | "/check" => {
                    self.store.primary_mode = PrimaryMode::Settings;
                    self.store.settings_tab = SettingsTab::Environment;
                    self.refresh_env_self_check(cx);
                    cx.notify();
                    return;
                }
                "/status" => {
                    self.refresh_live_git_diff(cx);
                    self.store.refresh_discovered_sessions();
                    if self.store.http_client.gateway_config().is_some() {
                        self.refresh_gateway_control(cx);
                    }
                    let branch = self
                        .store
                        .active_project()
                        .map(|p| p.default_branch.clone())
                        .unwrap_or_else(|| "none".to_string());
                    let gw = if self.store.http_client.gateway_config().is_some() {
                        "Gateway connected"
                    } else {
                        "Gateway offline"
                    };
                    self.store.push_toast(
                        ToastLevel::Info,
                        format!("Workspace status · {branch}"),
                        Some(format!(
                            "{gw} · {} diff file(s) · {} hosted session(s)",
                            self.store.active_diffs().len(),
                            self.store.discovered_sessions.len()
                        )),
                    );
                    cx.notify();
                    return;
                }
                "/commit" => {
                    let msg = trimmed.strip_prefix("/commit").unwrap_or("").trim();
                    if msg.is_empty() {
                        self.store.git_modal_open = true;
                        self.refresh_live_git_diff(cx);
                        cx.notify();
                    } else {
                        self.commit_active_project_live(msg.to_string(), cx);
                    }
                    return;
                }
                "/schedule" => {
                    let arg = trimmed.strip_prefix("/schedule").unwrap_or("").trim().to_owned();
                    self.handle_schedule_slash(&arg, cx);
                    return;
                }
                "/task" => {
                    let arg = trimmed.strip_prefix("/task").unwrap_or("").trim().to_owned();
                    self.handle_task_slash(&arg, cx);
                    return;
                }
                "/milestone" => {
                    let arg = trimmed.strip_prefix("/milestone").unwrap_or("").trim().to_owned();
                    self.handle_milestone_slash(&arg, cx);
                    return;
                }
                _ => {}
            }
        }

        if !trimmed.starts_with('/') && self.store.active_agent_backend == AgentBackend::Native {
            let active_model_id = self
                .store
                .active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| self.store.config.default_model_id.clone());
            if !self.store.has_gateway_pool_model(&active_model_id)
                && let Some(owner_acp) = self.store.find_cross_acp_model_owner(&active_model_id)
            {
                let locale = self.store.active_locale();
                let agent_name = owner_acp.short_label();
                self.store.push_toast(
                    ToastLevel::Warning,
                    match locale {
                        crate::i18n::Locale::ZhCn => {
                            format!("该模型仅支持在 {agent_name} Agent 中使用")
                        }
                        crate::i18n::Locale::EnUs => {
                            format!("This model requires the {agent_name} agent")
                        }
                    },
                    Some(match locale {
                        crate::i18n::Locale::ZhCn => {
                            format!("请先切换到 {agent_name} Agent，或在模型列表中选择 QioQio 可用的模型。")
                        }
                        crate::i18n::Locale::EnUs => {
                            format!("Switch to the {agent_name} agent first, or select a model available in QioQio.")
                        }
                    }),
                );
                cx.notify();
                return;
            }
        }

        let maybe_job = self.store.submit_composer_text(&raw_text);
        if matches!(trimmed.split_whitespace().next(), Some("/diff"))
            && self.store.right_dock_open
            && self.store.right_dock_tab == RightDockTab::Diff
        {
            self.refresh_live_git_diff(cx);
        }
        if matches!(
            trimmed.split_whitespace().next(),
            Some("/terminal" | "/term")
        ) && self.store.terminal_open
        {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();

        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
    }

    /// Immediately sends a specific queued message: refuses during in-flight context compaction,
    /// quietly cancels any active streaming/tool turn, restores the queued item's attachments,
    /// and dispatches it right away while preserving the remaining queue order.
    pub fn send_queued_message_now(&mut self, msg_id: String, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        if self.store.compaction_in_flight.as_deref() == Some(tid.as_str()) {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(
                    locale,
                    "Waiting for context compaction to finish",
                    "请等待上下文压缩完成后再发送",
                ),
                None,
            );
            cx.notify();
            return;
        }
        let Some(qm) = self.store.take_queued_message(&msg_id) else {
            return;
        };
        if self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| t.status.is_active_work())
        {
            self.store.stop_thread_quietly(&tid);
        }
        let existing_chips = std::mem::take(&mut self.store.composer_chips);
        self.store.composer_chips = qm.chips;
        self.submit_prompt_and_stream(qm.text, cx);
        if !existing_chips.is_empty() {
            self.store.restore_queued_chips(existing_chips);
            cx.notify();
        }
    }

    fn dispatch_turn_job(&mut self, job: (String, String, String), cx: &mut Context<Self>) {
        let (thread_id, turn_id, prompt) = job;
        {
            // Priority 1: Attached live `qioqiod` HarnessSessionBridge IPC
            if let Some(bridge) = self.store.active_harness_bridge.clone() {
                if let Err(err) = bridge.send_follow_up(prompt, Vec::new()) {
                    self.store.push_toast(
                        ToastLevel::Error,
                        "Harness Follow-Up Failed",
                        Some(err.to_string()),
                    );
                    cx.notify();
                }
                return;
            }

            // Priority 2: Real local `qioqio-harness` subprocess (never silently fall back to mock
            // replies for real users; when no local project is open yet, run in a real scratch dir).
            let use_mock_only = self.store.config.use_in_memory_db
                && std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_err();
            if !use_mock_only {
                let harness_bin = self
                    .store
                    .resolved_harness_bin_override
                    .clone()
                    .filter(|p| p.is_file())
                    .or_else(find_qioqio_harness_bin);
                if let Some(harness_bin) = harness_bin {
                    let workdir = self.store.active_workdir().unwrap_or_else(|| {
                        DesktopConfig::ensure_session_scratch_dir(&thread_id)
                            .unwrap_or_else(|_| DesktopConfig::session_scratch_dir(&thread_id))
                    });
                    if !workdir.exists() {
                        let _ = std::fs::create_dir_all(&workdir);
                    }
                    let rt = self.store.runtime.clone();
                    let (raw_model_id, work_mode, active_effort) = self
                        .store
                        .active_thread()
                        .map(|t| (t.model_id.clone(), t.work_mode, t.reasoning_effort))
                        .unwrap_or_else(|| {
                            (
                                self.store.config.default_model_id.clone(),
                                self.store.config.default_work_mode,
                                self.store.config.default_reasoning_effort,
                            )
                        });
                    // Resolve provider, model, and supported reasoning effort for Native (`QioQio`) vs ACP turns:
                    // - Native: prefer the ready Gateway provider matching the chosen model (or any
                    //   ready Keychain/local Gateway provider when on the untouched default), and only
                    //   forward `--effort` when `supported_reasoning_efforts` confirms support.
                    // - ACP: only forward `--model` when it belongs to the active ACP adapter's live
                    //   model list, and omit `--provider` / Native `--effort`.
                    let active_backend = self.store.active_agent_backend;
                    if active_backend == AgentBackend::Native
                        && !self.store.has_gateway_pool_model(&raw_model_id)
                        && let Some(owner_acp) =
                            self.store.find_cross_acp_model_owner(&raw_model_id)
                    {
                        let locale = self.store.active_locale();
                        let agent_name = owner_acp.short_label();
                        let msg = match locale {
                            crate::i18n::Locale::ZhCn => {
                                format!(
                                    "当前模型仅支持在 {agent_name} Agent 中使用，请先切换到 {agent_name} 或更换 QioQio 可用模型。"
                                )
                            }
                            crate::i18n::Locale::EnUs => {
                                format!(
                                    "This model requires the {agent_name} agent. Switch to {agent_name} or pick a QioQio-compatible model."
                                )
                            }
                        };
                        self.store.apply_live_turn_event(LiveTurnEvent::TurnError {
                            thread_id,
                            turn_id,
                            message: msg,
                        });
                        cx.notify();
                        return;
                    }
                    let (effective_backend, provider, model_id, effort, mut extra_env) =
                        if active_backend == AgentBackend::Native {
                            let route = self.store.resolve_native_harness_route(&raw_model_id);
                            let eff = supported_reasoning_efforts(
                                active_backend,
                                route.model_id.as_deref().unwrap_or(&raw_model_id),
                                &[],
                            )
                            .map(|sup| {
                                let chosen = if sup.levels.contains(&active_effort) {
                                    active_effort
                                } else {
                                    sup.default
                                };
                                chosen.as_cli_arg().to_owned()
                            });
                            (
                                active_backend,
                                route.provider,
                                route.model_id,
                                eff,
                                route.extra_env,
                            )
                        } else {
                            let route = self
                                .store
                                .resolve_acp_harness_route(active_backend, &raw_model_id);
                            (active_backend, None, route.model_id, None, route.extra_env)
                        };
                    extra_env.extend(self.store.live_turn_env_overrides.iter().cloned());
                    let session_dir = self.store.thread_session_dir(&thread_id);
                    if let Some(proj) = self.store.active_project() {
                        extra_env.push((
                            "QIOQIO_SCHEDULE_PROJECT_ID".to_owned(),
                            proj.id.clone(),
                        ));
                    }
                    extra_env.push((
                        "QIOQIO_SCHEDULE_THREAD_ID".to_owned(),
                        thread_id.clone(),
                    ));
                    extra_env.push((
                        "QIOQIO_SCHEDULE_SESSION_DIR".to_owned(),
                        session_dir.display().to_string(),
                    ));
                    extra_env.push((
                        "QIOQIO_SCHEDULE_WORK_MODE".to_owned(),
                        match work_mode {
                            WorkMode::Plan => "plan",
                            WorkMode::Act => "act",
                            WorkMode::Auto => "auto",
                        }
                        .to_owned(),
                    ));
                    if let Some(gw) = self.store.http_client.gateway_config() {
                        extra_env.push(("QIOQIO_GATEWAY_BASE_URL".to_owned(), gw.base_url));
                        if let Some(tok) = gw.bearer_token {
                            extra_env.push(("QIOQIO_GATEWAY_TOKEN".to_owned(), tok));
                        }
                    }
                    let effective_prompt = match work_mode {
                        WorkMode::Plan => format!(
                            "[Mode: Plan — inspect and propose a concrete plan before modifying files]\n\n{prompt}"
                        ),
                        WorkMode::Act | WorkMode::Auto => prompt,
                    };
                    let executor = effective_backend.executor_flag().map(str::to_string);
                    if self.store.config.auto_checkpoint
                        && detect_git_branch(&workdir).is_some()
                        && let Ok(cp) = git_create_checkpoint(&workdir)
                    {
                        let turn_idx = self
                            .store
                            .timelines
                            .get(&thread_id)
                            .map(|v| {
                                v.iter()
                                    .filter(|i| matches!(i, TimelineItem::CheckpointMarker { .. }))
                                    .count()
                                    + 1
                            })
                            .unwrap_or(1);
                        let marker = TimelineItem::CheckpointMarker {
                            id: format!("cp-{}", Uuid::new_v4()),
                            turn_index: turn_idx,
                            git_ref: cp.git_ref,
                            files_changed: cp.files_changed,
                            added: cp.added,
                            removed: cp.removed,
                            summary: String::new(),
                        };
                        if let Some(items) = self.store.timelines.get_mut(&thread_id) {
                            let insert_pos = items.len().saturating_sub(2);
                            items.insert(insert_pos, marker);
                        }
                    }
                    let adaptive_plugins = self.store.config.adaptive_plugin_routing;
                    let scenario_id = self
                        .store
                        .threads
                        .iter()
                        .find(|t| t.id == thread_id)
                        .and_then(|t| t.scenario_id.clone());
                    let profile_overlays: Vec<PathBuf> = self
                        .store
                        .materialize_thread_module_overlay(&thread_id)
                        .into_iter()
                        .collect();
                    let completed_tid = thread_id.clone();
                    let (handle, mut rx) = spawn_live_harness_turn(
                        &rt,
                        LiveTurnRequest {
                            harness_bin,
                            workdir,
                            thread_id,
                            turn_id,
                            prompt: effective_prompt,
                            provider,
                            model_id,
                            effort,
                            executor,
                            scenario_id,
                            session_dir: Some(session_dir),
                            profile_overlays,
                            mock_script: None,
                            adaptive_plugins,
                            extra_env,
                        },
                    );
                    self.store.active_live_turn = Some(handle);
                    let weak = cx.entity().downgrade();
                    cx.spawn(async move |_, cx| {
                        while let Some(ev) = rx.recv().await {
                            let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                            let schedule_updated =
                                matches!(ev, LiveTurnEvent::ScheduleUpdated { .. });
                            let ok = weak.update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
                                if schedule_updated {
                                    this.refresh_schedules_from_daemon(cx);
                                }
                                if is_complete {
                                    this.refresh_live_git_diff(cx);
                                    if this.store.active_thread_id.as_deref()
                                        == Some(completed_tid.as_str())
                                        && let Some(next_prompt) =
                                            this.store.pop_next_queued_message(&completed_tid)
                                    {
                                        this.submit_prompt_and_stream(next_prompt, cx);
                                        return;
                                    }
                                    this.schedule_next_step_suggestion(&completed_tid, cx);
                                }
                                cx.notify();
                            });
                            if ok.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                    return;
                } else if !DesktopConfig::dev_mock_enabled() {
                    self.store.apply_live_turn_event(LiveTurnEvent::TurnError {
                        thread_id,
                        turn_id,
                        message: "qioqio-harness binary not found next to QioQio.app or on PATH. Rebuild with ./gateway/packaging/build-app.sh or set QIOQIO_HARNESS_BIN.".to_owned(),
                    });
                    cx.notify();
                    return;
                }
            }

            // Priority 3: Deterministic offline mock stream (ONLY for QIOQIO_DEV_MOCK=1 or in-memory tests)
            let (rt, generation, delay_ms) = (
                self.store.runtime.clone(),
                self.store.sim_generation,
                self.store.config.mock_stream_delay_ms,
            );
            let mock_tid = thread_id.clone();
            let mut rx = spawn_mock_turn_stream(
                &rt,
                generation,
                thread_id,
                turn_id,
                prompt,
                delay_ms,
            );
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(delta) = rx.recv().await {
                    let is_complete = matches!(delta, crate::state::MockStreamDelta::TurnComplete { .. });
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_stream_delta(delta);
                        if is_complete {
                            if this.store.active_thread_id.as_deref() == Some(mock_tid.as_str())
                                && let Some(next_prompt) =
                                    this.store.pop_next_queued_message(&mock_tid)
                            {
                                this.submit_prompt_and_stream(next_prompt, cx);
                                return;
                            }
                            this.schedule_next_step_suggestion(&mock_tid, cx);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Inspects the active project's real local Git repository on a background thread and updates
    /// `DiffPanel` hunks, file counts, branch name, local branches, worktrees, and `@file` index.
    pub fn refresh_live_git_diff(&self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(dir) = self.store.active_workdir() else {
            return;
        };
        let repo_root_hint = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path));
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let snap = inspect_workspace_git(&dir);
            let files = list_workspace_files(&dir, 500);
            let branches = git_list_branches(&dir);
            let wt_probe_dir = repo_root_hint.as_deref().unwrap_or(&dir);
            let worktrees = git_list_worktrees(wt_probe_dir);
            let _ = tx.send((snap, files, branches, worktrees));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((snap, files, branches, worktrees)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.apply_git_snapshot(&tid, snap);
                    if let Some(main_branch) = worktrees
                        .iter()
                        .find(|wt| wt.is_main)
                        .and_then(|wt| wt.branch.clone())
                        && let Some(pid) = this
                            .store
                            .threads
                            .iter()
                            .find(|t| t.id == tid)
                            .map(|t| t.project_id.clone())
                        && let Some(proj) = this.store.projects.iter_mut().find(|p| p.id == pid)
                    {
                        proj.default_branch = main_branch;
                    }
                    this.store.workspace_files = files;
                    this.store.git_branches = branches;
                    this.store.git_worktrees = worktrees;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Stages or unstages an individual unified diff hunk via `git apply --cached [--reverse]`,
    /// falling back to in-memory toggle for virtual demo presets.
    pub fn toggle_hunk_staged_live(
        &mut self,
        file_id: String,
        hunk_id: String,
        cx: &mut Context<Self>,
    ) {
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());
        let maybe_target = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .and_then(|f| {
                f.hunks
                    .iter()
                    .find(|h| h.id == hunk_id)
                    .map(|h| (f.path.clone(), h.clone(), h.staged))
            });

        let (Some(dir), Some((rel_path, hunk, was_staged))) = (maybe_real, maybe_target) else {
            self.store.toggle_hunk_staged(&file_id, &hunk_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_hunk(&dir, &rel_path, &hunk, was_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.toggle_hunk_staged(&file_id, &hunk_id);
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                if was_staged {
                                    "Unstaged hunk"
                                } else {
                                    "Staged hunk"
                                },
                                Some(path_for_toast),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Hunk stage operation failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Spawns 2 isolated Git Worktree threads for the active real Git project and dispatches
    /// the same prompt in parallel to two distinct local backends (for side-by-side Diff compare).
    pub fn spawn_parallel_worktree_compare(&mut self, raw_prompt: String, cx: &mut Context<Self>) {
        let prompt = raw_prompt.trim().to_owned();
        if prompt.is_empty() {
            self.store.push_toast(
                ToastLevel::Info,
                "Usage: /compare <prompt>",
                Some("Dispatches one prompt in parallel across 2 isolated Git worktree threads.".into()),
            );
            cx.notify();
            return;
        }
        let Some((proj_id, proj_name, repo_dir)) = self.store.active_project().and_then(|p| {
            let d = resolve_existing_dir(&p.root_path)?;
            detect_git_branch(&d)?;
            Some((p.id.clone(), p.name.clone(), d))
        }) else {
            self.store.push_toast(
                ToastLevel::Warning,
                "Open a local Git project first",
                Some("Parallel Worktree compare requires a local Git repository.".into()),
            );
            cx.notify();
            return;
        };
        let Some(harness_bin) = find_qioqio_harness_bin() else {
            self.store.push_toast(
                ToastLevel::Error,
                "qioqio-harness binary not found",
                None,
            );
            cx.notify();
            return;
        };

        let first = self.store.active_agent_backend;
        let second = self
            .store
            .local_acp_backends
            .iter()
            .find(|b| b.backend != first && (b.installed || b.via_npx_fallback))
            .map(|b| b.backend)
            .unwrap_or(if first == AgentBackend::Native {
                AgentBackend::AcpZcode
            } else {
                AgentBackend::Native
            });

        let pair = [first, second];
        let _ = &proj_name;
        let stamp = Uuid::new_v4().to_string()[..6].to_owned();
        let prefix = self.store.config.worktree_prefix.clone();
        let wt_root = self.store.config.resolve_worktree_root_dir();

        for (slot, backend) in pair.into_iter().enumerate() {
            let tid = format!("cmp-{stamp}-{}", slot + 1);
            let branch = format!("{prefix}cmp-{stamp}-{}", backend.short_label().to_ascii_lowercase());
            let wt_path = compute_canonical_worktree_path(&wt_root, &repo_dir, &branch);

            let wt_res = git_worktree_add(&repo_dir, &branch, &wt_path);
            let Ok(created_wt) = wt_res else {
                if let Err(err) = wt_res {
                    self.store.push_toast(
                        ToastLevel::Error,
                        format!("Worktree setup failed ({})", backend.short_label()),
                        Some(err),
                    );
                }
                continue;
            };

            let title = format!(
                "[Compare · {}] {}",
                backend.short_label(),
                prompt.chars().take(36).collect::<String>()
            );
            let now = local_hhmm_now();
            let compare_model_id = self.store.effective_turn_model_id(&tid, backend);
            let compare_limit = self.store.known_model_context_limit(&compare_model_id);
            let thread = Thread {
                id: tid.clone(),
                project_id: proj_id.clone(),
                title,
                status: SessionStatus::Streaming,
                work_mode: self.store.config.default_work_mode,
                model_id: compare_model_id,
                agent_backend: backend,
                reasoning_effort: self.store.config.default_reasoning_effort,
                workspace_strategy: WorkspaceStrategy::Worktree {
                    branch: branch.clone(),
                    path: created_wt.display().to_string(),
                },
                pinned: false,
                unread: true,
                diff_added: 0,
                diff_removed: 0,
                context_used_tokens: 0,
                context_limit_tokens: compare_limit,
                last_input_tokens: None,
                last_turn_input_tokens: None,
                active_context_tokens_est: None,
                pending_compaction_request_id: None,
                updated_at: now.clone(),
                created_at_ms: Utc::now().timestamp_millis(),
                last_activity_ms: Utc::now().timestamp_millis(),
                pinned_at_ms: 0,
                archived: false,
                archived_at_ms: 0,
                module_overrides: Default::default(),
                scenario_id: self
                    .store
                    .active_thread()
                    .and_then(|t| t.scenario_id.clone()),
            };
            let turn_model_id = thread.model_id.clone();
            let race_scenario_id = thread.scenario_id.clone();
            let _ = self.store.db.upsert_thread(&thread);
            self.store.threads.insert(0, thread);
            self.store.thread_backends.insert(tid.clone(), backend);
            let turn_id = format!("turn-{}", Uuid::new_v4());
            let items = vec![
                TimelineItem::UserMessage {
                    id: format!("msg-{}", Uuid::new_v4()),
                    text: prompt.clone(),
                    chips: Vec::new(),
                    timestamp: now,
                },
                TimelineItem::AssistantTurn {
                    id: turn_id.clone(),
                    model_id: turn_model_id,
                    agent_backend: Some(backend),
                    thinking: None,
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: String::new(),
                    segments: Vec::new(),
                    is_streaming: true,
                    tokens_in: 0,
                    tokens_out: 0,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                    duration_ms: 0,
                },
            ];
            self.store
                .active_turn_timings
                .insert(turn_id.clone(), ActiveTurnTiming::start_now());
            self.store.timelines.insert(tid.clone(), items);
            if slot == 0 {
                self.store.select_thread(&tid);
            }

            let session_dir = DesktopConfig::desktop_home_dir()
                .join("sessions")
                .join(&tid);
            let adaptive_plugins = self.store.config.adaptive_plugin_routing;
            let (race_provider, race_model_id, race_effort, mut race_env) =
                if backend == AgentBackend::Native {
                    let raw_m = self.store.config.default_model_id.clone();
                    let route = self.store.resolve_native_harness_route(&raw_m);
                    let eff = supported_reasoning_efforts(
                        backend,
                        route.model_id.as_deref().unwrap_or(&raw_m),
                        &[],
                    )
                    .map(|s| s.default.as_cli_arg().to_owned());
                    (route.provider, route.model_id, eff, route.extra_env)
                } else {
                    (None, None, None, Vec::new())
                };
            race_env.extend(self.store.live_turn_env_overrides.iter().cloned());
            let profile_overlays: Vec<PathBuf> = self
                .store
                .materialize_thread_module_overlay(&tid)
                .into_iter()
                .collect();
            let (_handle, mut rx) = spawn_live_harness_turn(
                &self.store.runtime,
                LiveTurnRequest {
                    harness_bin: harness_bin.clone(),
                    workdir: created_wt,
                    thread_id: tid,
                    turn_id,
                    prompt: prompt.clone(),
                    provider: race_provider,
                    model_id: race_model_id,
                    effort: race_effort,
                    executor: backend.executor_flag().map(str::to_owned),
                    scenario_id: race_scenario_id,
                    session_dir: Some(session_dir),
                    profile_overlays,
                    mock_script: None,
                    adaptive_plugins,
                    extra_env: race_env,
                },
            );
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(ev) = rx.recv().await {
                    let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                    let schedule_updated = matches!(ev, LiveTurnEvent::ScheduleUpdated { .. });
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_live_turn_event(ev);
                        if schedule_updated {
                            this.refresh_schedules_from_daemon(cx);
                        }
                        if is_complete {
                            this.refresh_live_git_diff(cx);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        self.store.push_toast(
            ToastLevel::Success,
            format!(
                "Parallel Compare Launched: {} vs {}",
                first.short_label(),
                second.short_label()
            ),
            Some("Switch between the 2 Worktree threads to compare Diffs and merge the winner.".into()),
        );
        cx.notify();
    }

    /// Toggles the active thread between `Current checkout` and a real isolated Git Worktree.
    pub fn toggle_workspace_strategy_live(&mut self, cx: &mut Context<Self>) {
        let is_currently_worktree = self
            .store
            .active_thread()
            .is_some_and(|t| t.workspace_strategy.is_worktree());
        if is_currently_worktree {
            self.switch_to_main_checkout_live(cx);
            return;
        }
        let has_real_git = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .is_some_and(|d| detect_git_branch(&d).is_some());
        if !has_real_git {
            self.store.toggle_workspace_strategy();
            cx.notify();
            return;
        }
        self.create_new_worktree_live(None, cx);
    }

    /// Creates a brand-new isolated Git worktree under the canonical root
    /// (`$QIOQIO_WORKTREES_DIR` / `~/.qioqio/worktrees/<repo>/<branch>`) and attaches the active
    /// thread without modifying the main repository checkout.
    pub fn create_new_worktree_live(
        &mut self,
        custom_branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .and_then(|d| {
                detect_git_branch(&d)?;
                Some(git_main_worktree_root(&d).unwrap_or(d))
            })
        else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "No local Git repository", "当前项目不是本地 Git 仓库"),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Open a local Git repository before creating an isolated worktree.",
                        "请先打开本地 Git 仓库后再创建隔离 Worktree。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        };

        let branch = match custom_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match validate_git_branch_name(raw) {
                Ok(valid) => valid,
                Err(err) => {
                    self.store.push_toast(ToastLevel::Warning, "Invalid branch name", Some(err));
                    cx.notify();
                    return;
                }
            },
            None => {
                let prefix = self.store.config.worktree_prefix.clone();
                let mut candidate = format!("{prefix}wt-{}", &Uuid::new_v4().simple().to_string()[..6]);
                while self.store.git_branches.iter().any(|b| b == &candidate)
                    || self
                        .store
                        .git_worktrees
                        .iter()
                        .any(|wt| wt.branch.as_deref() == Some(candidate.as_str()))
                {
                    candidate = format!("{prefix}wt-{}", &Uuid::new_v4().simple().to_string()[..6]);
                }
                candidate
            }
        };

        let wt_root = self.store.config.resolve_worktree_root_dir();
        let mut wt_path = compute_canonical_worktree_path(&wt_root, &repo_dir, &branch);
        if wt_path.exists() && !wt_path.join(".git").exists() {
            let suffix = &Uuid::new_v4().simple().to_string()[..4];
            let next_name = format!(
                "{}-{suffix}",
                wt_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("worktree")
            );
            wt_path.set_file_name(next_name);
        }

        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_add(&repo_dir, &branch_clone, &wt_path);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(created_path) => {
                            let path_str = created_path.display().to_string();
                            let short_path = shorten_display_path(&created_path);
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Worktree {
                                    branch: branch.clone(),
                                    path: path_str,
                                };
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.branch_switcher_open = false;
                            this.store.env_switcher_open = false;
                            this.store.env_ssh_submenu_open = false;
                            this.store.branch_create_mode = false;
                            this.store.branch_switcher_query.clear();
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => format!("Worktree ready ({branch})"),
                                    Locale::ZhCn => format!("已创建 Worktree（{branch}）"),
                                },
                                Some(short_path),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                crate::i18n::tr(locale, "Git Worktree Failed", "创建 Worktree 失败"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Attaches the active thread to an existing Git worktree discovered via `git worktree list`.
    pub fn attach_existing_worktree_live(&mut self, wt: GitWorktreeInfo, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        if wt.is_main {
            self.switch_to_main_checkout_live(cx);
            return;
        }
        let locale = self.store.active_locale();
        if !wt.path.is_dir() {
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "Worktree folder missing", "Worktree 目录不存在"),
                Some(shorten_display_path(&wt.path)),
            );
            self.refresh_live_git_diff(cx);
            cx.notify();
            return;
        }
        let branch_label = wt
            .branch
            .clone()
            .or_else(|| detect_git_branch(&wt.path))
            .unwrap_or_else(|| {
                let short_sha: String = wt.head_sha.chars().take(7).collect();
                if short_sha.is_empty() {
                    "detached".to_string()
                } else {
                    short_sha
                }
            });
        let path_str = wt.path.display().to_string();
        let short_path = shorten_display_path(&wt.path);
        if let Some(tid) = self.store.active_thread_id.clone()
            && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
        {
            t.workspace_strategy = WorkspaceStrategy::Worktree {
                branch: branch_label.clone(),
                path: path_str,
            };
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.branch_switcher_open = false;
        self.store.env_switcher_open = false;
        self.store.env_ssh_submenu_open = false;
        self.store.branch_create_mode = false;
        self.store.branch_switcher_query.clear();
        self.store.sync_terminal_cwd_to_active_project();
        self.refresh_live_git_diff(cx);
        self.store.push_toast(
            ToastLevel::Success,
            match locale {
                Locale::EnUs => format!("Switched to worktree ({branch_label})"),
                Locale::ZhCn => format!("已切换至 Worktree（{branch_label}）"),
            },
            Some(short_path),
        );
        cx.notify();
    }

    /// Switches the active thread back to the main repository checkout (`WorkspaceStrategy::Local`)
    /// without deleting any linked worktrees on disk.
    pub fn switch_to_main_checkout_live(&mut self, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let locale = self.store.active_locale();
        if let Some(tid) = self.store.active_thread_id.clone()
            && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
        {
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.branch_switcher_open = false;
        self.store.env_switcher_open = false;
        self.store.env_ssh_submenu_open = false;
        self.store.branch_create_mode = false;
        self.store.branch_switcher_query.clear();
        self.store.sync_terminal_cwd_to_active_project();
        self.refresh_live_git_diff(cx);
        self.store.push_toast(
            ToastLevel::Info,
            crate::i18n::tr(
                locale,
                "Switched to main checkout",
                "已切回主工作目录",
            ),
            None,
        );
        cx.notify();
    }

    /// Creates a new local Git branch from current HEAD and checks it out (`git checkout -b`).
    pub fn create_and_checkout_branch_live(
        &mut self,
        raw_branch: String,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let locale = self.store.active_locale();
        let clean = match validate_git_branch_name(&raw_branch) {
            Ok(b) => b,
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Warning,
                    crate::i18n::tr(locale, "Invalid branch name", "分支名不合法"),
                    Some(err),
                );
                cx.notify();
                return;
            }
        };
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "No local Git repository", "当前项目不是本地 Git 仓库"),
                None,
            );
            cx.notify();
            return;
        };
        let active_tid = self.store.active_thread_id.clone();
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let branch_clone = clean.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_create_and_checkout_branch(&dir, &branch_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(created) => {
                            if let Some(tid) = active_tid
                                && let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid)
                                && let WorkspaceStrategy::Worktree { ref mut branch, .. } =
                                    t.workspace_strategy
                            {
                                *branch = created.clone();
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.branch_switcher_open = false;
                            this.store.branch_create_mode = false;
                            this.store.branch_switcher_query.clear();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => format!("Created & checked out {created}"),
                                    Locale::ZhCn => format!("已创建并检出分支 {created}"),
                                },
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Failed creating branch {clean}"),
                                    Locale::ZhCn => format!("创建分支 {clean} 失败"),
                                },
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Removes any linked Git worktree by disk path and resets any threads bound to it back to `Local`.
    pub fn remove_worktree_by_path_live(
        &mut self,
        wt_path: PathBuf,
        branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .map(|d| git_main_worktree_root(&d).unwrap_or(d))
        else {
            return;
        };
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let wt_path_clone = wt_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_remove(&repo_dir, &wt_path_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(()) => {
                            let target_str = wt_path.display().to_string();
                            for t in &mut this.store.threads {
                                let matches = match &t.workspace_strategy {
                                    WorkspaceStrategy::Worktree { path, .. } => {
                                        path == &target_str
                                            || paths_refer_to_same_dir(
                                                std::path::Path::new(path),
                                                &wt_path,
                                            )
                                    }
                                    WorkspaceStrategy::Local => false,
                                };
                                if matches {
                                    t.workspace_strategy = WorkspaceStrategy::Local;
                                    let _ = this.store.db.upsert_thread(t);
                                }
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            let label = branch.unwrap_or_else(|| shorten_display_path(&wt_path));
                            this.store.push_toast(
                                ToastLevel::Info,
                                match locale {
                                    Locale::EnUs => format!("Removed worktree ({label})"),
                                    Locale::ZhCn => format!("已移除 Worktree（{label}）"),
                                },
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                crate::i18n::tr(
                                    locale,
                                    "Remove Worktree Failed",
                                    "移除 Worktree 失败",
                                ),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Merges the active thread's Git Worktree branch cleanly into the project's base checkout.
    pub fn merge_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { branch, .. }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_merge_into_base(&repo_dir, &branch);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(msg) => {
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(ToastLevel::Success, "Worktree Merged", Some(msg));
                        }
                        Err(err) => {
                            this.store.push_toast(ToastLevel::Error, "Worktree Merge Failed", Some(err));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Removes the active thread's isolated Git Worktree from disk and switches the thread back to Local.
    pub fn remove_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { path, branch }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let wt_path = resolve_existing_dir(&path).unwrap_or_else(|| repo_dir.join(&path));
        self.remove_worktree_by_path_live(wt_path, Some(branch), cx);
    }

    /// Pushes the active project's current branch and creates a PR via non-blocking `gh`
    /// (falling back to copying/reporting the GitHub/GitLab compare PR URL when `gh` is unavailable).
    pub fn push_and_create_pr_live(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            self.store.push_toast(
                ToastLevel::Warning,
                "No local Git repository",
                Some("Open a local Git project before pushing or creating a PR.".into()),
            );
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_push_and_smart_pr(&dir, &title);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(outcome) => {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                outcome.url.clone(),
                            ));
                            let heading = if outcome.created_via_gh {
                                format!("Pull Request Created ({})", outcome.branch)
                            } else {
                                format!("Branch Pushed · PR URL Copied ({})", outcome.branch)
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                heading,
                                Some(outcome.url),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Push / PR Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Clones a remote Git URL (or `owner/repo`) into `~/qioqio-workspaces/<repo>` and adds it as a Project.
    pub fn clone_git_repo_live(&self, raw_url: String, cx: &mut Context<Self>) {
        let dest_parent = std::env::var("QIOQIO_WORKSPACES_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir())
                    .join("qioqio-workspaces")
            });
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_clone_repo(&raw_url, &dest_parent);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(cloned_dir) => {
                            this.store.add_project_from_path(&cloned_dir);
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                "Repository Cloned",
                                Some(cloned_dir.display().to_string()),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git Clone Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Switches the active real Git repository to `branch` and refreshes diffs/branches.
    /// If `branch` is already checked out in another linked worktree (or the main checkout),
    /// attaches smoothly to that worktree instead of failing with a Git worktree conflict.
    pub fn checkout_branch_live(&mut self, branch: String, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            return;
        };
        if let Some(occupied) = self
            .store
            .git_worktrees
            .iter()
            .find(|wt| {
                wt.branch.as_deref() == Some(branch.as_str())
                    && !paths_refer_to_same_dir(&wt.path, &dir)
            })
            .cloned()
        {
            self.attach_existing_worktree_live(occupied, cx);
            return;
        }
        let active_tid = self.store.active_thread_id.clone();
        self.store.worktree_op_in_flight = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_checkout_branch(&dir, &branch_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(()) => {
                            if let Some(tid) = active_tid
                                && let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid)
                                && let WorkspaceStrategy::Worktree {
                                    branch: ref mut wt_branch,
                                    ..
                                } = t.workspace_strategy
                            {
                                *wt_branch = branch.clone();
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.branch_switcher_open = false;
                            this.store.branch_create_mode = false;
                            this.store.branch_switcher_query.clear();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => format!("Switched branch to {branch}"),
                                    Locale::ZhCn => format!("已切换至分支 {branch}"),
                                },
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Failed switching to {branch}"),
                                    Locale::ZhCn => format!("切换至分支 {branch} 失败"),
                                },
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles staging for a diff file: executes real `git add` / `git reset` on local repos
    /// and refreshes the live Git snapshot; falls back to in-memory toggle for demo presets.
    pub fn toggle_diff_file_staged_live(&mut self, file_id: String, cx: &mut Context<Self>) {
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());
        let maybe_file = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .map(|f| (f.path.clone(), !f.staged));

        let (Some(dir), Some((rel_path, next_staged))) = (maybe_real, maybe_file) else {
            self.store.toggle_diff_file_staged(&file_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_file(&dir, &rel_path, next_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!(
                                    "Failed {} {path_for_toast}",
                                    if next_staged { "staging" } else { "unstaging" }
                                ),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes a real `git commit -m <message>` on a local Git repo (auto-staging all changes
    /// if nothing is currently staged), or preserves mock toast behavior on virtual demo presets.
    pub fn commit_active_project_live(&mut self, raw_message: String, cx: &mut Context<Self>) {
        let title = if raw_message.trim().is_empty() {
            "feat(desktop): workspace update".to_string()
        } else {
            raw_message.trim().to_string()
        };
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());

        let Some(dir) = maybe_real else {
            self.store.git_modal_open = false;
            self.store.push_toast(
                ToastLevel::Success,
                "Committed (demo preset)",
                Some(title),
            );
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let msg_clone = title.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_commit_staged(&dir, &msg_clone, true);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(sha) => {
                            this.store.git_modal_open = false;
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Committed {sha}"),
                                Some(title),
                            );
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git commit failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Ensures the active terminal tab has a live persistent interactive PTY shell (`$SHELL`),
    /// resolving a real existing directory on disk and draining raw PTY bytes into `alacritty_terminal`.
    pub fn ensure_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        self.store.sync_terminal_cwd_to_active_project();
        let idx = self.store.active_terminal_idx;
        let rt = self.store.runtime.clone();
        let started = self.store.terminals.get_mut(idx).and_then(|term| {
            let term_id = term.id.clone();
            term.start_pty_session(&rt).map(|rx| (term_id, rx))
        });

        if let Some((term_id, mut rx)) = started {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(chunk) = rx.recv().await {
                    let ok = weak.update(cx, |this, cx| {
                        if let Some(term) = this
                            .store
                            .terminals
                            .iter_mut()
                            .find(|t| t.id == term_id)
                        {
                            term.feed_bytes(&chunk);
                            this.store.terminal_output_seq =
                                this.store.terminal_output_seq.wrapping_add(1);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
                let _ = weak.update(cx, |_, cx| {
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        }
    }

    pub fn add_terminal_tab_live(&mut self, cx: &mut Context<Self>) {
        self.store.add_terminal_tab();
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn close_terminal_tab_live(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.store.close_terminal_tab(idx);
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if self.store.terminal_open {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();
    }

    pub fn restart_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.stop_pty();
            term.clear();
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn resize_active_terminal(&mut self, cols: usize, rows: usize, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx)
            && (term.cols() != cols || term.rows() != rows)
        {
            term.resize(cols, rows);
            cx.notify();
        }
    }

    pub fn clear_active_terminal(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let is_live = self
            .store
            .terminals
            .get(idx)
            .is_some_and(EmbeddedTerminal::has_live_pty);
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.clear();
            if is_live {
                let _ = term.write_pty_bytes(b"\x0c");
            }
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if !is_live {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();
    }

    pub fn send_terminal_pty_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let needs_start = self
            .store
            .terminals
            .get(idx)
            .is_some_and(|t| matches!(t.pty_status(), PtyStatus::Idle));
        if needs_start {
            self.ensure_active_terminal_pty(cx);
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.write_pty_bytes(bytes);
        }
        cx.notify();
    }

    pub fn send_terminal_ctrl_c(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx)
            && term.send_ctrl_c()
        {
            cx.notify();
        }
    }

    /// Executes a command line directly in the active persistent interactive PTY shell.
    pub fn run_terminal_command_live(&mut self, raw_cmd: String, cx: &mut Context<Self>) {
        let trimmed = raw_cmd.trim();
        if trimmed == "clear" || trimmed == "cls" {
            self.clear_active_terminal(cx);
            return;
        }
        self.ensure_active_terminal_pty(cx);
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.send_pty_line(&raw_cmd);
        }
        cx.notify();

        if !trimmed.is_empty() {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(750))
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.refresh_live_git_diff(cx);
                });
            })
            .detach();
        }
    }
}
