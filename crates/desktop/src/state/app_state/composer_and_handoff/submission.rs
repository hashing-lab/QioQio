//! Dispatching composer input and managing deferred follow-up messages.

use crate::i18n::tr;

use super::super::*;

pub(crate) fn format_context_chip_header(chips: &[ContextChip]) -> String {
    if chips.is_empty() {
        return String::new();
    }
    let refs: Vec<String> = chips
        .iter()
        .map(|c| match c.kind {
            ContextChipKind::Image => {
                let clean = c.label.trim_start_matches('@');
                if c.detail.is_empty() || c.detail == clean {
                    format!("Image {clean}")
                } else {
                    format!("Image {clean} ({})", c.detail)
                }
            }
            ContextChipKind::Skill => {
                let name = c.label.trim_start_matches('$');
                format!("@skill:{name}")
            }
            ContextChipKind::Asset => {
                let clean = c.label.trim_start_matches('@');
                if crate::domain::is_image_path(&c.detail) {
                    if c.detail.is_empty() || c.detail == clean {
                        format!("Image {clean}")
                    } else {
                        format!("Image {clean} ({})", c.detail)
                    }
                } else if c.detail.is_empty() || c.detail == clean {
                    format!("@asset:{clean}")
                } else {
                    format!("@asset:{clean} ({})", c.detail)
                }
            }
            ContextChipKind::WebPage => {
                let clean = c.label.trim();
                if c.detail.is_empty() || c.detail == clean {
                    format!("[Web: {clean}]")
                } else if clean.is_empty() {
                    format!("@web ({})", c.detail)
                } else {
                    format!("[Web: {clean} ({})]", c.detail)
                }
            }
            _ => {
                let clean = c.label.trim_start_matches('@');
                if c.detail.is_empty() || c.detail == clean || c.detail == "Workspace file" {
                    format!("@{clean}")
                } else {
                    format!("@{clean} ({})", c.detail)
                }
            }
        })
        .collect();
    format!("[Attached context: {}]\n\n", refs.join(", "))
}

impl DesktopStore {
    /// Submits composer text; returns `Some((thread_id, turn_id, prompt))` when a
    /// live stream should be started.
    pub fn submit_composer_text(&mut self, raw_text: &str) -> Option<(String, String, String)> {
        self.submit_composer_text_with_prompt_override(raw_text, None)
    }

