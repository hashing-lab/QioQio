//! Apply daemon events and atomically reconcile the initial replay.

use crate::i18n::tr;

use super::super::*;

/// Resolves the target `AssistantTurn` index in `items` for a daemon delta:
/// prefers exact `id == turn_id`, falling back to the latest streaming `AssistantTurn`
/// so multi-turn follow-ups or reconnects never drop streaming deltas on a mismatched ID.
fn resolve_daemon_assistant_turn_idx(items: &[TimelineItem], turn_id: &str) -> Option<usize> {
    items
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, item)| match item {
            TimelineItem::AssistantTurn { id, .. } if id == turn_id => Some(idx),
            _ => None,
        })
        .or_else(|| {
            items.iter().enumerate().rev().find_map(|(idx, item)| match item {
                TimelineItem::AssistantTurn {
                    is_streaming: true, ..
                } => Some(idx),
                _ => None,
            })
        })
}

impl DesktopStore {
    fn merge_deferred_daemon_status(
        target: &mut DeferredDaemonStatus,
        update: &DeferredDaemonStatus,
    ) {
        if update.active_context_tokens_est.is_some() {
            target.active_context_tokens_est = update.active_context_tokens_est;
        }
        if update.last_input_tokens.is_some() {
            target.last_input_tokens = update.last_input_tokens;
        }
        if update.last_turn_input_tokens.is_some() {
            target.last_turn_input_tokens = update.last_turn_input_tokens;
        }
        if update.context_limit_tokens.is_some() {
            target.context_limit_tokens = update.context_limit_tokens;
        }
    }

    fn record_unpersisted_compaction_cards(
        &mut self,
        thread_id: &str,
        cards: impl IntoIterator<Item = TimelineItem>,
    ) {
        let entry = self
            .unpersisted_compaction_projections
            .entry(thread_id.to_owned())
            .or_default();
        for card in cards {
            Self::upsert_compaction_card_in_slice(entry, card);
        }
    }

