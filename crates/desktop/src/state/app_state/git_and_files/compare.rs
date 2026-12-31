use super::*;

impl AppState {
    /// Spawns 2 isolated Git Worktree threads for the active real Git project and dispatches
    /// the same prompt in parallel to two distinct local backends (for side-by-side Diff compare).
    pub fn spawn_parallel_worktree_compare(&mut self, raw_prompt: String, cx: &mut Context<Self>) {
        let prompt = raw_prompt.trim().to_owned();
        if prompt.is_empty() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(locale, "Usage: /compare <prompt>", "用法：/compare <提示词>"),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Dispatches one prompt in parallel across 2 isolated Git Worktree threads.",
                        "在 2 个独立的 Git Worktree 对话中并行执行同一提示词。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        }
        let Some((proj_id, proj_name, repo_dir)) = self.store.active_project().and_then(|p| {
            let d = resolve_existing_dir(&p.root_path)?;
            detect_git_branch(&d)?;
            Some((p.id.clone(), p.name.clone(), d))
        }) else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Open a local Git project first",
                    "请先打开本地 Git 项目",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Parallel Worktree compare requires a local Git repository.",
                        "并行 Worktree 对比需要在本地 Git 仓库中运行。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        };
        let Some(harness_bin) = self
            .store
            .resolved_harness_bin_override
            .clone()
            .filter(|p| p.is_file())
            .or_else(find_qioqio_harness_bin)
        else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(
                    locale,
                    "qioqio-harness binary not found",
                    "未找到 qioqio-harness 执行程序",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Check Settings → Environment to verify the local runtime.",
                        "请在「设置 → 环境」检查本地运行时状态。",
                    )
                    .to_owned(),
                ),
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
                    let locale = self.store.active_locale();
                    let backend_label = backend.short_label();
                    self.store.push_toast(
                        ToastLevel::Error,
                        match locale {
                            crate::i18n::Locale::EnUs => {
                                format!("Worktree setup failed ({backend_label})")
                            }
                            crate::i18n::Locale::ZhCn => {
                                format!("Worktree 创建失败（{backend_label}）")
                            }
                        },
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
                module_option_overrides: Default::default(),
                scenario_id: self
                    .store
                    .active_thread()
                    .and_then(|t| t.scenario_id.clone()),
                room_config: None,
                synced_event_head_id: None,
                resume_pending: false,
                title_source: ThreadTitleSource::AutoGenerated,
            };
            let turn_model_id = thread.model_id.clone();
            let race_scenario_id = thread.scenario_id.clone();
            self.store.threads.insert(0, thread.clone());
            self.store.thread_backends.insert(tid.clone(), backend);
            let turn_id = format!("turn-{}", Uuid::new_v4());
            let items = vec![
                TimelineItem::UserMessage {
                    id: format!("msg-{}", Uuid::new_v4()),
                    text: prompt.clone(),
                    chips: Vec::new(),
                    timestamp: now,
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: turn_id.clone(),
                    model_id: turn_model_id.clone(),
                    agent_backend: Some(backend),
                    participant: None,
                    task_worktree_id: None,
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
            let _ = self.store.db.commit_thread_and_timeline(&thread, &items);
            self.store
                .active_turn_timings
                .insert(turn_id.clone(), ActiveTurnTiming::start_now());
            self.store.timelines.insert(tid.clone(), items);
            if slot == 0 {
                self.store.select_thread(&tid);
            }

            let session_dir = self.store.thread_session_dir(&tid);
            let adaptive_plugins = self.store.config.adaptive_plugin_routing;
            let (race_provider, race_model_id, race_effort, mut race_env) =
                if backend == AgentBackend::Native {
                    let route = self.store.resolve_native_harness_route(&turn_model_id);
                    let eff = supported_reasoning_efforts(
                        backend,
                        route.model_id.as_deref().unwrap_or(&turn_model_id),
                        &[],
                    )
                    .map(|s| s.default.as_cli_arg().to_owned());
                    (route.provider, route.model_id, eff, route.extra_env)
                } else {
                    let route = self.store.resolve_acp_harness_route(backend, &turn_model_id);
                    let acp_opts = self
                        .store
                        .acp_config_options
                        .get(&backend)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let eff = supported_reasoning_efforts(
                        backend,
                        route.model_id.as_deref().unwrap_or(&turn_model_id),
                        acp_opts,
                    )
                    .map(|s| s.default.as_cli_arg().to_owned());
                    (None, route.model_id, eff, route.extra_env)
                };
            race_env.extend(self.store.live_turn_env_overrides.iter().cloned());
            let race_project = self.store.active_project();
            let asset_proj_root = race_project
                .filter(|p| !p.is_remote())
                .and_then(|p| crate::infra::git::resolve_existing_dir(&p.root_path));
            let asset_proj_id = race_project.map(|p| p.id.as_str());
            race_env.extend(
                self.store
                    .collect_asset_space_env_vars(asset_proj_root.as_deref(), asset_proj_id),
            );
            let profile_overlays: Vec<PathBuf> = self
                .store
                .materialize_thread_module_overlay(&tid)
                .into_iter()
                .collect();
            let (handle, mut rx) = spawn_live_harness_turn(
                &self.store.runtime,
                LiveTurnRequest {
                    harness_bin: harness_bin.clone(),
                    workdir: created_wt,
                    thread_id: tid.clone(),
                    turn_id: turn_id.clone(),
                    prompt: prompt.clone(),
                    client_msg_id: None,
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
                    remote_ssh: None,
                },
            );
            self.store.local_sessions.insert(tid.clone(), handle);
            let tid_for_loop = tid.clone();
            let turn_id_for_loop = turn_id;
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(ev) = rx.recv().await {
                    let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                    let schedule_updated = matches!(ev, LiveTurnEvent::ScheduleUpdated { .. });
                    let live_view_updated = matches!(ev, LiveTurnEvent::LiveViewUpdated { .. });
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_live_turn_event(ev);
                        if schedule_updated {
                            this.refresh_schedules_from_daemon(cx);
                        }
                        if live_view_updated {
                            this.probe_active_thread_live_views(false, cx);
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
                let _ = weak.update(cx, |this, cx| {
                    this.store
                        .finish_local_session(&tid_for_loop, &turn_id_for_loop);
                    cx.notify();
                });
            })
            .detach();
        }

        let locale = self.store.active_locale();
        let first_label = first.short_label();
        let second_label = second.short_label();
        self.store.push_toast(
            ToastLevel::Success,
            match locale {
                crate::i18n::Locale::EnUs => {
                    format!("Parallel compare started: {first_label} vs {second_label}")
                }
                crate::i18n::Locale::ZhCn => {
                    format!("已启动并行对比：{first_label} vs {second_label}")
                }
            },
            Some(
                crate::i18n::tr(
                    locale,
                    "Switch between the 2 Worktree threads to compare changes and merge the winner.",
                    "在 2 个 Worktree 对话间切换即可查看变更并合并较优结果。",
                )
                .to_owned(),
            ),
        );
        cx.notify();
    }
}
