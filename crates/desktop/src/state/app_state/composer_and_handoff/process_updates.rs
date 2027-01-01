//! Apply live events from a local harness subprocess.

use super::super::*;
use super::classify_live_turn_error;

impl DesktopStore {
    /// Persists an in-flight streaming timeline snapshot to SQLite WAL incrementally.
    ///
    /// First token arrival, tool boundaries, approval cards, and shutdown pass `force = true`;
    /// continuous thinking and markdown deltas pass `force = false` and throttle to at most one
    /// write per 350ms so even uncatchable crashes lose almost nothing (and zero tool steps).
    /// Only the mutated `dirty_indices` rows are serialized and upserted when the persisted
    /// history prefix matches, avoiding multi-megabyte full-history rewrites on long threads.
    pub(crate) fn persist_streaming_timeline(
        &mut self,
        thread_id: &str,
        force: bool,
        dirty_indices: &[usize],
    ) {
        const STREAM_PERSIST_INTERVAL: std::time::Duration = std::time::Duration::from_millis(350);
        let now = std::time::Instant::now();
        if !force
            && self
                .last_streaming_persist_at
                .get(thread_id)
                .is_some_and(|last| now.duration_since(*last) < STREAM_PERSIST_INTERVAL)
        {
            return;
        }
        let Some(items) = self.timelines.get(thread_id) else {
            return;
        };
        if let Err(err) = self.db.sync_thread_timeline_dirty(thread_id, items, dirty_indices) {
            tracing::warn!(%err, thread_id, "failed persisting in-flight streaming timeline");
            return;
        }
        self.last_streaming_persist_at
            .insert(thread_id.to_owned(), now);
    }

    /// Sends graceful `RoomClose` to every live Room Host subprocess on app shutdown.
    pub fn close_all_live_room_sessions(&mut self) {
        let room_tids: Vec<ThreadId> = self
            .local_sessions
            .iter()
            .filter(|(_, h)| h.is_room)
            .map(|(tid, _)| tid.clone())
            .collect();
        for tid in room_tids {
            if let Some(handle) = self.local_sessions.remove(&tid) {
                handle.close_room();
            }
        }
    }

    /// Flushes every currently active/streaming thread's timeline and status to SQLite before
    /// Desktop exits (GUI quit, window close, or `SIGTERM`/`SIGINT`) so restarts lose zero
    /// in-flight progress.
    pub fn flush_all_active_timelines_to_db(&mut self) {
        let mut active_tids: std::collections::HashSet<String> = self
            .threads
            .iter()
            .filter(|t| t.status.is_active_work() || self.local_sessions.contains_key(&t.id))
            .map(|t| t.id.clone())
            .collect();
        for (tid, items) in &self.timelines {
            if items.iter().any(|it| {
                matches!(
                    it,
                    TimelineItem::AssistantTurn {
                        is_streaming: true,
                        ..
                    }
                )
            }) {
                active_tids.insert(tid.clone());
            }
        }
        for tid in active_tids {
            if let Some(t) = self.threads.iter().find(|t| t.id == tid).cloned()
                && let Some(items) = self.timelines.get(&tid)
            {
                let _ = self.db.commit_thread_and_timeline(&t, items);
            }
        }
        self.db.checkpoint_wal_passive();
    }