    /// Commits a staged initial daemon attach sync (`Welcome` status + catch-up historical
    /// `CompactionCheckpoint` cards) in one atomic SQLite transaction so a cold-started client
    /// can never persist `Welcome` usage metrics without its paired compaction projection cards.
    fn commit_initial_daemon_sync(&mut self, thread_id: &str) {
        let Some(sync) = self.pending_initial_daemon_sync.remove(thread_id) else {
            return;
        };

        let mut combined_cards: Vec<TimelineItem> = self
            .unpersisted_compaction_projections
            .get(thread_id)
            .cloned()
            .unwrap_or_default();
        for card in sync.staged_compactions {
            Self::upsert_compaction_card_in_slice(&mut combined_cards, card);
        }

        if combined_cards.is_empty() {
            self.apply_daemon_status_update(thread_id, sync.status);
            if !self.config.use_in_memory_db {
                self.reconcile_thread_projection_from_runtime(thread_id);
            }
            return;
        }

        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return;
        };
        let mut next_thread = prev_thread;
        if let Some(est) = sync.status.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
        }
        if let Some(lin) = sync.status.last_input_tokens {
            next_thread.last_input_tokens = Some(lin);
        }
        if let Some(ltin) = sync.status.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(ltin);
        }
        if let Some(lim) = sync.status.context_limit_tokens {
            next_thread.context_limit_tokens = lim;
        }
        if let Some(ref pending_req) = next_thread.pending_compaction_request_id
            && sync.matched_request_ids.iter().any(|r| r == pending_req)
        {
            next_thread.pending_compaction_request_id = None;
        }

        let mut next_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();
        for card in &combined_cards {
            Self::upsert_compaction_card_in_slice(&mut next_timeline, card.clone());
        }

        match self
            .db
            .commit_thread_and_timeline(&next_thread, &next_timeline)
        {
            Ok(()) => {
                self.unpersisted_compaction_projections.remove(thread_id);
                self.timelines.insert(thread_id.to_owned(), next_timeline);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    *t = next_thread;
                }
                self.refresh_db_stats();
                if !self.config.use_in_memory_db {
                    self.reconcile_thread_projection_from_runtime(thread_id);
                }
            }
            Err(err) => {
                let locale = self.active_locale();
                self.record_unpersisted_compaction_cards(thread_id, combined_cards);
                tracing::warn!(
                    thread_id,
                    error = %err,
                    "initial daemon sync failed atomic SQLite commit; retaining unpersisted compaction projections"
                );
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Failed saving synced daemon compaction view to Desktop DB; will resync once storage recovers",
                        "同步 Daemon 压缩视图至桌面数据库失败；存储恢复后将自动重新同步",
                    ),
                    Some(err.to_string()),
                );
            }
        }
    }

    /// Persists a daemon status update (`Welcome` or `StatusUpdate`) for `thread_id`.
    ///
    /// If one or more paired `ContextCompaction` cards previously failed SQLite persistence for
    /// `thread_id`, this attempts an atomic `commit_thread_and_timeline` containing BOTH all
    /// pending cards and the new usage snapshot — never allowing a standalone `StatusUpdate` to
    /// overwrite `threads` usage in SQLite without its paired compaction cards.
    fn apply_daemon_status_update(&mut self, thread_id: &str, update: DeferredDaemonStatus) {
        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return;
        };
        let mut next_thread = prev_thread;
        if let Some(est) = update.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
        }
        if let Some(lin) = update.last_input_tokens {
            next_thread.last_input_tokens = Some(lin);
        }
        if let Some(ltin) = update.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(ltin);
        }
        if let Some(lim) = update.context_limit_tokens {
            next_thread.context_limit_tokens = lim;
        }

        if let Some(pending_cards) = self
            .unpersisted_compaction_projections
            .get(thread_id)
            .filter(|cards| !cards.is_empty())
            .cloned()
        {
            let mut next_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();
            for card in pending_cards {
                Self::upsert_compaction_card_in_slice(&mut next_timeline, card);
            }
            next_thread.pending_compaction_request_id = None;
            match self
                .db
                .commit_thread_and_timeline(&next_thread, &next_timeline)
            {
                Ok(()) => {
                    self.unpersisted_compaction_projections.remove(thread_id);
                    self.timelines.insert(thread_id.to_owned(), next_timeline);
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                        *t = next_thread;
                    }
                    self.refresh_db_stats();
                }
                Err(err) => {
                    tracing::warn!(
                        thread_id,
                        error = %err,
                        "holding daemon status update because paired compaction projection failed SQLite commit"
                    );
                }
            }
            return;
        }

        if let Err(err) = self.db.upsert_thread(&next_thread) {
            tracing::warn!(
                thread_id,
                error = %err,
                "failed persisting daemon status update to SQLite"
            );
            return;
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            *t = next_thread;
        }
    }

    /// Applies a live [`HarnessUiDelta`] received from a real `qioqio-daemon` / `qioqiod` session.
    pub fn apply_harness_delta(&mut self, delta: HarnessUiDelta) {
        match delta {
            HarnessUiDelta::Connected {
                session_id,
                head_seq,
                awaiting_catchup,
                compaction_capability: _,
                active_context_tokens_est,
                last_input_tokens,
                last_turn_input_tokens,
                context_limit_tokens,
            } => {
                if let Some(tid) = self.active_thread_id.clone() {
                    let welcome_status = DeferredDaemonStatus {
                        active_context_tokens_est,
                        last_input_tokens,
                        last_turn_input_tokens,
                        context_limit_tokens,
                    };
                    if awaiting_catchup {
                        self.pending_initial_daemon_sync.insert(
                            tid,
                            PendingInitialDaemonSync {
                                status: welcome_status,
                                staged_compactions: Vec::new(),
                                matched_request_ids: Vec::new(),
                            },
                        );
                    } else {
                        self.pending_initial_daemon_sync.remove(&tid);
                        self.apply_daemon_status_update(&tid, welcome_status);
                        if !self.config.use_in_memory_db {
                            self.reconcile_thread_projection_from_runtime(&tid);
                        }
                    }
                }
                let _ = (session_id, head_seq);
            }
            HarnessUiDelta::InitialSyncComplete { thread_id } => {
                self.commit_initial_daemon_sync(&thread_id);
            }
            HarnessUiDelta::StatusSynced {
                thread_id,
                compaction_capability: _,
                active_context_tokens_est,
                last_input_tokens,
                last_turn_input_tokens,
                context_limit_tokens,
            } => {
                let update = DeferredDaemonStatus {
                    active_context_tokens_est,
                    last_input_tokens,
                    last_turn_input_tokens,
                    context_limit_tokens,
                };
                if let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id) {
                    Self::merge_deferred_daemon_status(&mut sync.status, &update);
                } else if self.compaction_in_flight.as_deref() == Some(thread_id.as_str()) {
                    let entry = self.deferred_daemon_status.entry(thread_id).or_default();
                    Self::merge_deferred_daemon_status(entry, &update);
                } else {
                    self.apply_daemon_status_update(&thread_id, update);
                }
            }
            HarnessUiDelta::ThinkingChunk {
                thread_id,
                turn_id,
                chunk,
            } => {
                let effective_turn_id = self
                    .timelines
                    .get(&thread_id)
                    .and_then(|items| resolve_daemon_assistant_turn_idx(items, &turn_id))
                    .and_then(|idx| match &self.timelines.get(&thread_id)?[idx] {
                        TimelineItem::AssistantTurn { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .unwrap_or(turn_id);
                self.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
                    thread_id,
                    turn_id: effective_turn_id,
                    delta: chunk,
                });
            }
            HarnessUiDelta::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
                tokens_out,
            } => {
                let mut first_markdown_chunk = false;
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    let mut should_auto_collapse = false;
                    if let Some(idx) = resolve_daemon_assistant_turn_idx(items, &turn_id)
                        && let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out: turn_tokens,
                            ..
                        } = &mut items[idx]
                    {
                        let timing_id = id.clone();
                        first_markdown_chunk = markdown.trim().is_empty();
                        let had_active_thinking = thinking
                            .as_ref()
                            .is_some_and(|tb| tb.is_active)
                            || segments.iter().any(|s| {
                                matches!(s, TurnSegment::Thinking(tb) if tb.is_active)
                            });
                        let starting_new_md_seg =
                            !matches!(segments.last(), Some(TurnSegment::Markdown { .. }));
                        let prev_md_seg_empty = matches!(
                            segments.last(),
                            Some(TurnSegment::Markdown { text, .. }) if text.trim().is_empty()
                        );
                        let think_ms = self
                            .active_turn_timings
                            .get_mut(&timing_id)
                            .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                        collapse_active_thinking(thinking, segments, think_ms);
                        collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                        markdown.push_str(&chunk);
                        append_markdown_segment(segments, &chunk);
                        *turn_tokens += tokens_out.max((chunk.len() / 4) as u64);
                        should_auto_collapse = first_markdown_chunk
                            || had_active_thinking
                            || starting_new_md_seg
                            || prev_md_seg_empty;
                        dirty_indices.push(idx);
                    }
                    if should_auto_collapse {
                        dirty_indices.extend(auto_collapse_aged_thinking(
                            items,
                            &self.user_toggled_thinking,
                            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                        ));
                    }
                }
                self.persist_streaming_timeline(
                    &thread_id,
                    first_markdown_chunk,
                    &dirty_indices,
                );
            }
            HarnessUiDelta::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if entry.status != ToolStatus::Running {
                    self.record_research_challenge_if_any(
                        &thread_id,
                        &entry.title,
                        &entry.detail_output,
                    );
                    let low_title = entry.title.to_ascii_lowercase();
                    if low_title.contains("web_")
                        || low_title.contains("browser_research")
                        || low_title.contains("frontier")
                        || entry.target.contains(".qioqio/research")
                        || entry.target.ends_with("report.md")
                    {
                        self.research_ui.invalidate();
                        if entry.target.contains("report.md") || low_title.contains("frontier") {
                            self.maybe_auto_open_deep_research_report(&thread_id);
                        }
                    }
                }
                let pending_wait = self.pending_interaction_status(&thread_id);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = pending_wait.unwrap_or(if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    });
                }
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    if let Some(idx) = resolve_daemon_assistant_turn_idx(items, &turn_id)
                        && let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = &mut items[idx]
                    {
                        let timing_id = id.clone();
                        let think_ms = self
                            .active_turn_timings
                            .get_mut(&timing_id)
                            .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                        collapse_active_thinking(thinking, segments, think_ms);
                        upsert_work_log_and_segment(work_log, segments, entry);
                        dirty_indices.push(idx);
                    }
                    dirty_indices.extend(auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ));
                }
                self.persist_streaming_timeline(&thread_id, true, &dirty_indices);
            }
            HarnessUiDelta::ApprovalRequested {
                thread_id,
                request_id,
                tier,
                tool_name,
                prompt,
                reason,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::PendingApproval;
                }
                let items = self.timelines.entry(thread_id.clone()).or_default();
                let active_turn_idx = items.iter().rposition(|it| {
                    matches!(it, TimelineItem::AssistantTurn { is_streaming: true, .. })
                });
                super::super::turn_projection::anchor_interaction_in_active_turn(
                    items,
                    None,
                    &request_id,
                );
                items.push(TimelineItem::ApprovalCard {
                    id: request_id,
                    tier,
                    tool_name,
                    target: prompt.clone(),
                    preview: prompt,
                    reason,
                    resolution: None,
                    participant: None,
                });
                let mut dirty_indices = auto_collapse_aged_thinking(
                    items,
                    &self.user_toggled_thinking,
                    THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                );
                if let Some(idx) = active_turn_idx {
                    dirty_indices.push(idx);
                }
                dirty_indices.push(items.len() - 1);
                self.persist_streaming_timeline(&thread_id, true, &dirty_indices);
            }
            HarnessUiDelta::AskUserRequested {
                thread_id,
                request_id,
                question,
                options,
                default_option,
                ..
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::WaitingUserInput;
                }
                let items = self.timelines.entry(thread_id.clone()).or_default();
                let active_turn_idx = items.iter().rposition(|it| {
                    matches!(it, TimelineItem::AssistantTurn { is_streaming: true, .. })
                });
                super::super::turn_projection::anchor_interaction_in_active_turn(
                    items,
                    None,
                    &request_id,
                );
                // Mirror `register_local_approval`'s fused AskUserCard (index-keyed options,
                // safe default preselected) so remote daemon attaches behave like local ones.
                items.push(TimelineItem::AskUserCard {
                    id: request_id,
                    question,
                    options: options
                        .iter()
                        .enumerate()
                        .map(|(index, label)| QuestionOption {
                            id: index.to_string(),
                            label: label.clone(),
                            description: String::new(),
                        })
                        .collect(),
                    multi_select: false,
                    selected_ids: default_option
                        .and_then(|def| {
                            options
                                .iter()
                                .position(|opt| opt == &def)
                                .map(|idx| idx.to_string())
                        })
                        .into_iter()
                        .collect(),
                    custom_note: String::new(),
                    submitted: false,
                    participant: None,
                });
                let mut dirty_indices = auto_collapse_aged_thinking(
                    items,
                    &self.user_toggled_thinking,
                    THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                );
                if let Some(idx) = active_turn_idx {
                    dirty_indices.push(idx);
                }
                dirty_indices.push(items.len() - 1);
                self.persist_streaming_timeline(&thread_id, true, &dirty_indices);
            }
            HarnessUiDelta::Notice { kind, message } => {
                if (kind == "compact_noop" || kind == "error:compact_failed")
                    && let Some(tid) = self.compaction_in_flight.take()
                {
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                        && t.pending_compaction_request_id.is_some()
                    {
                        t.pending_compaction_request_id = None;
                        let clone = t.clone();
                        let _ = self.db.upsert_thread(&clone);
                    }
                    if let Some(deferred) = self.deferred_daemon_status.remove(&tid) {
                        self.apply_daemon_status_update(&tid, deferred);
                    }
                }
                let level = if kind.starts_with("error") {
                    ToastLevel::Error
                } else {
                    ToastLevel::Warning
                };
                self.push_toast(level, kind, Some(message));
            }
            HarnessUiDelta::AcpCapabilities {
                executor_id,
                options,
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            HarnessUiDelta::BlackboardMutated {
                thread_id,
                key,
                ..
            } => {
                self.record_blackboard_mutation(&thread_id, Some(key));
            }
            HarnessUiDelta::SteeringInjected {
                thread_id,
                content,
                is_historical,
                ..
            } => {
                if !is_historical {
                    let already_recorded = self.timelines.get(&thread_id).is_some_and(|items| {
                        items.iter().rev().take(2).any(|item| match item {
                            TimelineItem::AssistantTurn { work_log, .. } => work_log.iter().any(
                                |w| w.id.starts_with("steer-") && w.detail_output.trim() == content.trim(),
                            ),
                            _ => false,
                        })
                    });
                    if !already_recorded {
                        let _ = self.record_mid_run_steer_note(&thread_id, &content);
                    }
                }
            }
            HarnessUiDelta::TurnComplete {
                thread_id,
                turn_id,
                tokens_in,
                cached_tokens,
                is_historical,
            } => {
                if is_historical
                    && let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id)
                {
                    if tokens_in > 0 && sync.status.last_input_tokens.is_none() {
                        sync.status.last_input_tokens = Some(tokens_in);
                    }
                    return;
                }
                let mut matched_turn = false;
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    if let Some(idx) = resolve_daemon_assistant_turn_idx(items, &turn_id)
                        && let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            tokens_in: t_in,
                            cached_tokens: t_cached,
                            duration_ms,
                            ..
                        } = &mut items[idx]
                    {
                        let timing_id = id.clone();
                        matched_turn = true;
                        *is_streaming = false;
                        if let Some(mut timing) = self.active_turn_timings.remove(&timing_id) {
                            if *duration_ms == 0 {
                                *duration_ms = timing.elapsed_ms();
                            }
                            let think_ms = timing.finish_thinking_ms();
                            collapse_active_thinking(thinking, segments, Some(think_ms));
                        }
                        if tokens_in > 0 {
                            *t_in = tokens_in;
                        }
                        if cached_tokens > 0 {
                            *t_cached = cached_tokens;
                        }
                        finalize_turn_segments(thinking, work_log, work_log_collapsed, segments, ToolStatus::Unconfirmed);
                    }
                    auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    );
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    let mut changed = !is_historical || matched_turn;
                    if !is_historical {
                        t.status = SessionStatus::Completed;
                        t.last_activity_ms = Utc::now().timestamp_millis();
                        if tokens_in > 0 {
                            t.last_input_tokens = Some(tokens_in);
                        }
                    } else if tokens_in > 0 && t.last_input_tokens.is_none() {
                        t.last_input_tokens = Some(tokens_in);
                        changed = true;
                    }
                    if changed {
                        let thread_clone = t.clone();
                        let items_slice = self
                            .timelines
                            .get(&thread_id)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let _ = self.db.commit_thread_and_timeline(&thread_clone, items_slice);
                    }
                } else if !is_historical
                    && let Some(items) = self.timelines.get(&thread_id)
                {
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if !is_historical {
                    self.research_ui.invalidate();
                    self.maybe_auto_open_deep_research_report(&thread_id);
                }
            }
            HarnessUiDelta::CompactionRecorded {
                thread_id,
                checkpoint_event_id,
                request_id,
                summary,
                kept_messages_count,
                active_context_tokens_est,
                is_historical,
            } => {
                if is_historical
                    && let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id)
                {
                    let card = TimelineItem::ContextCompaction {
                        id: format!("compact-{checkpoint_event_id}"),
                        checkpoint_event_id,
                        summary,
                        before_messages: 0,
                        after_messages: kept_messages_count + 1,
                        before_estimated_tokens: None,
                        after_estimated_tokens: Some(active_context_tokens_est),
                        timestamp: local_hhmm_now(),
                        expanded: false,
                    };
                    Self::upsert_compaction_card_in_slice(&mut sync.staged_compactions, card);
                    if sync.status.active_context_tokens_est.is_none() {
                        sync.status.active_context_tokens_est = Some(active_context_tokens_est);
                    }
                    if let Some(req) = request_id {
                        sync.matched_request_ids.push(req);
                    }
                    return;
                }
                if !is_historical
                    && self.compaction_in_flight.as_deref() == Some(thread_id.as_str())
                {
                    self.compaction_in_flight = None;
                }
                let locale = self.active_locale();
                let before_est = if is_historical {
                    None
                } else {
                    self.threads
                        .iter()
                        .find(|t| t.id == thread_id)
                        .and_then(|t| t.active_context_tokens_est)
                };
                let prev_thread = self.threads.iter().find(|t| t.id == thread_id).cloned();
                let prev_timeline = self.timelines.get(&thread_id).cloned();
                let card = TimelineItem::ContextCompaction {
                    id: format!("compact-{checkpoint_event_id}"),
                    checkpoint_event_id,
                    summary,
                    before_messages: 0,
                    after_messages: kept_messages_count + 1,
                    before_estimated_tokens: before_est,
                    after_estimated_tokens: Some(active_context_tokens_est),
                    timestamp: local_hhmm_now(),
                    expanded: false,
                };
                let card_for_retry = card.clone();
                let prior_unpersisted = self
                    .unpersisted_compaction_projections
                    .get(&thread_id)
                    .cloned()
                    .unwrap_or_default();
                let items = self.timelines.entry(thread_id.clone()).or_default();
                for prior in prior_unpersisted {
                    Self::upsert_compaction_card_in_slice(items, prior);
                }
                let inserted_new = Self::upsert_compaction_card_in_slice(items, card);
                let persist_res = if let Some(t) =
                    self.threads.iter_mut().find(|t| t.id == thread_id)
                {
                    // Historical replay populates missing timeline cards without rewinding newer
                    // authoritative Welcome / StatusUpdate context token estimates.
                    if !is_historical || t.active_context_tokens_est.is_none() {
                        t.active_context_tokens_est = Some(active_context_tokens_est);
                    }
                    if !is_historical {
                        if request_id.is_none() || t.pending_compaction_request_id == request_id {
                            t.pending_compaction_request_id = None;
                        }
                        t.updated_at = "just now".to_string();
                        t.last_activity_ms = Utc::now().timestamp_millis();
                    } else if request_id.is_some() && t.pending_compaction_request_id == request_id
                    {
                        t.pending_compaction_request_id = None;
                    }
                    let clone = t.clone();
                    let items_slice = self
                        .timelines
                        .get(&thread_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    self.db.commit_thread_and_timeline(&clone, items_slice)
                } else if let Some(items) = self.timelines.get(&thread_id) {
                    self.db.replace_thread_timeline(&thread_id, items)
                } else {
                    Ok(())
                };
                if let Err(err) = persist_res {
                    match prev_timeline {
                        Some(prev) => {
                            self.timelines.insert(thread_id.clone(), prev);
                        }
                        None => {
                            self.timelines.remove(&thread_id);
                        }
                    }
                    if let (Some(prev), Some(t)) = (
                        prev_thread,
                        self.threads.iter_mut().find(|t| t.id == thread_id),
                    ) {
                        *t = prev;
                    }
                    self.record_unpersisted_compaction_cards(&thread_id, [card_for_retry]);
                    self.deferred_daemon_status.remove(&thread_id);
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                            "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                        ),
                        Some(err.to_string()),
                    );
                } else {
                    self.unpersisted_compaction_projections.remove(&thread_id);
                    if let Some(deferred) = self.deferred_daemon_status.remove(&thread_id) {
                        self.apply_daemon_status_update(&thread_id, deferred);
                    }
                    let _ = (is_historical, inserted_new, active_context_tokens_est);
                    self.refresh_db_stats();
                }
            }
            HarnessUiDelta::PlanUpdated {
                thread_id,
                tasks,
                milestones,
                replace_all,
            } => {
                self.apply_runtime_plan_update_with_mode(
                    &thread_id,
                    tasks,
                    milestones,
                    replace_all,
                );
            }
            HarnessUiDelta::ScheduleUpdated { .. } => {}
            HarnessUiDelta::MissionSnapshotUpdated { snapshot } => {
                self.apply_mission_snapshot(snapshot);
            }
            HarnessUiDelta::Disconnected { reason } => {
                // Clear transient transport / partial initial-sync state, but retain
                // `pending_compaction_request_id` (outcome is unconfirmed) and
                // `unpersisted_compaction_projections` (so reconnect commits or blocks atomically).
                self.compaction_in_flight = None;
                self.deferred_daemon_status.clear();
                self.pending_initial_daemon_sync.clear();
                self.push_toast(ToastLevel::Warning, "Harness Disconnected", Some(reason));
            }
        }
    }
}
