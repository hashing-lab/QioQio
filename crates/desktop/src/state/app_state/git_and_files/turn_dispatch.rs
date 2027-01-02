use super::*;

impl AppState {
    pub fn submit_prompt_and_stream(&mut self, raw_text: String, cx: &mut Context<Self>) {
        if let Some(detail) = self.store.workspace_storage_error.clone() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(locale, "Workspace storage unavailable; message not sent", "工作区存储不可用，消息未发送"),
                Some(detail),
            );
            cx.notify();
            return;
        }
        self.store.close_workspace_shelf_popovers();
        if let Some(tid) = self.store.active_thread_id.clone() {
            self.store.invalidate_composer_suggestion(&tid);
        }
        let trimmed = raw_text.trim();
        if let Some(cmd) = trimmed.split_whitespace().next() {
            match cmd {
                "/feedback" => {
                    let arg = trimmed.strip_prefix("/feedback").unwrap_or("").trim();
                    self.store.open_feedback_modal((!arg.is_empty()).then_some(arg));
                    cx.notify();
                    return;
                }
                "/compare" => {
                    let arg = trimmed.strip_prefix("/compare").unwrap_or("").trim().to_owned();
                    self.spawn_parallel_worktree_compare(arg, cx);
                    return;
                }
                "/spawn" => {
                    let locale = self.store.active_locale();
                    self.store.push_toast(
                        ToastLevel::Info,
                        crate::i18n::tr(locale, "Open delegated tasks from the conversation.", "请从主对话的委派记录打开子会话。"),
                        None,
                    );
                    cx.notify();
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
                    if self
                        .store
                        .active_thread()
                        .is_some_and(Thread::is_multi_agent_room)
                    {
                        let locale = self.store.active_locale();
                        self.store.push_toast(
                            ToastLevel::Info,
                            tr(
                                locale,
                                "Room threads manage agent runtimes per member",
                                "群聊房间按成员单独配置执行运行时",
                            ),
                            Some(
                                tr(
                                    locale,
                                    "Click a member in the Member Strip or '+' to configure or add agent runtimes.",
                                    "请点击成员条中的成员或「+」按钮添加或修改各自运行时。",
                                )
                                .to_owned(),
                            ),
                        );
                        cx.notify();
                        return;
                    }
                    let arg = trimmed.strip_prefix("/agent").unwrap_or("").trim();
                    if let Some(backend) = AgentBackend::from_alias(arg) {
                        if self.store.request_agent_backend_switch(backend) {
                            self.probe_acp_models_for_backend(backend, false, cx);
                            if let Some(tid) = self.store.active_thread_id.clone() {
                                self.sync_bound_schedules_from_thread(&tid, cx);
                            }
                        }
                    } else {
                        self.store.push_toast(
                            ToastLevel::Info,
                            format!(
                                "Current agent: {}",
                                self.store.active_agent_backend.display_name()
                            ),
                            Some(
                                "Usage: /agent native|claude|codex|antigravity|zcode|codebuddy|pi"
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
                "/scenario" => {
                    let target = trimmed.trim_start_matches("/scenario").trim();
                    if target.is_empty() {
                        if let Some(summary) = self.store.active_thread_summary() {
                            self.store.push_toast(ToastLevel::Info, summary.scenario_id, None);
                        }
                        cx.notify();
                    } else {
                        self.switch_local_scenario(target, cx);
                    }
                    return;
                }
                "/mode" => {
                    let mode = self.store.active_thread().map(|thread| thread.work_mode)
                        .unwrap_or(self.store.config.default_work_mode);
                    let argument = trimmed.strip_prefix("/mode").unwrap_or("").trim();
                    let next = match argument.to_ascii_lowercase().as_str() {
                        "" | "status" => {
                            self.store.push_toast(ToastLevel::Info, format!("Mode · {}", mode.label()), None);
                            None
                        }
                        "act" => Some(WorkMode::Act),
                        "plan" => Some(WorkMode::Plan),
                        "auto" => Some(WorkMode::Auto),
                        "full_access" | "full-access" | "fullaccess" | "yolo" => {
                            Some(WorkMode::FullAccess)
                        }
                        "next" => Some(mode.next()),
                        _ => {
                            self.store.push_toast(
                                ToastLevel::Warning,
                                "Usage /mode [act|plan|auto|full_access|next]",
                                None,
                            );
                            None
                        }
                    };
                    if let Some(next) = next {
                        self.store.set_active_work_mode(next);
                    }
                    cx.notify();
                    return;
                }
                "/context" => {
                    self.store.context_popover_open = true;
                    self.refresh_local_blackboard(cx);
                    cx.notify();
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
                "/task" | "/todo" | "/todos" => {
                    let arg = trimmed
                        .strip_prefix("/todos")
                        .or_else(|| trimmed.strip_prefix("/todo"))
                        .or_else(|| trimmed.strip_prefix("/task"))
                        .unwrap_or("")
                        .trim()
                        .to_owned();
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

        // Allow `/plan <prompt>`, `/act <prompt>`, `/auto <prompt>` to switch mode and immediately
        // dispatch the trailing prompt through the full Room / Native model guard pipeline.
        let mode_prefix_rewrite = trimmed.split_whitespace().next().and_then(|cmd| {
            let mode = match cmd {
                "/plan" => WorkMode::Plan,
                "/act" => WorkMode::Act,
                "/auto" => WorkMode::Auto,
                _ => return None,
            };
            let rest = trimmed.strip_prefix(cmd).unwrap_or("").trim();
            (!rest.is_empty() || !self.store.composer_chips.is_empty())
                .then(|| (mode, rest.to_owned()))
        });
        let raw_text = if let Some((mode, rest)) = mode_prefix_rewrite {
            self.store.set_active_work_mode(mode);
            rest
        } else {
            raw_text
        };
        let trimmed = raw_text.trim();

        // Multi-agent Room threads dispatch non-slash prompts via the persistent Room Host
        // without blocking on busy sibling members or single-agent model checks.
        let is_store_slash_cmd = matches!(
            trimmed.split_whitespace().next(),
            Some(
                "/plan"
                    | "/act"
                    | "/auto"
                    | "/diff"
                    | "/tree"
                    | "/bb"
                    | "/blackboard"
                    | "/facts"
                    | "/fact-cloud"
                    | "/fc"
                    | "/terminal"
                    | "/term"
                    | "/checkpoint"
                    | "/compact"
                    | "/clear"
            )
        );
        if !is_store_slash_cmd
            && !trimmed.starts_with('/')
            && self.store.is_active_schedule_guided()
        {
            self.submit_conversational_schedule_message(raw_text, cx);
            return;
        }

        if !is_store_slash_cmd
            && self
                .store
                .active_thread()
                .is_some_and(Thread::is_multi_agent_room)
        {
            self.submit_room_message(raw_text, cx);
            return;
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
        if let Some((thread, turn, _)) = &maybe_job {
            self.last_submitted_turn = Some((thread.clone(), turn.clone()));
        }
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

    /// Retries/continues a failed turn from an `ErrorBanner` without duplicating the user's
    /// previous message bubble in the timeline.
    pub fn retry_failed_turn_and_stream(&mut self, banner_id: &str, cx: &mut Context<Self>) {
        if self.store.active_agent_backend == AgentBackend::Native {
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

        match self.store.prepare_retry_failed_turn(banner_id) {
            Ok(job) => {
                self.last_submitted_turn = Some((job.0.clone(), job.1.clone()));
                cx.notify();
                self.dispatch_turn_job(job, cx);
            }
            Err("no_prompt") => {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Info,
                    crate::i18n::tr(
                        locale,
                        "No previous prompt to retry",
                        "没有可重试的上一条提示词",
                    ),
                    None,
                );
                cx.notify();
            }
            Err("room") => {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Warning,
                    crate::i18n::tr(
                        locale,
                        "Retry is not available in multi-agent rooms",
                        "多 Agent 房间不支持直接重试",
                    ),
                    Some(
                        crate::i18n::tr(
                            locale,
                            "Select the target member in the bottom recipient selector and send a follow-up instead.",
                            "请在底部目标选择器中选中目标成员并发送后续消息。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
            }
            Err(_) => {
                cx.notify();
            }
        }
    }

    /// Regenerates the latest completed assistant turn in standard (non-room) chat by cleanly
    /// re-running the preceding user prompt without duplicating the user message bubble.
    pub fn regenerate_latest_turn_and_stream(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if let Some(detail) = self.store.workspace_storage_error.clone() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(
                    locale,
                    "Workspace storage unavailable; message not sent",
                    "工作区存储不可用，消息未发送",
                ),
                Some(detail),
            );
            cx.notify();
            return;
        }
        if self.store.active_agent_backend == AgentBackend::Native {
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

        let Some(thread_id) = self.store.active_thread_id.clone() else {
            return;
        };
        if self.store.is_room_thread(&thread_id) {
            return;
        }
        let compacting_this_thread =
            self.store.compaction_in_flight.as_deref() == Some(thread_id.as_str());
        let rewinding_this_thread = self.store.rewind_in_flight.contains(&thread_id);
        if self
            .store
            .active_thread()
            .is_some_and(|t| t.status.is_active_work())
            || self.store.is_local_session_busy(&thread_id)
            || compacting_this_thread
            || rewinding_this_thread
        {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(
                    locale,
                    "A turn is already in progress",
                    "当前轮次正在执行中，请稍候再试",
                ),
                None,
            );
            cx.notify();
            return;
        }

        let (user_idx, prompt_text, chips) = {
            let items = self
                .store
                .timelines
                .get(&thread_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let Some(latest_turn_idx) = items
                .iter()
                .rposition(|item| matches!(item, TimelineItem::AssistantTurn { .. }))
            else {
                return;
            };
            let matches_target = matches!(
                &items[latest_turn_idx],
                TimelineItem::AssistantTurn {
                    id,
                    is_streaming: false,
                    ..
                } if id == turn_id
            );
            if !matches_target {
                return;
            }
            let found_user = items[..latest_turn_idx]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(idx, item)| match item {
                    TimelineItem::UserMessage { text, chips, .. }
                        if !text.trim().is_empty() || !chips.is_empty() =>
                    {
                        Some((idx, text.clone(), chips.clone()))
                    }
                    _ => None,
                });
            let Some(found) = found_user else {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Info,
                    crate::i18n::tr(
                        locale,
                        "No previous prompt to regenerate",
                        "没有可重新生成的上一条提示词",
                    ),
                    None,
                );
                cx.notify();
                return;
            };
            found
        };

        let context_header = composer_and_handoff::format_context_chip_header(&chips);
        let prompt_for_agent = format!("{context_header}{prompt_text}");
        let backend = self.store.active_agent_backend;
        let model_id = self.store.effective_turn_model_id(&thread_id, backend);
        let new_turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);

        self.store.invalidate_composer_suggestion(&thread_id);
        let timeline = self.store.timelines.entry(thread_id.clone()).or_default();
        let previous_items = timeline.clone();
        timeline.truncate(user_idx + 1);
        timeline.push(TimelineItem::AssistantTurn {
            id: new_turn_id.clone(),
            model_id,
            agent_backend: Some(backend),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        let _ = auto_collapse_aged_thinking(
            timeline,
            &self.store.user_toggled_thinking,
            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        self.store
            .active_turn_timings
            .insert(new_turn_id.clone(), ActiveTurnTiming::start_now());
        self.store.last_streaming_persist_at.remove(&thread_id);

        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            let previous_thread = t.clone();
            t.status = SessionStatus::Streaming;
            t.resume_pending = false;
            t.agent_backend = backend;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) = self.store.db.commit_thread_and_timeline(t, timeline) {
                *t = previous_thread;
                *timeline = previous_items;
                self.store.active_turn_timings.remove(&new_turn_id);
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(
                        locale,
                        "Regenerate failed: could not save the turn",
                        "重新生成失败：无法保存当前轮次",
                    ),
                    Some(err.to_string()),
                );
                cx.notify();
                return;
            }
        } else {
            *timeline = previous_items;
            self.store.active_turn_timings.remove(&new_turn_id);
            cx.notify();
            return;
        }

        self.store.thread_backends.insert(thread_id.clone(), backend);
        self.store.pending_scroll_to_bottom = true;
        self.store.timeline_scrolled_up = false;
        self.store.sim_generation += 1;
        self.last_submitted_turn = Some((thread_id.clone(), new_turn_id.clone()));
        cx.notify();
        self.dispatch_turn_job((thread_id, new_turn_id, prompt_for_agent), cx);
    }

    /// Rewinds the active thread to a previous user message so it can be edited in the composer.
    /// When no files changed since the pre-turn checkpoint, rewinds immediately and returns the
    /// restored prompt + attachments for composer prefill; otherwise leaves `pending_undo_confirm`
    /// open so the user can decide whether to revert Git files as well.
    pub fn edit_user_message(
        &mut self,
        msg_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<RevertedPrompt> {
        if let Some(tid) = self.store.active_thread_id.as_deref()
            && self.store.compaction_in_flight.as_deref() == Some(tid)
        {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(
                    locale,
                    "Waiting for context compaction to finish",
                    "请等待上下文压缩完成后再编辑",
                ),
                None,
            );
            cx.notify();
            return None;
        }
        self.store.request_undo_to_user_message(msg_id);
        let no_file_changes = self
            .store
            .pending_undo_confirm
            .as_ref()
            .is_some_and(|p| p.changed_files.is_empty());
        if no_file_changes {
            self.confirm_pending_undo(cx)
        } else {
            cx.notify();
            None
        }
    }

    /// Immediately sends a specific queued message: refuses during in-flight context compaction,
    /// quietly cancels any active streaming/tool turn, restores the queued item's attachments,
    /// and dispatches it right away while preserving the remaining queue order.
    /// Immediately cancels any active running turn on the active thread and dispatches `raw_text`
    /// right away (without waiting for the current turn to complete).
    ///
    /// When a local `qioqio-harness` subprocess is active and holds `SessionWriteLock`, cancels
    /// that subprocess and inserts the new prompt at the head of the thread's queue so
    /// `LiveTurnEvent::TurnCancelled` drains and dispatches it as soon as the lock is released.
    pub fn interrupt_and_send_prompt(
        &mut self,
        raw_text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(detail) = self.store.workspace_storage_error.clone() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(
                    locale,
                    "Workspace storage unavailable; message not sent",
                    "工作区存储不可用，消息未发送",
                ),
                Some(detail),
            );
            cx.notify();
            return false;
        }
        let trimmed = raw_text.trim();
        if trimmed.is_empty() && self.store.composer_chips.is_empty() {
            return false;
        }
        let Some(tid) = self.store.active_thread_id.clone() else {
            self.submit_prompt_and_stream(raw_text, cx);
            return true;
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
            return false;
        }
        if !trimmed.is_empty()
            && self.store.prompt_history.last().map(String::as_str) != Some(trimmed)
        {
            self.store.prompt_history.push(trimmed.to_owned());
            if self.store.prompt_history.len() > 50 {
                self.store.prompt_history.remove(0);
            }
        }

        if self.store.is_room_thread(&tid) {
            let selected_ids: Vec<String> = self
                .store
                .threads
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.room_config.as_ref())
                .map(|cfg| {
                    cfg.selected_targets()
                        .into_iter()
                        .map(|p| p.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            for mid in &selected_ids {
                let _ = self.store.cancel_room_member(&tid, mid);
            }
            self.submit_room_message(raw_text, cx);
            return true;
        }

        if let Some(handle) = self.store.local_sessions.get(&tid)
            && !handle.is_room
        {
            let chips = std::mem::take(&mut self.store.composer_chips);
            handle.cancel();
            self.store
                .queued_messages
                .entry(tid)
                .or_default()
                .insert(
                    0,
                    QueuedMessage {
                        id: Uuid::new_v4().to_string(),
                        text: trimmed.to_owned(),
                        created_at: local_hhmm_now(),
                        chips,
                        schedule_id: None,
                        schedule_run_id: None,
                        work_mode_override: None,
                    },
                );
            cx.notify();
            return true;
        }

        if self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| t.status.is_active_work())
        {
            self.store.stop_thread_quietly(&tid);
        }
        self.submit_prompt_and_stream(raw_text, cx);
        true
    }

    /// Resumes an interrupted thread from its recovered session checkpoint (`events.jsonl` lineage).
    /// When `full_access` is true, upgrades the thread to `WorkMode::FullAccess` before dispatching.
    pub fn resume_interrupted_thread(
        &mut self,
        thread_id: String,
        full_access: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(detail) = self.store.workspace_storage_error.clone() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(
                    locale,
                    "Workspace storage unavailable; cannot resume task",
                    "工作区存储不可用，无法续跑任务",
                ),
                Some(detail),
            );
            cx.notify();
            return false;
        }
        if self.store.compaction_in_flight.as_deref() == Some(thread_id.as_str()) {
            cx.notify();
            return false;
        }
        let already_running = self.store.is_local_session_busy(&thread_id)
            || self
                .store
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .is_some_and(|t| t.status.is_active_work());
        if already_running {
            self.store.dismiss_interrupted_resume(&thread_id);
            cx.notify();
            return false;
        }
        if self.store.is_room_thread(&thread_id) {
            if full_access {
                self.store
                    .set_thread_work_mode_only(&thread_id, WorkMode::FullAccess);
            }
            self.store.dismiss_interrupted_resume(&thread_id);
            // Restore original recipient target from the latest UserMessage if present.
            if let Some(last_handles) = self.store.timelines.get(&thread_id).and_then(|items| {
                items.iter().rev().find_map(|item| match item {
                    TimelineItem::UserMessage {
                        target_member_handles,
                        ..
                    } if !target_member_handles.is_empty() => Some(target_member_handles.clone()),
                    _ => None,
                })
            }) && let Some(cfg) = self
                .store
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .and_then(|t| t.room_config.as_ref())
            {
                let matched_ids: Vec<String> = cfg
                    .participants
                    .iter()
                    .filter(|p| {
                        last_handles.iter().any(|h| {
                            p.handle
                                .trim_start_matches('@')
                                .eq_ignore_ascii_case(h.trim_start_matches('@'))
                        })
                    })
                    .map(|p| p.id.clone())
                    .collect();
                if matched_ids.len() > 1 && matched_ids.len() == cfg.participants.len() {
                    let _ = self
                        .store
                        .set_default_room_target(&thread_id, Some(crate::domain::ROOM_TARGET_ALL));
                } else if let Some(first_id) = matched_ids.first() {
                    let _ = self
                        .store
                        .set_default_room_target(&thread_id, Some(first_id.as_str()));
                }
            }
            let locale = self.store.active_locale();
            let resume_prompt = crate::i18n::tr(
                locale,
                "Continue from where the task was interrupted",
                "继续从断点完成未结束的任务",
            )
            .to_owned();
            if let Some(plan) = self.store.prepare_room_message(&thread_id, &resume_prompt) {
                self.execute_room_dispatch_plan(plan, cx);
                return true;
            }
            cx.notify();
            return false;
        }
        match self
            .store
            .prepare_resume_interrupted_thread(&thread_id, full_access)
        {
            Ok(Some(job)) => {
                let mode_override = full_access.then_some(WorkMode::FullAccess);
                self.dispatch_turn_job_with_mode(job, mode_override, cx);
                cx.notify();
                true
            }
            Ok(None) => {
                cx.notify();
                false
            }
            Err(err) => {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(locale, "Could not resume interrupted task", "续跑中断任务失败"),
                    Some(err),
                );
                cx.notify();
                false
            }
        }
    }

    /// Automatically resumes non-archived threads marked `resume_pending` on startup when
    /// `config.auto_resume_interrupted_tasks` is enabled.
    pub fn auto_resume_interrupted_threads_on_startup(&mut self, cx: &mut Context<Self>) -> usize {
        let pending_tids: Vec<String> = self
            .store
            .threads
            .iter()
            .filter(|t| !t.archived && t.resume_pending && !t.status.is_active_work())
            .map(|t| t.id.clone())
            .collect();
        let mut resumed = 0usize;
        for tid in pending_tids {
            if self.resume_interrupted_thread(tid, false, cx) {
                resumed += 1;
            }
        }
        resumed
    }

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
        if let Some(handle) = self.store.local_sessions.get(&tid)
            && !handle.is_room
        {
            handle.cancel();
            self.store.queued_messages.entry(tid).or_default().insert(0, qm);
            cx.notify();
            return;
        }
        if self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| t.status.is_active_work())
        {
            self.store.stop_thread_quietly(&tid);
        }
        if qm.schedule_id.is_some() {
            let _ = self.dispatch_queued_scheduled_item(&tid, qm, cx);
            cx.notify();
            return;
        }
        let existing_chips = std::mem::take(&mut self.store.composer_chips);
        self.store.composer_chips = qm.chips;
        self.submit_prompt_and_stream(qm.text, cx);
        if !existing_chips.is_empty() {
            self.store.restore_queued_chips(existing_chips);
            cx.notify();
        }
    }

    /// Cancels a queued scheduled run from the composer queue tray and reports failure so the
    /// schedule does not stay stuck in `Queued` until `STALE_RUNNING_TIMEOUT_MS`.
    pub fn cancel_queued_scheduled_message(&mut self, msg_id: String, cx: &mut Context<Self>) {
        let Some(qm) = self.store.take_queued_message(&msg_id) else {
            return;
        };
        if let Some(sched_id) = qm.schedule_id {
            self.report_schedule_status_live(
                &sched_id,
                qm.schedule_run_id.as_deref(),
                qioqio_contract::ScheduleRunStatus::Failed,
                None,
                Some("Cancelled by user".to_owned()),
                cx,
            );
        }
        cx.notify();
    }

    /// Non-destructively injects a queued follow-up message as mid-turn steering into the
    /// active Native run without cancelling in-flight tools or subagents. Restores the item
    /// at its original queue position if steering cannot be delivered.
    pub fn steer_queued_message_now(&mut self, msg_id: String, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return false;
        };
        if self.store.compaction_in_flight.as_deref() == Some(tid.as_str()) {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(
                    locale,
                    "Waiting for context compaction to finish",
                    "请等待上下文压缩完成后再纠偏",
                ),
                None,
            );
            cx.notify();
            return false;
        }
        let Some((orig_idx, qm)) = self.store.queued_messages.get_mut(&tid).and_then(|list| {
            let pos = list.iter().position(|m| m.id == msg_id)?;
            if list[pos].schedule_id.is_some() {
                return None;
            }
            Some((pos, list.remove(pos)))
        }) else {
            return false;
        };
        if self
            .store
            .queued_messages
            .get(&tid)
            .is_some_and(Vec::is_empty)
        {
            self.store.queued_messages.remove(&tid);
        }
        let chip_header =
            crate::state::app_state::composer_and_handoff::format_context_chip_header(&qm.chips);
        let payload = format!("{chip_header}{}", qm.text);
        if self.steer_active_turn(payload, cx) {
            return true;
        }
        let list = self.store.queued_messages.entry(tid).or_default();
        let restore_idx = orig_idx.min(list.len());
        list.insert(restore_idx, qm);
        cx.notify();
        false
    }

    pub(in crate::state::app_state) fn dispatch_turn_job(
        &mut self,
        job: (String, String, String),
        cx: &mut Context<Self>,
    ) {
        self.dispatch_turn_job_with_mode(job, None, cx);
    }

    pub(in crate::state::app_state) fn dispatch_turn_job_with_mode(
        &mut self,
        job: (String, String, String),
        work_mode_override: Option<WorkMode>,
        cx: &mut Context<Self>,
    ) {
        let (thread_id, turn_id, prompt) = job;
        {
            // Priority 1: Attached live `qioqiod` HarnessSessionBridge IPC (only for active thread
            // when no explicit `work_mode_override` is required — scheduled runs carry per-task
            // `work_mode_override` that the follow-up IPC frame does not transport yet).
            if work_mode_override.is_none()
                && self.store.active_thread_id.as_deref() == Some(thread_id.as_str())
                && let Some(bridge) = self.store.active_harness_bridge.clone()
            {
                bridge.set_active_turn_id(turn_id.clone());
                if let Err(err) = bridge.send_follow_up(prompt, Vec::new()) {
                    let msg = err.to_string();
                    self.store.apply_live_turn_event(LiveTurnEvent::TurnError {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        message: msg.clone(),
                    });
                    self.finish_tracked_schedule_turn(&thread_id, &turn_id, Err(msg.clone()), cx);
                    self.store.push_toast(
                        ToastLevel::Error,
                        "Harness Follow-Up Failed",
                        Some(msg),
                    );
                    cx.notify();
                }
                return;
            }

            // Priority 2: Real local `qioqio-harness` subprocess OR Remote SSH `qioqio-remote-server`
            // Mux v2 execution (never silently fall back to mock or local scratch dir for remote projects).
            let use_mock_only = self.store.config.use_in_memory_db
                && std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_err();
            if !use_mock_only {
                let remote_ssh_pair = self.store.remote_ssh_target_for_thread(&thread_id);
                let harness_bin = if remote_ssh_pair.is_some() {
                    Some(PathBuf::new())
                } else {
                    self.store
                        .resolved_harness_bin_override
                        .clone()
                        .filter(|p| p.is_file())
                        .or_else(find_qioqio_harness_bin)
                };
                if let Some(harness_bin) = harness_bin {
                    let remote_ssh_target = remote_ssh_pair.map(|(host_spec, remote_wd)| {
                        self.build_remote_ssh_turn_target(host_spec, remote_wd, cx)
                    });
                    let is_remote_turn = remote_ssh_target.is_some();
                    let target_thread = self
                        .store
                        .threads
                        .iter()
                        .find(|t| t.id == thread_id)
                        .cloned();
                    let target_project = target_thread
                        .as_ref()
                        .and_then(|t| {
                            self.store
                                .projects
                                .iter()
                                .find(|p| p.id == t.project_id)
                                .cloned()
                        })
                        .or_else(|| self.store.active_project().cloned());
                    let workdir = if is_remote_turn {
                        PathBuf::new()
                    } else {
                        let wd = self
                            .store
                            .workdir_for_thread(&thread_id)
                            .unwrap_or_else(|| {
                                DesktopConfig::ensure_session_scratch_dir(&thread_id)
                                    .unwrap_or_else(|_| DesktopConfig::session_scratch_dir(&thread_id))
                            });
                        if !wd.exists() && wd == DesktopConfig::session_scratch_dir(&thread_id) {
                            let _ = std::fs::create_dir_all(&wd);
                        }
                        wd
                    };
                    let rt = self.store.runtime.clone();
                    let (raw_model_id, base_work_mode, active_effort, active_backend) =
                        target_thread
                            .as_ref()
                            .map(|t| {
                                (
                                    t.model_id.clone(),
                                    t.work_mode,
                                    t.reasoning_effort,
                                    t.agent_backend,
                                )
                            })
                            .unwrap_or_else(|| {
                                (
                                    self.store.config.default_model_id.clone(),
                                    self.store.config.default_work_mode,
                                    self.store.config.default_reasoning_effort,
                                    self.store.active_agent_backend,
                                )
                            });
                    let work_mode = work_mode_override.unwrap_or(base_work_mode);
                    // Resolve provider, model, and supported reasoning effort for Native (`QioQio`) vs ACP turns:
                    // - Native: prefer the ready Gateway provider matching the chosen model (or any
                    //   ready Keychain/local Gateway provider when on the untouched default), and only
                    //   forward `--effort` when `supported_reasoning_efforts` confirms support.
                    // - ACP: only forward `--model` when it belongs to the active ACP adapter's live
                    //   model list (or cross-agent gateway pool), omit `--provider`, and forward
                    //   `--effort` whenever the adapter advertises a `thought_level` / reasoning option.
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
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            message: msg.clone(),
                        });
                        self.finish_tracked_schedule_turn(&thread_id, &turn_id, Err(msg), cx);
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
                            let acp_opts = self
                                .store
                                .acp_config_options
                                .get(&active_backend)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            let eff = supported_reasoning_efforts(
                                active_backend,
                                route.model_id.as_deref().unwrap_or(&raw_model_id),
                                acp_opts,
                            )
                            .map(|sup| {
                                let chosen = if sup.levels.contains(&active_effort) {
                                    active_effort
                                } else {
                                    sup.default
                                };
                                chosen.as_cli_arg().to_owned()
                            });
                            (active_backend, None, route.model_id, eff, route.extra_env)
                        };
                    extra_env.extend(self.store.live_turn_env_overrides.iter().cloned());
                    if effective_backend != AgentBackend::Native
                        && let Some(cw_val) = self.store.thread_acp_context_window.get(&thread_id)
                        && !extra_env.iter().any(|(k, _)| k == "QIOQIO_ACP_CONTEXT_WINDOW")
                    {
                        extra_env.push(("QIOQIO_ACP_CONTEXT_WINDOW".to_owned(), cw_val.clone()));
                    }
                    if !extra_env.iter().any(|(k, _)| k == "QIOQIO_LANG") {
                        extra_env.push((
                            "QIOQIO_LANG".to_owned(),
                            self.store.active_locale().tag().to_owned(),
                        ));
                    }
                    if !extra_env
                        .iter()
                        .any(|(k, _)| k == "QIOQIO_SCENARIO_CAPABILITIES_JSON")
                        && let Some(json) = self.store.config.scenario_capabilities_env_json()
                    {
                        extra_env.push(("QIOQIO_SCENARIO_CAPABILITIES_JSON".to_owned(), json));
                    }
                    let session_dir = self.store.thread_session_dir(&thread_id);
                    if let Some(proj) = target_project.as_ref() {
                        extra_env.push((
                            "QIOQIO_SCHEDULE_PROJECT_ID".to_owned(),
                            proj.id.clone(),
                        ));
                    }
                    extra_env.push((
                        "QIOQIO_SCHEDULE_THREAD_ID".to_owned(),
                        thread_id.clone(),
                    ));
                    if !is_remote_turn {
                        extra_env.push((
                            "QIOQIO_SCHEDULE_SESSION_DIR".to_owned(),
                            session_dir.display().to_string(),
                        ));
                    }
                    extra_env.push((
                        "QIOQIO_SCHEDULE_WORK_MODE".to_owned(),
                        match work_mode {
                            WorkMode::Plan => "plan",
                            WorkMode::Act => "act",
                            WorkMode::Auto => "auto",
                            WorkMode::FullAccess => "full_access",
                        }
                        .to_owned(),
                    ));
                    if let Some(gw) = self.store.http_client.gateway_config() {
                        extra_env.push(("QIOQIO_GATEWAY_CONTROL_URL".to_owned(), gw.base_url.clone()));
                        extra_env.push(("QIOQIO_GATEWAY_BASE_URL".to_owned(), gw.base_url));
                        if let Some(tok) = gw.bearer_token {
                            extra_env.push(("QIOQIO_GATEWAY_TOKEN".to_owned(), tok));
                        }
                    }
                    extra_env.extend(self.store.collect_web_research_env_vars());
                    if !is_remote_turn {
                        let asset_proj_root = target_project
                            .as_ref()
                            .filter(|p| !p.is_remote())
                            .and_then(|p| crate::infra::git::resolve_existing_dir(&p.root_path));
                        let asset_proj_id = target_project.as_ref().map(|p| p.id.as_str());
                        extra_env.extend(self.store.collect_asset_space_env_vars(
                            asset_proj_root.as_deref(),
                            asset_proj_id,
                        ));
                    }
                    let executor = effective_backend.executor_flag().map(str::to_string);
                    if !is_remote_turn {
                        self.store
                            .maybe_insert_auto_checkpoint(&thread_id, &workdir, 2);
                    }
                    let client_msg_id = self
                        .store
                        .timelines
                        .get(&thread_id)
                        .and_then(|items| {
                            let turn_pos = items
                                .iter()
                                .rposition(|i| {
                                    matches!(i, TimelineItem::AssistantTurn { id, .. } if id == &turn_id)
                                })
                                .unwrap_or(items.len());
                            items[..turn_pos].iter().rev().find_map(|i| match i {
                                TimelineItem::UserMessage { id, .. } => Some(id.clone()),
                                _ => None,
                            })
                        });
                    let adaptive_plugins = self.store.config.adaptive_plugin_routing;
                    let scenario_id = self
                        .store
                        .threads
                        .iter()
                        .find(|t| t.id == thread_id)
                        .and_then(|t| t.scenario_id.clone());
                    let mut profile_overlays: Vec<PathBuf> = self
                        .store
                        .materialize_thread_module_overlay(&thread_id)
                        .into_iter()
                        .collect();
                    if let Some(research_overlay) =
                        self.store.materialize_thread_web_research_overlay(&thread_id)
                    {
                        profile_overlays.push(research_overlay);
                    }
                    let completed_tid = thread_id.clone();
                    let completed_turn_id = turn_id.clone();
                    let (handle, mut rx) = crate::state::live_turn::spawn_live_harness_turn_in_mode(
                        &rt,
                        LiveTurnRequest {
                            harness_bin,
                            workdir,
                            thread_id,
                            turn_id,
                            prompt,
                            client_msg_id,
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
                            remote_ssh: remote_ssh_target,
                        },
                        work_mode,
                    );
                    self.store.local_sessions.insert(completed_tid.clone(), handle);
                    let weak = cx.entity().downgrade();
                    cx.spawn(async move |_, cx| {
                        while let Some(ev) = rx.recv().await {
                            let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                            let is_cancelled = matches!(ev, LiveTurnEvent::TurnCancelled { .. });
                            let turn_error = match &ev {
                                LiveTurnEvent::TurnError { message, .. } => Some(message.clone()),
                                _ => None,
                            };
                            let schedule_updated =
                                matches!(ev, LiveTurnEvent::ScheduleUpdated { .. });
                            let bb_mutated = matches!(
                                &ev,
                                LiveTurnEvent::LocalOutput {
                                    output: qioqio_daemon::local_session::LocalSessionOutput::LocalBlackboardMutation { .. }
                                        | qioqio_daemon::local_session::LocalSessionOutput::LocalBlackboard { .. },
                                    ..
                                }
                            );
                            let live_view_updated =
                                matches!(ev, LiveTurnEvent::LiveViewUpdated { .. });
                            let preview_probe_text: Option<String> = match &ev {
                                LiveTurnEvent::ToolUpdate { entry, .. }
                                    if matches!(
                                        entry.status,
                                        ToolStatus::Running | ToolStatus::Success
                                    ) =>
                                {
                                    let combined = format!("{}\n{}", entry.target, entry.detail_output);
                                    crate::state::app_state::live_views::has_loopback_url_hint(&combined)
                                        .then_some(combined)
                                }
                                LiveTurnEvent::MarkdownChunk { chunk, .. }
                                    if crate::state::app_state::live_views::has_loopback_url_hint(chunk) =>
                                {
                                    Some(chunk.clone())
                                }
                                LiveTurnEvent::TurnComplete { final_text: Some(text), .. }
                                    if crate::state::app_state::live_views::has_loopback_url_hint(text) =>
                                {
                                    Some(text.clone())
                                }
                                LiveTurnEvent::LocalOutput {
                                    output: qioqio_daemon::local_session::LocalSessionOutput::LocalBackgroundJobs { jobs },
                                    ..
                                } => {
                                    let combined = jobs
                                        .iter()
                                        .map(|j| format!("{}\n{}", j.command, j.last_line))
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    crate::state::app_state::live_views::has_loopback_url_hint(&combined)
                                        .then_some(combined)
                                }
                                LiveTurnEvent::LocalOutput {
                                    output: qioqio_daemon::local_session::LocalSessionOutput::LocalBackgroundJobOutput { output, .. },
                                    ..
                                } if crate::state::app_state::live_views::has_loopback_url_hint(output) => {
                                    Some(output.clone())
                                }
                                _ => None,
                            };
                            let ok = weak.update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
                                if bb_mutated
                                    && this
                                        .store
                                        .remote_ssh_target_for_thread(&completed_tid)
                                        .is_some()
                                {
                                    this.sync_remote_thread_artifacts(completed_tid.clone(), cx);
                                }
                                if live_view_updated {
                                    this.probe_active_thread_live_views(true, cx);
                                }
                                if let Some(ref probe_text) = preview_probe_text {
                                    this.maybe_auto_open_loopback_web_preview(
                                        &completed_tid,
                                        probe_text,
                                        cx,
                                    );
                                } else if is_complete {
                                    let turn_md = this
                                        .store
                                        .timelines
                                        .get(&completed_tid)
                                        .and_then(|items| {
                                            items.iter().rev().find_map(|item| match item {
                                                TimelineItem::AssistantTurn { id, markdown, .. }
                                                    if *id == completed_turn_id =>
                                                {
                                                    Some(markdown.clone())
                                                }
                                                _ => None,
                                            })
                                        })
                                        .unwrap_or_default();
                                    this.maybe_auto_open_loopback_web_preview(
                                        &completed_tid,
                                        &turn_md,
                                        cx,
                                    );
                                }
                                if schedule_updated {
                                    this.refresh_schedules_from_daemon(cx);
                                }
                                let had_turn_error = turn_error.is_some();
                                if is_complete {
                                    this.finish_tracked_schedule_turn(
                                        &completed_tid,
                                        &completed_turn_id,
                                        Ok(()),
                                        cx,
                                    );
                                } else if is_cancelled {
                                    this.finish_tracked_schedule_turn(
                                        &completed_tid,
                                        &completed_turn_id,
                                        Err("Cancelled by user".to_owned()),
                                        cx,
                                    );
                                } else if let Some(err_msg) = turn_error {
                                    this.finish_tracked_schedule_turn(
                                        &completed_tid,
                                        &completed_turn_id,
                                        Err(err_msg),
                                        cx,
                                    );
                                }
                                if is_complete || is_cancelled || had_turn_error {
                                    if is_complete || is_cancelled {
                                        this.refresh_live_git_diff(cx);
                                        if this
                                            .store
                                            .remote_ssh_target_for_thread(&completed_tid)
                                            .is_some()
                                        {
                                            this.sync_remote_thread_artifacts(
                                                completed_tid.clone(),
                                                cx,
                                            );
                                            this.refresh_fact_cloud_live(cx);
                                        }
                                    }
                                    if this.drain_next_queued_for_thread(&completed_tid, cx) {
                                        return;
                                    }
                                    if is_complete {
                                        this.schedule_next_step_suggestion(&completed_tid, cx);
                                        this.schedule_auto_thread_title(&completed_tid, false, cx);
                                    }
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
                    let msg = "qioqio-harness binary not found next to QioQio.app or on PATH. Rebuild with ./gateway/packaging/build-app.sh or set QIOQIO_HARNESS_BIN.".to_owned();
                    self.store.apply_live_turn_event(LiveTurnEvent::TurnError {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        message: msg.clone(),
                    });
                    self.finish_tracked_schedule_turn(&thread_id, &turn_id, Err(msg), cx);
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
            let mock_turn_id = turn_id.clone();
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
                            this.finish_tracked_schedule_turn(
                                &mock_tid,
                                &mock_turn_id,
                                Ok(()),
                                cx,
                            );
                            if this.drain_next_queued_for_thread(&mock_tid, cx) {
                                return;
                            }
                            this.schedule_next_step_suggestion(&mock_tid, cx);
                            this.schedule_auto_thread_title(&mock_tid, false, cx);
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

    /// Drains the next queued message for `thread_id`:
    /// - Queued scheduled tasks run in background on their own thread without stealing focus;
    /// - Normal user follow-ups run when `thread_id` is the active thread.
    pub(in crate::state::app_state) fn drain_next_queued_for_thread(
        &mut self,
        thread_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        loop {
            let next_is_schedule = self
                .store
                .queued_messages
                .get(thread_id)
                .and_then(|q| q.first())
                .is_some_and(|m| m.schedule_id.is_some());
            if next_is_schedule {
                let Some(item) = self.store.pop_next_queued_item(thread_id) else {
                    return false;
                };
                if self.dispatch_queued_scheduled_item(thread_id, item, cx) {
                    return true;
                }
                // Stale/skipped scheduled run — keep draining subsequent queued items.
                continue;
            }
            break;
        }
        if self.store.active_thread_id.as_deref() == Some(thread_id)
            && let Some(next_prompt) = self.store.pop_next_queued_message(thread_id)
        {
            self.submit_prompt_and_stream(next_prompt, cx);
            return true;
        }
        let next_bg_plain = self
            .store
            .queued_messages
            .get(thread_id)
            .and_then(|q| q.first())
            .is_some_and(|m| m.schedule_id.is_none() && m.chips.is_empty());
        if next_bg_plain
            && let Some(item) = self.store.pop_next_queued_item(thread_id)
            && let Ok(Some(job)) = self.store.prepare_turn_for_thread(thread_id, &item.text)
        {
            self.dispatch_turn_job(job, cx);
            return true;
        }
        false
    }
}