    /// Submits composer text while optionally supplying an expanded prompt for the agent runtime
    /// (preserving `raw_text` as the clean user message in the timeline and queue).
    pub fn submit_composer_text_with_prompt_override(
        &mut self,
        raw_text: &str,
        agent_prompt_override: Option<&str>,
    ) -> Option<(String, String, String)> {
        if let Some(detail) = self.workspace_storage_error.clone() {
            self.push_toast(
                ToastLevel::Error,
                tr(self.active_locale(), "Workspace storage unavailable; message not sent", "工作区存储不可用，消息未发送"),
                Some(detail),
            );
            return None;
        }
        let mut text = raw_text.trim();
        if text.is_empty() && self.composer_chips.is_empty() {
            return None;
        }
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        // Handle slash commands directly; `/plan <prompt>`, `/act <prompt>`, and `/auto <prompt>`
        // switch mode and immediately submit the trailing prompt in the new mode.
        if let Some(cmd) = text.split_whitespace().next()
            && cmd.starts_with('/')
        {
            match cmd {
                "/plan" | "/act" | "/auto" => {
                    let mode = match cmd {
                        "/plan" => WorkMode::Plan,
                        "/act" => WorkMode::Act,
                        _ => WorkMode::Auto,
                    };
                    self.set_active_work_mode(mode);
                    let rest = text.strip_prefix(cmd).unwrap_or("").trim();
                    if rest.is_empty() && self.composer_chips.is_empty() {
                        return None;
                    }
                    text = rest;
                }
                "/diff" => {
                    self.toggle_right_dock(RightDockTab::Diff);
                    return None;
                }
                "/tree" => {
                    self.toggle_right_dock(RightDockTab::SessionTree);
                    return None;
                }
                "/bb" | "/blackboard" => {
                    self.toggle_right_dock(RightDockTab::Blackboard);
                    return None;
                }
                "/facts" | "/fact-cloud" | "/fc" => {
                    self.toggle_right_dock(RightDockTab::FactCloud);
                    return None;
                }
                "/terminal" | "/term" => {
                    self.terminal_open = !self.terminal_open;
                    return None;
                }
                "/checkpoint" => {
                    self.inject_checkpoint_and_diff();
                    return None;
                }
                "/compact" => {
                    self.push_toast(
                        ToastLevel::Warning,
                        tr(
                            self.active_locale(),
                            "Context compaction requires an active runtime session.",
                            "上下文压缩需要由权威运行时会话执行，当前会话暂不可用。",
                        ),
                        None,
                    );
                    return None;
                }
                "/clear" => {
                    if let Some(tid) = self.active_thread_id.clone() {
                        if self.compaction_in_flight.as_deref() == Some(tid.as_str()) {
                            return None;
                        }
                        let is_room = self.is_room_thread(&tid);
                        if self.is_local_session_busy(&tid)
                            || self.threads.iter().find(|t| t.id == tid).is_some_and(|t| {
                                t.status.is_active_work()
                                    || matches!(
                                        t.status,
                                        SessionStatus::PendingApproval
                                            | SessionStatus::WaitingUserInput
                                    )
                            })
                        {
                            self.stop_thread_quietly(&tid);
                        }
                        if is_room {
                            self.teardown_room_thread_runtime(&tid);
                            let session_dir = self.thread_session_dir(&tid);
                            let _ = std::fs::remove_file(session_dir.join("room_feed.jsonl"));
                            let _ = std::fs::remove_dir_all(session_dir.join("members"));
                            let _ = self.db.delete_room_private_turns_for_thread(&tid);
                        } else {
                            // D4: preserve append-only events.jsonl tree history while branching
                            // fresh with empty LLM context on local Native threads.
                            let session_dir = self.thread_session_dir(&tid);
                            if session_dir.join("events.jsonl").is_file() {
                                let _ = crate::state::rollback_thread_session_head(
                                    &self.runtime,
                                    &session_dir,
                                    None,
                                );
                            }
                        }
                        self.timelines.insert(tid.clone(), Vec::new());
                        self.local_approvals.retain(|_, (t, _)| t != &tid);
                        self.local_session_status.remove(&tid);
                        self.thread_context_breakdown.remove(&tid);
                        self.invalidate_composer_suggestion(&tid);
                        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
                            t.status = SessionStatus::Idle;
                            t.synced_event_head_id = None;
                            t.pending_compaction_request_id = None;
                            t.resume_pending = false;
                            t.context_used_tokens = 0;
                            t.last_input_tokens = None;
                            t.last_turn_input_tokens = None;
                            t.active_context_tokens_est = None;
                            if let Some(cfg) = t.room_config.as_mut() {
                                cfg.task_worktrees.clear();
                            }
                            t.updated_at = local_hhmm_now();
                            t.last_activity_ms = Utc::now().timestamp_millis();
                            let _ = self.db.commit_thread_and_timeline(t, &[]);
                        } else {
                            let _ = self.db.replace_thread_timeline(&tid, &[]);
                        }
                        self.refresh_db_stats();
                    }
                    return None;
                }
                _ => {}
            }
        }

        if !text.is_empty() && self.prompt_history.last().map(String::as_str) != Some(text) {
            self.prompt_history.push(text.to_string());
            if self.prompt_history.len() > 50 {
                self.prompt_history.remove(0);
            }
        }

        let thread_id = match self.active_thread_id.clone() {
            Some(id) => id,
            None => {
                let fallback_title: String = if !text.is_empty() {
                    text.chars().take(48).collect()
                } else {
                    self.composer_chips
                        .first()
                        .map(|c| c.label.chars().take(48).collect())
                        .unwrap_or_else(|| "Attachments".to_string())
                };
                // Sending the no-session draft deliberately transfers its chips into the new
                // session; ordinary navigation never transfers attachments between drafts.
                let chips = std::mem::take(&mut self.composer_chips);
                let thread_id = self.create_thread(None, Some(fallback_title));
                self.restore_queued_chips(chips);
                thread_id
            }
        };

        // Multi-agent rooms never queue behind a busy sibling; direct store calls route via Room.
        if self.is_room_thread(&thread_id) {
            let effective_body = agent_prompt_override.unwrap_or(text);
            let _ = self.prepare_room_message(&thread_id, effective_body);
            return None;
        }

