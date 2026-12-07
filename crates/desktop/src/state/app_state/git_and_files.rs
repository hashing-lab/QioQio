use super::*;

impl AppState {
    pub fn new(store: DesktopStore) -> Self {
        Self { store }
    }

    /// Confirms switching agents from an active session: creates a brand-new thread bound to the
    /// target agent in the same workspace, preserves the original thread intact, and automatically
    /// sends the compressed conversation handoff prompt into the new session.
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
        let trimmed = raw_text.trim();
        if let Some(cmd) = trimmed.split_whitespace().next() {
            match cmd {
                "/compare" => {
                    let arg = trimmed.strip_prefix("/compare").unwrap_or("").trim().to_owned();
                    self.spawn_parallel_worktree_compare(arg, cx);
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
                _ => {}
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
                if let Some(harness_bin) = find_qioqio_harness_bin() {
                    let workdir = self.store.active_workdir().unwrap_or_else(|| {
                        let scratch = DesktopConfig::desktop_home_dir().join("scratch");
                        let _ = std::fs::create_dir_all(&scratch);
                        scratch
                    });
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
                    let (provider, model_id, effort, mut extra_env) =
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
                            (route.provider, route.model_id, eff, route.extra_env)
                        } else {
                            let dynamic = self.store.dynamic_acp_models_for_active_backend();
                            let acp_model = dynamic
                                .iter()
                                .any(|c| c.value == raw_model_id)
                                .then_some(raw_model_id);
                            (None, acp_model, None, Vec::new())
                        };
                    extra_env.extend(self.store.live_turn_env_overrides.iter().cloned());
                    let effective_prompt = match work_mode {
                        WorkMode::Plan => format!(
                            "[Mode: Plan — inspect and propose a concrete plan before modifying files]\n\n{prompt}"
                        ),
                        WorkMode::Act | WorkMode::Auto => prompt,
                    };
                    let executor = active_backend.executor_flag().map(str::to_string);
                    let safe_tid: String = thread_id
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let session_dir = DesktopConfig::desktop_home_dir()
                        .join("sessions")
                        .join(if safe_tid.is_empty() {
                            "default"
                        } else {
                            &safe_tid
                        });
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
                            summary: format!(
                                "Auto-checkpoint before turn ({} file(s) changed)",
                                cp.files_changed
                            ),
                        };
                        if let Some(items) = self.store.timelines.get_mut(&thread_id) {
                            let insert_pos = items.len().saturating_sub(2);
                            items.insert(insert_pos, marker);
                        }
                    }
                    let adaptive_plugins = self.store.config.adaptive_plugin_routing;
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
                            session_dir: Some(session_dir),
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
                            let ok = weak.update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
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
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_stream_delta(delta);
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
    /// `DiffPanel` hunks, file counts, branch name, local branches, and `@file` workspace index.
    pub fn refresh_live_git_diff(&self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(dir) = self.store.active_workdir() else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let snap = inspect_workspace_git(&dir);
            let files = list_workspace_files(&dir, 500);
            let branches = git_list_branches(&dir);
            let _ = tx.send((snap, files, branches));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((snap, files, branches)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.apply_git_snapshot(&tid, snap);
                    this.store.workspace_files = files;
                    this.store.git_branches = branches;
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
        let proj_slug: String = proj_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let stamp = Uuid::new_v4().to_string()[..6].to_owned();
        let prefix = self.store.config.worktree_prefix.clone();

        for (slot, backend) in pair.into_iter().enumerate() {
            let tid = format!("cmp-{stamp}-{}", slot + 1);
            let branch = format!("{prefix}cmp-{stamp}-{}", backend.short_label().to_ascii_lowercase());
            let safe_branch: String = branch
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                .collect();
            let wt_path = DesktopConfig::desktop_home_dir()
                .join("worktrees")
                .join(&proj_slug)
                .join(&safe_branch);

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
            let now = Utc::now().format("%H:%M").to_string();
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
                active_context_tokens_est: None,
                updated_at: now.clone(),
                last_activity_ms: Utc::now().timestamp_millis(),
                pinned_at_ms: 0,
            };
            let turn_model_id = thread.model_id.clone();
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
                    thinking: Some(ThinkingBlock {
                        duration_ms: 0,
                        text: String::new(),
                        expanded: false,
                        is_active: true,
                    }),
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: String::new(),
                    is_streaming: true,
                    tokens_in: 0,
                    tokens_out: 0,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                    duration_ms: 0,
                },
            ];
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
                    session_dir: Some(session_dir),
                    mock_script: None,
                    adaptive_plugins,
                    extra_env: race_env,
                },
            );
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(ev) = rx.recv().await {
                    let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_live_turn_event(ev);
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
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let is_currently_worktree = self
            .store
            .active_thread()
            .is_some_and(|t| t.workspace_strategy.is_worktree());
        if is_currently_worktree {
            self.store.toggle_workspace_strategy();
            self.store.sync_terminal_cwd_to_active_project();
            self.refresh_live_git_diff(cx);
            cx.notify();
            return;
        }
        let Some((repo_dir, proj_name)) = self.store.active_project().and_then(|p| {
            let d = resolve_existing_dir(&p.root_path)?;
            detect_git_branch(&d)?;
            Some((d, p.name.clone()))
        }) else {
            self.store.toggle_workspace_strategy();
            cx.notify();
            return;
        };

        let slug: String = tid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(10)
            .collect();
        let proj_slug: String = proj_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let branch = format!("{}{}", self.store.config.worktree_prefix, slug);
        let safe_branch: String = branch
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
            .collect();
        let wt_path = DesktopConfig::desktop_home_dir()
            .join("worktrees")
            .join(proj_slug)
            .join(safe_branch);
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
                    match result {
                        Ok(created_path) => {
                            let path_str = created_path.display().to_string();
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Worktree {
                                    branch: branch.clone(),
                                    path: path_str.clone(),
                                };
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Worktree ready ({branch})"),
                                Some(path_str),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git Worktree Failed",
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
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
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
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_remove(&repo_dir, &wt_path);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Local;
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Info,
                                format!("Removed worktree ({branch})"),
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Remove Worktree Failed",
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
    pub fn checkout_branch_live(&mut self, branch: String, cx: &mut Context<Self>) {
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            return;
        };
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
                    match result {
                        Ok(()) => {
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Switched branch to {branch}"),
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Failed switching to {branch}"),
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

    /// Ensures the active terminal tab has a live persistent interactive PTY shell (`$SHELL`)
    /// when its `cwd` exists on disk, draining raw PTY output bytes into `alacritty_terminal`.
    pub fn ensure_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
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
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn restart_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.stop_pty();
            term.clear();
        }
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn send_terminal_pty_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.ensure_active_terminal_pty(cx);
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.write_pty_bytes(bytes);
        }
    }

    pub fn send_terminal_ctrl_c(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx)
            && term.send_ctrl_c()
        {
            cx.notify();
        }
    }

    /// Executes a command in the active embedded terminal: uses the persistent interactive PTY
    /// shell (`rightkit-pty` + `$SHELL`) when `cwd` exists on disk, falling back to mock shell
    /// commands only for virtual demo paths.
    pub fn run_terminal_command_live(&mut self, raw_cmd: String, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let is_real_dir = self
            .store
            .terminals
            .get(idx)
            .and_then(|t| resolve_existing_dir(&t.cwd))
            .is_some();

        if !is_real_dir {
            self.store.run_terminal_command(&raw_cmd);
            cx.notify();
            return;
        }

        self.ensure_active_terminal_pty(cx);
        let trimmed = raw_cmd.trim();
        if let Some(term) = self.store.terminals.get_mut(idx) {
            if trimmed == "clear" || trimmed == "cls" {
                term.clear();
                let _ = term.send_pty_line("clear");
            } else {
                let _ = term.send_pty_line(&raw_cmd);
            }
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