    /// Applies a live streaming event from a real local `qioqio-harness` subprocess turn.
    pub fn apply_live_turn_event(&mut self, ev: LiveTurnEvent) {
        match ev {
            LiveTurnEvent::LocalOutput { thread_id, turn_id, output } => {
                if self.local_sessions.get(&thread_id).is_some_and(|h| h.turn_id == turn_id) {
                    self.apply_local_session_output(&thread_id, output);
                }
            }
            LiveTurnEvent::SessionActionFinished { thread_id, turn_id, error } => {
                self.finish_local_session(&thread_id, &turn_id);
                if let Some(message) = error {
                    let locale = self.active_locale();
                    self.push_toast(
                        ToastLevel::Error,
                        tr(locale, "Harness session action failed", "Harness 会话操作失败"),
                        Some(message),
                    );
                }
            }
            LiveTurnEvent::TurnCancelled { thread_id, turn_id } => {
                self.finish_local_session(&thread_id, &turn_id);
                self.stop_thread_quietly(&thread_id);
            }
            LiveTurnEvent::ThinkingDelta {
                thread_id,
                turn_id,
                delta,
            } => {
                if delta.is_empty() || self.cancelled_room_turns.contains(&turn_id) {
                    return;
                }
                let timing = self
                    .active_turn_timings
                    .entry(turn_id.clone())
                    .or_insert_with(ActiveTurnTiming::start_now);
                let (append_only, text_piece) = if timing.thinking_started_at.is_some() {
                    (true, delta)
                } else {
                    timing.raw_thinking_buf.push_str(&delta);
                    let cleaned = sanitize_thinking_text(&timing.raw_thinking_buf).to_owned();
                    if cleaned.is_empty() || is_partial_thinking_heartbeat(&cleaned) {
                        return;
                    }
                    timing.mark_thinking_started();
                    timing.raw_thinking_buf.clear();
                    (false, cleaned)
                };
                let live_think_ms = timing
                    .thinking_started_at
                    .map_or(0, |s| s.elapsed().as_millis() as u64);
                if self.is_room_thread(&thread_id) {
                    self.record_room_member_stream_activity(
                        &thread_id,
                        &turn_id,
                        RoomMemberState::Thinking,
                    );
                    if self.apply_private_room_thinking_delta(
                        &turn_id,
                        &text_piece,
                        append_only,
                        live_think_ms,
                    ) {
                        return;
                    }
                }
                let mut first_thinking_chunk = false;
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    let mut started_new_segment = false;
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            first_thinking_chunk = thinking
                                .as_ref()
                                .is_none_or(|tb| tb.text.trim().is_empty());
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            let tb = thinking.get_or_insert_with(|| ThinkingBlock {
                                text: String::new(),
                                duration_ms: 0,
                                expanded: true,
                                is_active: true,
                            });
                            if append_only && tb.is_active {
                                tb.text.push_str(&text_piece);
                                tb.duration_ms = live_think_ms;
                                started_new_segment = append_thinking_segment_delta(
                                    segments,
                                    &text_piece,
                                    live_think_ms,
                                );
                            } else {
                                tb.text = text_piece.clone();
                                tb.duration_ms = live_think_ms;
                                tb.is_active = true;
                                started_new_segment =
                                    upsert_thinking_segment(segments, text_piece, live_think_ms);
                            }
                            dirty_indices.push(idx);
                            break;
                        }
                    }
                    if first_thinking_chunk || started_new_segment {
                        dirty_indices.extend(auto_collapse_aged_thinking(
                            items,
                            &self.user_toggled_thinking,
                            THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                        ));
                    }
                }
                self.persist_streaming_timeline(
                    &thread_id,
                    first_thinking_chunk,
                    &dirty_indices,
                );
            }
            LiveTurnEvent::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
            } => {
                if self.cancelled_room_turns.contains(&turn_id) {
                    return;
                }
                if self.is_room_thread(&thread_id) {
                    self.record_room_member_stream_activity(
                        &thread_id,
                        &turn_id,
                        RoomMemberState::Streaming,
                    );
                    if self.apply_private_room_markdown_chunk(&turn_id, &chunk) {
                        return;
                    }
                }
                let mut first_markdown_chunk = false;
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    let mut should_auto_collapse = false;
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            first_markdown_chunk = markdown.trim().is_empty();
                            let had_active_thinking = thinking
                                .as_ref()
                                .is_some_and(|tb| tb.is_active)
                                || segments.iter().any(|s| {
                                    matches!(s, TurnSegment::Thinking(tb) if tb.is_active)
                                });
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            let starting_new_md_seg =
                                !matches!(segments.last(), Some(TurnSegment::Markdown { .. }));
                            let prev_md_seg_empty = matches!(
                                segments.last(),
                                Some(TurnSegment::Markdown { text, .. }) if text.trim().is_empty()
                            );
                            if starting_new_md_seg
                                && !markdown.is_empty()
                                && !markdown.ends_with('\n')
                                && !chunk.starts_with('\n')
                            {
                                markdown.push_str("\n\n");
                            }
                            markdown.push_str(&chunk);
                            append_markdown_segment(segments, &chunk);
                            *tokens_out += (chunk.len() / 4).max(1) as u64;
                            should_auto_collapse = first_markdown_chunk
                                || had_active_thinking
                                || starting_new_md_seg
                                || prev_md_seg_empty;
                            dirty_indices.push(idx);
                            break;
                        }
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
            LiveTurnEvent::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if self.cancelled_room_turns.contains(&turn_id) {
                    return;
                }
                if entry.kind == ToolKind::SubAgent && entry.status != ToolStatus::Running {
                    self.settle_child(&thread_id, &turn_id, &entry.id, entry.status != ToolStatus::Success);
                }
                if entry.kind == ToolKind::Blackboard && entry.status == ToolStatus::Success {
                    let bb_key = (!entry.target.trim().is_empty()).then(|| entry.target.clone());
                    self.record_blackboard_mutation(&thread_id, bb_key);
                }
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
                if entry.title == "asset_write"
                    && entry.status == ToolStatus::Success
                    && self.primary_mode == PrimaryMode::Assets
                    && !self.is_asset_showcase_active()
                {
                    self.refresh_assets_snapshot();
                }
                if is_switch_scenario_tool_title(&entry.title)
                    && entry.status == ToolStatus::Success
                    && let Some(sc) = extract_switch_scenario_from_output(&entry.detail_output)
                {
                    self.set_thread_scenario(&thread_id, &sc);
                }
                if self.is_room_thread(&thread_id) {
                    self.record_room_member_tool_update(&thread_id, &turn_id, &entry);
                    if self.apply_private_room_tool_update(&turn_id, &entry) {
                        return;
                    }
                } else {
                    let pending_wait = self.pending_interaction_status(&thread_id);
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                        t.status = pending_wait.unwrap_or(if entry.status == ToolStatus::Running {
                            SessionStatus::RunningTools
                        } else {
                            SessionStatus::Streaming
                        });
                    }
                }
                let mut updated_entry_id = None;
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            updated_entry_id = Some(entry.id.clone());
                            upsert_work_log_and_segment(work_log, segments, entry);
                            dirty_indices.push(idx);
                            break;
                        }
                    }
                    dirty_indices.extend(auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ));
                }
                if let Some(entry_id) = updated_entry_id {
                    self.maybe_refresh_active_external_child(&thread_id, &turn_id, &entry_id);
                }
                self.persist_streaming_timeline(&thread_id, true, &dirty_indices);
            }
            LiveTurnEvent::AcpCapabilities {
                executor_id,
                options,
                ..
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            LiveTurnEvent::ContextUsage {
                thread_id,
                turn_id,
                used_tokens,
                limit_tokens,
                input_tokens,
                output_tokens,
                cached_tokens,
                is_provider_usage,
                is_cumulative,
                usage_by_category,
            } => {
                if !usage_by_category.is_empty() {
                    self.thread_context_breakdown
                        .insert(thread_id.clone(), usage_by_category);
                }
                if is_provider_usage
                    && (input_tokens > 0 || output_tokens > 0 || cached_tokens > 0)
                    && let Some(items) = self.timelines.get_mut(&thread_id)
                {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            tokens_in,
                            tokens_out,
                            cached_tokens: t_cached,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if is_cumulative == Some(false) {
                                *tokens_in = tokens_in.saturating_add(input_tokens);
                                *tokens_out = tokens_out.saturating_add(output_tokens);
                                *t_cached = t_cached.saturating_add(cached_tokens);
                            } else {
                                if input_tokens > 0 {
                                    *tokens_in = (*tokens_in).max(input_tokens);
                                }
                                if output_tokens > 0 {
                                    *tokens_out = (*tokens_out).max(output_tokens);
                                }
                                if cached_tokens > 0 {
                                    *t_cached = (*t_cached).max(cached_tokens);
                                }
                            }
                            break;
                        }
                    }
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    let mut changed = false;
                    if let Some(used) = used_tokens
                        && t.active_context_tokens_est != Some(used)
                    {
                        t.active_context_tokens_est = Some(used);
                        t.context_used_tokens = used;
                        changed = true;
                    }
                    if let Some(limit) = limit_tokens
                        && t.context_limit_tokens != limit
                    {
                        t.context_limit_tokens = limit;
                        changed = true;
                    }
                    if is_provider_usage
                        && input_tokens > 0
                        && t.last_input_tokens != Some(input_tokens)
                    {
                        t.last_input_tokens = Some(input_tokens);
                        changed = true;
                    }
                    if changed {
                        let clone = t.clone();
                        let _ = self.db.upsert_thread(&clone);
                    }
                }
            }
            LiveTurnEvent::DelegationProgress {
                thread_id, turn_id, call_id, step,
            } => {
                self.children.progress(&thread_id, &turn_id, &call_id, step);
                let label = tr(self.active_locale(), "Sub-agent step", "子 Agent 步骤");
                if let Some(items) = self.timelines.get_mut(&thread_id)
                    && let Some(entry) = items.iter_mut().find_map(|item| {
                        match item {
                            TimelineItem::AssistantTurn { id, work_log, .. } if *id == turn_id => {
                                work_log.iter_mut().find(|entry| entry.id == call_id && entry.status == ToolStatus::Running)
                            }
                            _ => None,
                        }
                    })
                {
                    entry.summary = format!("{label} {step}");
                }
            }
            LiveTurnEvent::DelegationSettled { thread_id, turn_id, call_id, failed } => {
                self.settle_child(&thread_id, &turn_id, &call_id, failed);
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(entry) = work_log
                                .iter_mut()
                                .find(|entry| entry.id == call_id && entry.status == ToolStatus::Running)
                            {
                                entry.status = if failed { ToolStatus::Failed } else { ToolStatus::Success };
                                dirty_indices.push(idx);
                            }
                            break;
                        }
                    }
                }
                self.persist_streaming_timeline(&thread_id, true, &dirty_indices);
            }
            LiveTurnEvent::TurnComplete {
                thread_id,
                turn_id,
                final_text,
                tokens_in,
                tokens_out,
                cached_tokens,
            } => {
                self.finish_local_session(&thread_id, &turn_id);
                self.last_streaming_persist_at.remove(&thread_id);
                let mut timing = self.active_turn_timings.remove(&turn_id);
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            duration_ms,
                            tokens_in: t_in,
                            tokens_out: t_out,
                            cached_tokens: t_cached,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(ref mut tm) = timing {
                                if *duration_ms == 0 {
                                    *duration_ms = tm.elapsed_ms();
                                }
                                let think_ms = tm.finish_thinking_ms();
                                collapse_active_thinking(thinking, segments, Some(think_ms));
                            }
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments, ToolStatus::Unconfirmed);
                            if let Some(text) = final_text {
                                let streamed_tail = match segments.last() {
                                    Some(TurnSegment::Markdown { text, .. }) => text.as_str(),
                                    Some(_) => "",
                                    None => markdown.as_str(),
                                };
                                if let Some(missing) = text.strip_prefix(streamed_tail)
                                    && !missing.is_empty()
                                {
                                    markdown.push_str(missing);
                                    if !segments.is_empty() {
                                        append_markdown_segment(segments, missing);
                                    }
                                }
                            }
                            if tokens_in > 0 {
                                *t_in = tokens_in;
                            }
                            if tokens_out > 0 {
                                *t_out = tokens_out;
                            }
                            if cached_tokens > 0 {
                                *t_cached = cached_tokens;
                            } else if *t_in > 0 {
                                *t_cached = (*t_cached).min(*t_in);
                            }
                            dirty_indices.push(idx);
                            break;
                        }
                    }
                    dirty_indices.extend(auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ));
                    for (idx, item) in items.iter_mut().enumerate() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                            dirty_indices.push(idx);
                        }
                    }
                }
                let est_dir = self.thread_session_dir(&thread_id);
                let projection = read_session_lineage_projection(&self.runtime, &est_dir);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.resume_pending = false;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    if let Some(ref proj) = projection {
                        if let Some(req_in) = proj.last_request_input_tokens {
                            t.last_input_tokens = Some(req_in);
                        }
                        if let Some(turn_in) = proj
                            .last_turn_input_tokens
                            .or((tokens_in > 0).then_some(tokens_in))
                        {
                            t.last_turn_input_tokens = Some(turn_in);
                        }
                        if let Some(est) = proj.active_context_tokens_est {
                            t.active_context_tokens_est = Some(est);
                            t.context_used_tokens = est;
                        }
                        if let Some(lim) = proj.reported_context_limit_tokens {
                            t.context_limit_tokens = lim;
                        }
                        if let Some(ref head) = proj.head_event_id {
                            t.synced_event_head_id = Some(head.clone());
                        }
                    } else if tokens_in > 0 {
                        // `tokens_in` from `qioqio-harness run` is cumulative across the turn;
                        // do not mislabel it as a single HTTP request when no lineage log exists.
                        t.last_turn_input_tokens = Some(tokens_in);
                    }
                    let thread_clone = t.clone();
                    let items_slice = self
                        .timelines
                        .get(&thread_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    if let Err(err) = self.db.commit_thread_and_sync_timeline_dirty(
                        &thread_clone,
                        items_slice,
                        &dirty_indices,
                    ) {
                        tracing::error!(%err, %thread_id, "turn completed but workspace save failed");
                        let locale = self.active_locale();
                        self.push_toast(
                            ToastLevel::Error,
                            tr(
                                locale,
                                "Could not save completed turn",
                                "未能保存已完成的对话轮次",
                            ),
                            Some(err.to_string()),
                        );
                    }
                } else if let Some(items) = self.timelines.get(&thread_id) {
                    let _ = self
                        .db
                        .sync_thread_timeline_dirty(&thread_id, items, &dirty_indices);
                }
                if projection.is_some() {
                    self.reconcile_thread_projection_from_runtime(&thread_id);
                }
                self.research_ui.invalidate();
                if self.primary_mode == PrimaryMode::Assets && !self.is_asset_showcase_active() {
                    self.refresh_assets_snapshot();
                }
                self.maybe_auto_open_deep_research_report(&thread_id);
                self.refresh_db_stats();
            }
            LiveTurnEvent::TurnError {
                thread_id,
                turn_id,
                message,
            } => {
                self.finish_local_session(&thread_id, &turn_id);
                self.last_streaming_persist_at.remove(&thread_id);
                let mut timing = self.active_turn_timings.remove(&turn_id);
                let thread_route_prefix = self
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| {
                        let ch = crate::ui::composer::resolve_active_model_channel_info(
                            self,
                            t.agent_backend,
                            &t.model_id,
                        )
                        .map(|(tag, detail)| {
                            if detail.eq_ignore_ascii_case(&tag) {
                                tag
                            } else {
                                format!("{tag} ({detail})")
                            }
                        })
                        .or_else(|| {
                            (t.agent_backend != AgentBackend::Native && !t.model_id.trim().is_empty())
                                .then(|| format!("{} ACP", t.agent_backend.short_label()))
                        })?;
                        Some(match self.active_locale() {
                            crate::i18n::Locale::ZhCn => {
                                format!("模型: {} · 渠道: {ch}\n\n", t.model_id)
                            }
                            crate::i18n::Locale::EnUs => {
                                format!("Model: {} · Channel: {ch}\n\n", t.model_id)
                            }
                        })
                    });
                let mut dirty_indices = Vec::new();
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for (idx, item) in items.iter_mut().enumerate().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(ref mut tm) = timing {
                                if *duration_ms == 0 {
                                    *duration_ms = tm.elapsed_ms();
                                }
                                let think_ms = tm.finish_thinking_ms();
                                collapse_active_thinking(thinking, segments, Some(think_ms));
                            }
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments, ToolStatus::Unconfirmed);
                            dirty_indices.push(idx);
                            break;
                        }
                    }
                    let (error_kind, title, mut enriched_detail) =
                        classify_live_turn_error(&message);
                    if let Some(prefix) = thread_route_prefix
                        && !enriched_detail.starts_with(&prefix)
                    {
                        enriched_detail.insert_str(0, &prefix);
                    }
                    items.push(TimelineItem::ErrorBanner {
                        id: format!("live-err-{}", &Uuid::new_v4().to_string()[..6]),
                        error_kind,
                        title: title.into(),
                        detail: enriched_detail,
                        recoverable: true,
                        dismissed: false,
                    });
                    dirty_indices.push(items.len() - 1);
                    dirty_indices.extend(auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ));
                    for (idx, item) in items.iter_mut().enumerate() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Failed;
                            dirty_indices.push(idx);
                        }
                    }
                    let _ = self
                        .db
                        .sync_thread_timeline_dirty(&thread_id, items, &dirty_indices);
                }
                if self.is_room_thread(&thread_id) {
                    self.refresh_room_aggregate_status(&thread_id);
                } else if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Error;
                    let _ = self.db.upsert_thread(t);
                }
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Live Harness turn failed", "本地 Harness 轮次执行失败"),
                    Some(message),
                );
                self.refresh_db_stats();
            }
            LiveTurnEvent::PlanUpdated {
                thread_id,
                tasks,
                milestones,
                replace_all,
                ..
            } => {
                self.apply_runtime_plan_update_with_mode(
                    &thread_id,
                    tasks,
                    milestones,
                    replace_all,
                );
            }
            LiveTurnEvent::ScheduleUpdated { .. } => {}
            LiveTurnEvent::LiveViewUpdated {
                thread_id,
                action,
                entry,
                items,
                open_hint,
                ..
            } => {
                self.apply_live_view_update_event(&thread_id, &action, entry, items, open_hint);
            }
            LiveTurnEvent::ScenarioUpdated {
                thread_id,
                scenario_id,
                ..
            } => {
                self.set_thread_scenario(&thread_id, &scenario_id);
            }
        }
    }
}