        // If already streaming, compacting, OR rewinding, queue the follow-up message so a new
        // turn cannot race with an in-flight context mutation on the same session log.
        let compacting_this_thread =
            self.compaction_in_flight.as_deref() == Some(thread_id.as_str());
        let rewinding_this_thread = self.rewind_in_flight.contains(&thread_id);
        if self.active_thread().is_some_and(|t| t.status.is_active_work())
            || self.is_local_session_busy(&thread_id)
            || compacting_this_thread
            || rewinding_this_thread
        {
            let queued_chips = std::mem::take(&mut self.composer_chips);
            self.queued_messages
                .entry(thread_id)
                .or_default()
                .push(QueuedMessage {
                    id: Uuid::new_v4().to_string(),
                    text: text.to_string(),
                    created_at: local_hhmm_now(),
                    chips: queued_chips,
                    schedule_id: None,
                    schedule_run_id: None,
                    work_mode_override: None,
                });
            return None;
        }

        let chips = std::mem::take(&mut self.composer_chips);
        let context_header = format_context_chip_header(&chips);
        let effective_body = agent_prompt_override.unwrap_or(text);
        let prompt_for_agent = format!("{context_header}{effective_body}");
        let model_id = self.effective_turn_model_id(&thread_id, self.active_agent_backend);
        let backend = self.active_agent_backend;
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let retry_chips = chips.clone();
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        let previous_len = timeline.len();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_string(),
            chips,
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            target_member_handles: Vec::new(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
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
        let mut dirty_indices = auto_collapse_aged_thinking(
            timeline,
            &self.user_toggled_thinking,
            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        dirty_indices.extend(previous_len..timeline.len());
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        self.last_streaming_persist_at.remove(&thread_id);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            let previous_thread = t.clone();
            if Self::is_default_draft_title(&t.title)
                && t.title_source == ThreadTitleSource::Provisional
                && !text.is_empty()
            {
                let provisional = derive_provisional_thread_title(text);
                if !provisional.is_empty() {
                    t.title = provisional;
                }
            }
            t.status = SessionStatus::Streaming;
            t.resume_pending = false;
            t.agent_backend = backend;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) =
                self.db
                    .commit_thread_and_sync_timeline_dirty(t, timeline, &dirty_indices)
            {
                *t = previous_thread;
                timeline.truncate(previous_len);
                self.active_turn_timings.remove(&turn_id);
                self.composer_chips = retry_chips;
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Message not sent: could not save the turn",
                        "消息未发送：无法保存当前轮次",
                    ),
                    Some(err.to_string()),
                );
                return None;
            }
        } else {
            timeline.truncate(previous_len);
            self.active_turn_timings.remove(&turn_id);
            self.composer_chips = retry_chips;
            return None;
        }

        self.thread_backends.insert(thread_id.clone(), backend);
        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, prompt_for_agent))
    }

    /// Retries or continues from a recoverable `ErrorBanner` WITHOUT appending a duplicate
    /// `TimelineItem::UserMessage` bubble. When the failed turn already executed partial work
    /// in a persisted session (`events.jsonl`), dispatches a direct continuation instruction so
    /// the agent picks up where it stopped instead of restarting from scratch.
    pub fn prepare_retry_failed_turn(
        &mut self,
        banner_id: &str,
    ) -> Result<(String, String, String), &'static str> {
        if let Some(detail) = self.workspace_storage_error.clone() {
            self.push_toast(
                ToastLevel::Error,
                tr(
                    self.active_locale(),
                    "Workspace storage unavailable; message not sent",
                    "工作区存储不可用，消息未发送",
                ),
                Some(detail),
            );
            return Err("storage");
        }
        let Some(thread_id) = self.active_thread_id.clone() else {
            return Err("no_prompt");
        };
        if self.is_room_thread(&thread_id) {
            return Err("room");
        }
        let compacting_this_thread =
            self.compaction_in_flight.as_deref() == Some(thread_id.as_str());
        if self.active_thread().is_some_and(|t| t.status.is_active_work())
            || self.is_local_session_busy(&thread_id)
            || compacting_this_thread
        {
            self.push_toast(
                ToastLevel::Info,
                tr(
                    self.active_locale(),
                    "A turn is already in progress",
                    "当前轮次正在执行中，请稍候再重试",
                ),
                None,
            );
            return Err("busy");
        }

        let (last_prompt, last_chips, had_partial_progress, banner_idx) = {
            let items = self
                .timelines
                .get(&thread_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let b_idx = items.iter().rposition(|item| {
                matches!(item, TimelineItem::ErrorBanner { id, .. } if id == banner_id)
            });
            let search_end = b_idx.unwrap_or(items.len());
            let mut found_user: Option<(usize, String, Vec<ContextChip>)> = None;
            for (idx, item) in items[..search_end].iter().enumerate().rev() {
                if let TimelineItem::UserMessage { text, chips, .. } = item
                    && !text.trim().is_empty()
                {
                    found_user = Some((idx, text.clone(), chips.clone()));
                    break;
                }
            }
            let Some((user_idx, prompt, chips)) = found_user else {
                return Err("no_prompt");
            };
            let partial = items[user_idx + 1..search_end].iter().any(|item| match item {
                TimelineItem::AssistantTurn {
                    thinking,
                    work_log,
                    markdown,
                    ..
                } => {
                    !work_log.is_empty()
                        || !markdown.trim().is_empty()
                        || thinking
                            .as_ref()
                            .is_some_and(|tb| !tb.text.trim().is_empty())
                }
                _ => false,
            });
            (prompt, chips, partial, b_idx)
        };

        let context_header = format_context_chip_header(&last_chips);
        let has_runtime_session = self
            .thread_session_dir(&thread_id)
            .join("events.jsonl")
            .is_file();
        let prompt_for_agent = if had_partial_progress && has_runtime_session {
            format!(
                "Continue directly from where the previous turn stopped without repeating already-completed work.\nOriginal request: {context_header}{last_prompt}"
            )
        } else {
            format!("{context_header}{last_prompt}")
        };

        let backend = self.active_agent_backend;
        let model_id = self.effective_turn_model_id(&thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        let previous_len = timeline.len();
        let prev_dismissed = banner_idx.and_then(|idx| {
            if let Some(TimelineItem::ErrorBanner { dismissed, .. }) = timeline.get_mut(idx) {
                let old = *dismissed;
                *dismissed = true;
                Some((idx, old))
            } else {
                None
            }
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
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
        let mut dirty_indices = auto_collapse_aged_thinking(
            timeline,
            &self.user_toggled_thinking,
            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        dirty_indices.extend(previous_len..timeline.len());
        if let Some((idx, _)) = prev_dismissed {
            dirty_indices.push(idx);
        }
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        self.last_streaming_persist_at.remove(&thread_id);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            let previous_thread = t.clone();
            t.status = SessionStatus::Streaming;
            t.resume_pending = false;
            t.agent_backend = backend;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) =
                self.db
                    .commit_thread_and_sync_timeline_dirty(t, timeline, &dirty_indices)
            {
                *t = previous_thread;
                timeline.truncate(previous_len);
                if let Some((idx, old)) = prev_dismissed
                    && let Some(TimelineItem::ErrorBanner { dismissed, .. }) =
                        timeline.get_mut(idx)
                {
                    *dismissed = old;
                }
                self.active_turn_timings.remove(&turn_id);
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Retry failed: could not save the turn",
                        "重试失败：无法保存当前轮次",
                    ),
                    Some(err.to_string()),
                );
                return Err("storage");
            }
        } else {
            timeline.truncate(previous_len);
            if let Some((idx, old)) = prev_dismissed
                && let Some(TimelineItem::ErrorBanner { dismissed, .. }) = timeline.get_mut(idx)
            {
                *dismissed = old;
            }
            self.active_turn_timings.remove(&turn_id);
            return Err("no_prompt");
        }

        self.thread_backends.insert(thread_id.clone(), backend);
        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Ok((thread_id, turn_id, prompt_for_agent))
    }

    /// Prepares a scheduled prompt turn inside `thread_id` WITHOUT changing `active_thread_id`
    /// or mutating the thread's persisted `work_mode` (prevents focus hijacking on background triggers).
    pub fn prepare_scheduled_turn_for_thread(
        &mut self,
        thread_id: &str,
        prompt_text: &str,
    ) -> Option<(String, String, String)> {
        if self.workspace_storage_error.is_some() {
            return None;
        }
        let text = prompt_text.trim();
        if text.is_empty() || !self.threads.iter().any(|t| t.id == thread_id) {
            return None;
        }
        let backend = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.agent_backend)
            .unwrap_or(self.active_agent_backend);
        let model_id = self.effective_turn_model_id(thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        let previous_len = timeline.len();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_owned(),
            chips: Vec::new(),
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            target_member_handles: Vec::new(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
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
        let mut dirty_indices = auto_collapse_aged_thinking(
            timeline,
            &self.user_toggled_thinking,
            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        dirty_indices.extend(previous_len..timeline.len());
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        self.last_streaming_persist_at.remove(thread_id);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            let previous_thread = t.clone();
            if Self::is_default_draft_title(&t.title)
                && t.title_source == ThreadTitleSource::Provisional
                && !text.is_empty()
            {
                let provisional = derive_provisional_thread_title(text);
                if !provisional.is_empty() {
                    t.title = provisional;
                }
            }
            t.status = SessionStatus::Streaming;
            t.resume_pending = false;
            if self.active_thread_id.as_deref() != Some(thread_id) {
                t.unread = true;
            }
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) =
                self.db
                    .commit_thread_and_sync_timeline_dirty(t, timeline, &dirty_indices)
            {
                *t = previous_thread;
                timeline.truncate(previous_len);
                self.active_turn_timings.remove(&turn_id);
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Scheduled turn not sent: could not save the turn",
                        "定时任务轮次未发送：无法保存当前轮次",
                    ),
                    Some(err.to_string()),
                );
                return None;
            }
        }

        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.pending_scroll_to_bottom = true;
            self.timeline_scrolled_up = false;
        }
        self.sim_generation += 1;
        Some((thread_id.to_owned(), turn_id, text.to_owned()))
    }

    /// Prepares or queues a prompt turn for `thread_id` without switching `active_thread_id`,
    /// `primary_mode`, or mutating Desktop's local `composer_chips`.
    ///
    /// Returns:
    /// - `Ok(Some((thread_id, turn_id, prompt)))` when a live turn should be dispatched now;
    /// - `Ok(None)` when the thread is busy or compacting and the prompt was safely queued;
    /// - `Err(reason)` on validation or persistence failure.
    pub fn prepare_turn_for_thread(
        &mut self,
        thread_id: &str,
        raw_text: &str,
    ) -> Result<Option<(String, String, String)>, String> {
        self.prepare_turn_for_thread_with_chips(thread_id, raw_text, Vec::new())
    }

    /// Prepares or queues a prompt turn with explicit attachment `chips` for `thread_id` without
    /// modifying Desktop's focused thread, mode, or local composer chips.
    pub fn prepare_turn_for_thread_with_chips(
        &mut self,
        thread_id: &str,
        raw_text: &str,
        chips: Vec<ContextChip>,
    ) -> Result<Option<(String, String, String)>, String> {
        if let Some(detail) = self.workspace_storage_error.clone() {
            return Err(format!("workspace storage unavailable: {detail}"));
        }
        let text = raw_text.trim();
        if text.is_empty() && chips.is_empty() {
            return Err("prompt must not be empty".to_owned());
        }
        let Some(target_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("thread '{thread_id}' not found"));
        };

        let compacting_this_thread =
            self.compaction_in_flight.as_deref() == Some(thread_id);
        let rewinding_this_thread = self.rewind_in_flight.contains(thread_id);
        if self.threads[target_idx].status.is_active_work()
            || self.is_local_session_busy(thread_id)
            || compacting_this_thread
            || rewinding_this_thread
        {
            self.queued_messages
                .entry(thread_id.to_owned())
                .or_default()
                .push(QueuedMessage {
                    id: Uuid::new_v4().to_string(),
                    text: text.to_owned(),
                    created_at: local_hhmm_now(),
                    chips,
                    schedule_id: None,
                    schedule_run_id: None,
                    work_mode_override: None,
                });
            return Ok(None);
        }

        let context_header = format_context_chip_header(&chips);
        let prompt_for_agent = format!("{context_header}{text}");

        let backend = self.thread_agent_backend(thread_id);
        let model_id = self.effective_turn_model_id(thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        let previous_len = timeline.len();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_owned(),
            chips,
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            target_member_handles: Vec::new(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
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
        let mut dirty_indices = auto_collapse_aged_thinking(
            timeline,
            &self.user_toggled_thinking,
            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        dirty_indices.extend(previous_len..timeline.len());
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());

        let is_active = self.active_thread_id.as_deref() == Some(thread_id);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            let previous_thread = t.clone();
            if Self::is_default_draft_title(&t.title)
                && t.title_source == ThreadTitleSource::Provisional
                && !text.is_empty()
            {
                let provisional = derive_provisional_thread_title(text);
                if !provisional.is_empty() {
                    t.title = provisional;
                }
            }
            t.status = SessionStatus::Streaming;
            t.resume_pending = false;
            t.agent_backend = backend;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if !is_active {
                t.unread = true;
            }
            if let Err(err) =
                self.db
                    .commit_thread_and_sync_timeline_dirty(t, timeline, &dirty_indices)
            {
                *t = previous_thread;
                timeline.truncate(previous_len);
                self.active_turn_timings.remove(&turn_id);
                return Err(format!("could not save turn: {err}"));
            }
        }

        self.thread_backends.insert(thread_id.to_owned(), backend);
        self.last_streaming_persist_at.remove(thread_id);
        if is_active {
            self.pending_scroll_to_bottom = true;
            self.timeline_scrolled_up = false;
        }
        self.sim_generation += 1;
        Ok(Some((thread_id.to_owned(), turn_id, prompt_for_agent)))
    }

    /// Dismisses the post-restart resume banner for `thread_id` and persists the cleared flag.
    pub fn dismiss_interrupted_resume(&mut self, thread_id: &str) {
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id)
            && t.resume_pending
        {
            t.resume_pending = false;
            let clone = t.clone();
            let _ = self.db.upsert_thread(&clone);
        }
    }

    /// Prepares a continuation turn for an interrupted thread without changing active navigation,
    /// clearing `resume_pending` and optionally upgrading the thread to `WorkMode::FullAccess`.
    ///
    /// - If the latest user prompt was interrupted **before** any assistant text/thinking/tools
    ///   landed, attaches a streaming `AssistantTurn` directly under that prompt and re-dispatches
    ///   the user's original question without injecting a duplicate `"Resume..."` bubble.
    /// - If partial assistant progress already exists from before the restart, preserves it intact
    ///   and appends a prefix-matched continuation turn so `events.jsonl` recovery stays 1:1.
    pub fn prepare_resume_interrupted_thread(
        &mut self,
        thread_id: &str,
        full_access: bool,
    ) -> Result<Option<(String, String, String)>, String> {
        if let Some(detail) = self.workspace_storage_error.clone() {
            return Err(format!("workspace storage unavailable: {detail}"));
        }
        let Some(target_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("thread '{thread_id}' not found"));
        };
        if full_access {
            self.set_thread_work_mode_only(thread_id, WorkMode::FullAccess);
        }
        let compacting_this_thread = self.compaction_in_flight.as_deref() == Some(thread_id);
        if self.threads[target_idx].status.is_active_work()
            || self.is_local_session_busy(thread_id)
            || compacting_this_thread
        {
            self.dismiss_interrupted_resume(thread_id);
            return Ok(None);
        }

        let unanswered_last_user: Option<(String, Vec<ContextChip>)> = self
            .timelines
            .get(thread_id)
            .and_then(|items| {
                let last_u_idx = items.iter().rposition(|item| {
                    matches!(item, TimelineItem::UserMessage { text, .. } if !text.trim().is_empty())
                })?;
                let has_partial_assistant = items[last_u_idx + 1..].iter().any(|item| match item {
                    TimelineItem::AssistantTurn {
                        thinking,
                        work_log,
                        markdown,
                        ..
                    } => {
                        !markdown.trim().is_empty()
                            || !work_log.is_empty()
                            || thinking
                                .as_ref()
                                .is_some_and(|tb| !tb.text.trim().is_empty())
                    }
                    _ => false,
                });
                if has_partial_assistant {
                    return None;
                }
                match &items[last_u_idx] {
                    TimelineItem::UserMessage { text, chips, .. } => {
                        Some((text.clone(), chips.clone()))
                    }
                    _ => None,
                }
            });

        if let Some((last_user_text, last_chips)) = unanswered_last_user {
            let context_header = format_context_chip_header(&last_chips);
            let prompt_for_agent = format!("{context_header}{last_user_text}");
            let backend = self.thread_agent_backend(thread_id);
            let model_id = self.effective_turn_model_id(thread_id, backend);
            let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
            let is_active = self.active_thread_id.as_deref() == Some(thread_id);
            let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
            let previous_len = timeline.len();
            timeline.push(TimelineItem::AssistantTurn {
                id: turn_id.clone(),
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
            let mut dirty_indices = auto_collapse_aged_thinking(
                timeline,
                &self.user_toggled_thinking,
                THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
            );
            dirty_indices.extend(previous_len..timeline.len());
            self.active_turn_timings
                .insert(turn_id.clone(), ActiveTurnTiming::start_now());
            self.last_streaming_persist_at.remove(thread_id);
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                let previous_thread = t.clone();
                t.status = SessionStatus::Streaming;
                t.resume_pending = false;
                t.agent_backend = backend;
                t.updated_at = "now".to_string();
                t.last_activity_ms = Utc::now().timestamp_millis();
                if let Err(err) =
                    self.db
                        .commit_thread_and_sync_timeline_dirty(t, timeline, &dirty_indices)
                {
                    *t = previous_thread;
                    timeline.truncate(previous_len);
                    self.active_turn_timings.remove(&turn_id);
                    return Err(format!("could not save resumed turn: {err}"));
                }
            }
            self.thread_backends.insert(thread_id.to_owned(), backend);
            if is_active {
                self.pending_scroll_to_bottom = true;
                self.timeline_scrolled_up = false;
            }
            self.sim_generation += 1;
            return Ok(Some((thread_id.to_owned(), turn_id, prompt_for_agent)));
        }

        let locale = self.active_locale();
        let display_text = tr(
            locale,
            "Continue from where the task was interrupted",
            "继续从断点完成未结束的任务",
        );
        let agent_prompt = match locale {
            crate::i18n::Locale::EnUs => format!(
                "{display_text}: review the latest session history and workspace state, do not repeat already-completed steps, and continue executing the remaining work to completion."
            ),
            crate::i18n::Locale::ZhCn => format!(
                "{display_text}：请先回顾最近已完成的会话记录与当前工作区状态，不要重复已完成步骤，从断点处继续完成剩余任务直到正常结束。"
            ),
        };
        self.dismiss_interrupted_resume(thread_id);
        let prepared = self.prepare_turn_for_thread(thread_id, display_text)?;
        Ok(prepared.map(|(tid, turn_id, _)| (tid, turn_id, agent_prompt)))
    }

    /// Removes `msg_id` from the active thread's queue and returns it so the caller can restore
    /// its text & attachments back into the composer or dispatch it immediately.
    pub fn take_queued_message(&mut self, msg_id: &str) -> Option<QueuedMessage> {
        let tid = self.active_thread_id.clone()?;
        let list = self.queued_messages.get_mut(&tid)?;
        let pos = list.iter().position(|m| m.id == msg_id)?;
        let item = list.remove(pos);
        if list.is_empty() {
            self.queued_messages.remove(&tid);
        }
        Some(item)
    }

    /// Restores queued attachment chips back into `composer_chips` without creating duplicates.
    pub fn restore_queued_chips(&mut self, chips: Vec<ContextChip>) {
        for chip in chips {
            let exists = self
                .composer_chips
                .iter()
                .any(|c| c.kind == chip.kind && c.label == chip.label && c.detail == chip.detail);
            if !exists {
                self.composer_chips.push(chip);
            }
        }
    }

    pub fn remove_queued_message(&mut self, msg_id: &str) {
        let _ = self.take_queued_message(msg_id);
    }

    /// Pops the next queued follow-up item for `thread_id` once both compaction and active turn
    /// work are idle.
    pub fn pop_next_queued_item(&mut self, thread_id: &str) -> Option<QueuedMessage> {
        if self.compaction_in_flight.as_deref() == Some(thread_id) {
            return None;
        }
        if self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| t.status.is_active_work())
        {
            return None;
        }
        let list = self.queued_messages.get_mut(thread_id)?;
        if list.is_empty() {
            return None;
        }
        let next = list.remove(0);
        if list.is_empty() {
            self.queued_messages.remove(thread_id);
        }
        Some(next)
    }

    /// Pops the next queued follow-up message for `thread_id` once both compaction and active turn
    /// work are idle, restoring any captured attachment chips into `composer_chips` for dispatch.
    pub fn pop_next_queued_message(&mut self, thread_id: &str) -> Option<String> {
        let next = self.pop_next_queued_item(thread_id)?;
        self.restore_queued_chips(next.chips);
        Some(next.text)
    }
}
