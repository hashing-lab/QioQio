//! Room Host runtime event projection into timelines, member runtime state, and aggregate status.

use super::super::composer_and_handoff::classify_live_turn_error;
use super::super::*;

impl DesktopStore {
    fn is_active_room_participant(&self, thread_id: &str, member_id: &str) -> bool {
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .is_some_and(|cfg| cfg.participant(member_id).is_some())
    }

    pub(in super::super) fn restore_room_private_turns_from_db(&mut self, settle_streaming: bool) {
        let Ok(loaded) = self.db.load_all_room_private_turns() else {
            return;
        };
        for ((tid, mid), mut turns) in loaded {
            if !self.is_active_room_participant(&tid, &mid) {
                continue;
            }
            let mut changed = false;
            if settle_streaming {
                for turn in &mut turns {
                    if turn.is_streaming {
                        turn.is_streaming = false;
                        turn.thinking_active = false;
                        for seg in &mut turn.segments {
                            if let TurnSegment::Thinking(tb) = seg {
                                tb.is_active = false;
                            }
                        }
                        for entry in &mut turn.tools {
                            if entry.status == ToolStatus::Running {
                                entry.status = ToolStatus::Failed;
                                if entry.summary.trim().is_empty() {
                                    entry.summary = "Interrupted by restart".to_owned();
                                }
                            }
                        }
                        collapse_finished_tool_groups(
                            &turn.tools,
                            &mut turn.work_log_collapsed,
                            &mut turn.segments,
                        );
                        changed = true;
                    }
                }
            }
            if changed {
                let _ = self.db.replace_room_private_turns(&tid, &mid, &turns);
            }
            self.room_member_runtime
                .entry((tid, mid))
                .or_default()
                .private_turns = turns;
        }
    }

    pub(super) fn persist_room_member_private_turns(&self, thread_id: &str, member_id: &str) {
        let Some(view) = self
            .room_member_runtime
            .get(&(thread_id.to_owned(), member_id.to_owned()))
        else {
            return;
        };
        if let Err(err) = self
            .db
            .replace_room_private_turns(thread_id, member_id, &view.private_turns)
        {
            tracing::warn!(%err, thread_id, member_id, "failed persisting room private turns");
        }
    }

    pub(in super::super) fn finalize_member_active_turns(
        &mut self,
        thread_id: &str,
        member_id: &str,
        tool_status: ToolStatus,
    ) {
        let mut cancelled_ids: Vec<String> = Vec::new();
        if let Some(view) = self
            .room_member_runtime
            .get_mut(&(thread_id.to_owned(), member_id.to_owned()))
        {
            if let Some(active_tid) = view.active_turn_id.take() {
                cancelled_ids.push(active_tid);
            }
            let mut private_changed = false;
            for turn in &mut view.private_turns {
                if turn.is_streaming {
                    turn.is_streaming = false;
                    turn.thinking_active = false;
                    cancelled_ids.push(turn.id.clone());
                    let mut top_thinking = (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                        text: turn.thinking.clone(),
                        duration_ms: turn.thinking_duration_ms,
                        expanded: turn.thinking_expanded,
                        is_active: false,
                    });
                    finalize_turn_segments(
                        &mut top_thinking,
                        &mut turn.tools,
                        &mut turn.work_log_collapsed,
                        &mut turn.segments,
                        tool_status,
                    );
                    private_changed = true;
                }
            }
            if private_changed {
                let turns_snapshot = view.private_turns.clone();
                let _ = self
                    .db
                    .replace_room_private_turns(thread_id, member_id, &turns_snapshot);
            }
        }
        let mut timeline_changed = false;
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
                if let TimelineItem::AssistantTurn {
                    id,
                    participant: Some(tag),
                    is_streaming,
                    thinking,
                    work_log,
                    work_log_collapsed,
                    segments,
                    duration_ms,
                    ..
                } = item
                    && tag.member_id == member_id
                    && *is_streaming
                {
                    *is_streaming = false;
                    cancelled_ids.push(id.clone());
                    if let Some(mut timing) = self.active_turn_timings.remove(id) {
                        if *duration_ms == 0 {
                            *duration_ms = timing.elapsed_ms();
                        }
                        let think_ms = timing.finish_thinking_ms();
                        collapse_active_thinking(thinking, segments, Some(think_ms));
                    }
                    finalize_turn_segments(
                        thinking,
                        work_log,
                        work_log_collapsed,
                        segments,
                        tool_status,
                    );
                    timeline_changed = true;
                }
            }
            if timeline_changed {
                let _ = self.db.replace_thread_timeline(thread_id, items);
            }
        }
        for cid in cancelled_ids {
            self.private_room_turns.remove(&cid);
            self.room_turn_members.remove(&cid);
            self.active_turn_timings.remove(&cid);
            if tool_status == ToolStatus::Cancelled {
                self.cancelled_room_turns.insert(cid);
            }
        }
    }

    pub(in super::super) fn teardown_room_thread_runtime(&mut self, thread_id: &str) {
        if let Some(handle) = self.local_sessions.remove(thread_id) {
            if handle.is_room {
                handle.close_room();
            } else {
                handle.cancel();
            }
        }
        self.resolve_and_close_room_approvals(thread_id, None);
        self.rewind_in_flight.remove(thread_id);
        let stale_rewind_keys: Vec<String> = self
            .pending_room_rewinds
            .iter()
            .filter(|(_, (owner, _))| owner == thread_id)
            .map(|(req_id, _)| req_id.clone())
            .collect();
        for req_id in stale_rewind_keys {
            if let Some((_, reply)) = self.pending_room_rewinds.remove(&req_id) {
                let _ = reply.send(Err("Room session closed".to_owned()));
            }
        }
        self.room_msg_feed_seqs
            .retain(|(tid, _), _| tid != thread_id);
        let private_turn_ids: Vec<String> = self
            .private_room_turns
            .iter()
            .filter(|(_, (tid, _))| tid == thread_id)
            .map(|(turn_id, _)| turn_id.clone())
            .collect();
        for turn_id in private_turn_ids {
            self.private_room_turns.remove(&turn_id);
            self.room_turn_members.remove(&turn_id);
            self.active_turn_timings.remove(&turn_id);
            self.cancelled_room_turns.remove(&turn_id);
        }
        self.room_member_runtime
            .retain(|(tid, _), _| tid != thread_id);
        if self
            .selected_room_inspector
            .as_ref()
            .is_some_and(|(tid, _)| tid == thread_id)
        {
            self.selected_room_inspector = None;
            self.child_review_expanded = false;
        }
        if self
            .room_member_modal
            .as_ref()
            .is_some_and(|m| m.thread_id == thread_id)
        {
            self.room_member_modal = None;
        }
        if self.active_thread_id.as_deref() == Some(thread_id)
            && matches!(self.diff_scope, DiffScope::TaskWorktree { .. })
        {
            self.diff_scope = DiffScope::Uncommitted;
        }
    }

    pub(in super::super) fn apply_room_ready(
        &mut self,
        thread_id: &str,
        members: Vec<RoomMemberSpec>,
        latest_seq: u64,
    ) {
        for member in members {
            if self.is_active_room_participant(thread_id, &member.id) {
                self.room_member_runtime
                    .entry((thread_id.to_owned(), member.id))
                    .or_default();
            }
        }
        tracing::debug!(thread_id, latest_seq, "room session ready");
    }

    pub(in super::super) fn apply_room_member_status(
        &mut self,
        thread_id: &str,
        member_id: String,
        _handle: String,
        state: RoomMemberState,
        active_tool: Option<String>,
        turn_id: Option<String>,
    ) {
        if !self.is_active_room_participant(thread_id, &member_id) {
            return;
        }
        if let Some(ref tid) = turn_id
            && self.cancelled_room_turns.contains(tid)
        {
            return;
        }
        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id.clone()))
            .or_default();
        view.state = state;
        view.active_tool = active_tool;
        if let Some(tid) = turn_id {
            view.active_turn_id = Some(tid.clone());
            self.room_turn_members.insert(tid, member_id);
        } else if state == RoomMemberState::Idle {
            view.active_turn_id = None;
        }
        self.refresh_room_aggregate_status(thread_id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn apply_room_member_turn_started(
        &mut self,
        thread_id: &str,
        member_id: String,
        handle: String,
        turn_id: String,
        request_id: String,
        task_worktree: Option<RoomTaskWorktree>,
        private: bool,
    ) {
        if !self.is_active_room_participant(thread_id, &member_id) {
            return;
        }
        self.cancelled_room_turns.remove(&turn_id);
        self.room_turn_members
            .insert(turn_id.clone(), member_id.clone());
        if let Some(wt) = task_worktree.clone() {
            self.record_task_worktree(thread_id, wt);
        }
        if private {
            let member_model_id = self
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .map(|t| {
                    let member = t
                        .room_config
                        .as_ref()
                        .and_then(|c| c.participant(&member_id));
                    let b = member.map(|m| m.backend).unwrap_or(t.agent_backend);
                    member
                        .and_then(|m| m.model_id.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            if b == t.agent_backend {
                                t.model_id.clone()
                            } else {
                                String::new()
                            }
                        })
                })
                .unwrap_or_else(|| self.config.default_model_id.clone());
            let view = self
                .room_member_runtime
                .entry((thread_id.to_owned(), member_id.clone()))
                .or_default();
            view.state = RoomMemberState::Thinking;
            view.active_tool = None;
            view.active_turn_id = Some(turn_id.clone());
            if let Some(existing) = view
                .private_turns
                .iter_mut()
                .rev()
                .find(|t| t.request_id == request_id)
            {
                existing.id = turn_id.clone();
                existing.is_steer_note = false;
                if existing.model_id.trim().is_empty() {
                    existing.model_id = member_model_id;
                }
                existing.is_streaming = true;
            } else {
                view.private_turns.push(MemberPrivateTurn {
                    id: turn_id.clone(),
                    request_id,
                    model_id: member_model_id,
                    is_streaming: true,
                    timestamp: local_hhmm_now(),
                    ..Default::default()
                });
            }
            self.persist_room_member_private_turns(thread_id, &member_id);
            self.private_room_turns
                .insert(turn_id.clone(), (thread_id.to_owned(), member_id));
            self.active_turn_timings
                .insert(turn_id, ActiveTurnTiming::start_now());
            self.refresh_room_aggregate_status(thread_id);
            return;
        }
        let participant_tag = self
            .room_participant_tag(thread_id, Some(&member_id), Some(&handle))
            .unwrap_or(ParticipantTag {
                member_id: member_id.clone(),
                handle: handle.clone(),
                display_name: handle.clone(),
                accent_slot: 0,
            });
        let (backend, model_id) = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| {
                let member = t
                    .room_config
                    .as_ref()
                    .and_then(|c| c.participant(&member_id));
                let b = member.map(|m| m.backend).unwrap_or(t.agent_backend);
                let m = member
                    .and_then(|m| m.model_id.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if b == t.agent_backend {
                            t.model_id.clone()
                        } else {
                            String::new()
                        }
                    });
                (b, m)
            })
            .unwrap_or_else(|| (self.active_agent_backend, self.config.default_model_id.clone()));

        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id))
            .or_default();
        view.state = RoomMemberState::Thinking;
        view.active_tool = None;
        view.active_turn_id = Some(turn_id.clone());

        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        // Guard against any legacy/colliding turn_id: never splice a newly started turn onto a
        // previously completed historical AssistantTurn.
        let mut already_streaming = false;
        let mut archived_collision_seq = 0usize;
        for item in timeline.iter_mut() {
            if let TimelineItem::AssistantTurn {
                id, is_streaming, ..
            } = item
                && *id == turn_id
            {
                if *is_streaming {
                    already_streaming = true;
                } else {
                    archived_collision_seq += 1;
                    *id = format!(
                        "{turn_id}-prev-{archived_collision_seq}-{}",
                        &Uuid::new_v4().simple().to_string()[..6]
                    );
                }
            }
        }
        if !already_streaming {
            timeline.push(TimelineItem::AssistantTurn {
                id: turn_id.clone(),
                model_id,
                agent_backend: Some(backend),
                participant: Some(participant_tag),
                task_worktree_id: task_worktree.as_ref().map(|wt| wt.task_id.clone()),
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
        }
        self.active_turn_timings
            .insert(turn_id, ActiveTurnTiming::start_now());
        self.refresh_room_aggregate_status(thread_id);
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.pending_scroll_to_bottom = true;
            self.timeline_scrolled_up = false;
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.updated_at = "now".to_owned();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Some(items) = self.timelines.get(thread_id) {
                let _ = self.db.commit_thread_and_timeline(t, items);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn apply_room_member_turn_finished(
        &mut self,
        thread_id: &str,
        member_id: String,
        handle: String,
        turn_id: String,
        final_text: String,
        tokens_in: u64,
        tokens_out: u64,
        cached_tokens: u64,
        error: Option<String>,
        task_worktree: Option<RoomTaskWorktree>,
        private: bool,
    ) {
        self.room_turn_members.remove(&turn_id);
        let was_cancelled = self.cancelled_room_turns.remove(&turn_id);
        let was_private = private || self.private_room_turns.remove(&turn_id).is_some();
        let mut timing = self.active_turn_timings.remove(&turn_id);
        if !self.is_active_room_participant(thread_id, &member_id) {
            return;
        }
        if let Some(wt) = task_worktree.clone() {
            self.record_task_worktree(thread_id, wt);
        }
        if was_cancelled {
            self.refresh_room_aggregate_status(thread_id);
            return;
        }
        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id.clone()))
            .or_default();
        view.state = if error.is_some() {
            RoomMemberState::Error
        } else {
            RoomMemberState::Idle
        };
        view.active_tool = None;
        if view.active_turn_id.as_deref() == Some(turn_id.as_str()) {
            view.active_turn_id = None;
        }

        if was_private {
            if let Some(turn) = view.private_turns.iter_mut().rev().find(|t| t.id == turn_id) {
                turn.is_streaming = false;
                if let Some(ref mut tm) = timing {
                    if turn.duration_ms == 0 {
                        turn.duration_ms = tm.elapsed_ms();
                    }
                    let think_ms = tm.finish_thinking_ms();
                    if turn.thinking_duration_ms == 0 {
                        turn.thinking_duration_ms = think_ms;
                    }
                    let mut top_thinking = (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                        text: turn.thinking.clone(),
                        duration_ms: turn.thinking_duration_ms,
                        expanded: turn.thinking_expanded,
                        is_active: turn.thinking_active,
                    });
                    collapse_active_thinking(&mut top_thinking, &mut turn.segments, Some(think_ms));
                    finalize_turn_segments(
                        &mut top_thinking,
                        &mut turn.tools,
                        &mut turn.work_log_collapsed,
                        &mut turn.segments,
                        ToolStatus::Unconfirmed,
                    );
                    turn.thinking_active = false;
                    if let Some(exp) = auto_collapse_aged_thinking_segments(
                        &turn.id,
                        &mut turn.segments,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ) {
                        turn.thinking_expanded = exp;
                    }
                    if let Some(tb) = top_thinking {
                        turn.thinking = tb.text;
                        turn.thinking_duration_ms = tb.duration_ms;
                    }
                } else {
                    let mut top_thinking = (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                        text: turn.thinking.clone(),
                        duration_ms: turn.thinking_duration_ms,
                        expanded: turn.thinking_expanded,
                        is_active: turn.thinking_active,
                    });
                    finalize_turn_segments(
                        &mut top_thinking,
                        &mut turn.tools,
                        &mut turn.work_log_collapsed,
                        &mut turn.segments,
                        ToolStatus::Unconfirmed,
                    );
                    turn.thinking_active = false;
                    if let Some(exp) = auto_collapse_aged_thinking_segments(
                        &turn.id,
                        &mut turn.segments,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    ) {
                        turn.thinking_expanded = exp;
                    }
                }
                if !final_text.is_empty() {
                    let streamed_tail = match turn.segments.last() {
                        Some(TurnSegment::Markdown { text, .. }) => text.as_str(),
                        Some(_) => "",
                        None => turn.markdown.as_str(),
                    };
                    if let Some(missing) = final_text.strip_prefix(streamed_tail)
                        && !missing.is_empty()
                    {
                        turn.markdown.push_str(missing);
                        if !turn.segments.is_empty() {
                            append_markdown_segment(&mut turn.segments, missing);
                        }
                    } else if turn.markdown.is_empty() {
                        turn.markdown = final_text.clone();
                        append_markdown_segment(&mut turn.segments, &final_text);
                    }
                }
                if tokens_in > 0 {
                    turn.tokens_in = tokens_in;
                }
                if tokens_out > 0 {
                    turn.tokens_out = tokens_out;
                }
                turn.error = error;
            }
            self.persist_room_member_private_turns(thread_id, &member_id);
            self.refresh_room_aggregate_status(thread_id);
            return;
        }

        if let Some(items) = self.timelines.get_mut(thread_id) {
            let mut finished_turn_idx: Option<usize> = None;
            let mut drop_empty_steer_continuation: Option<usize> = None;
            let pre_steer_prefix = format!("{turn_id}-pre-steer-");
            let pre_steer_already_has_final = error.is_none()
                && items.iter().any(|it| {
                    matches!(
                        it,
                        TimelineItem::AssistantTurn { id, markdown, .. }
                            if id.starts_with(&pre_steer_prefix)
                                && (final_text.trim().is_empty()
                                    || markdown.trim().ends_with(final_text.trim()))
                    )
                });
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
                    task_worktree_id,
                    ..
                } = item
                    && *id == turn_id
                {
                    let is_empty_continuation = thinking.is_none()
                        && work_log.is_empty()
                        && markdown.trim().is_empty()
                        && segments.is_empty();
                    if is_empty_continuation
                        && (pre_steer_already_has_final
                            || (error.is_some() && final_text.trim().is_empty()))
                    {
                        drop_empty_steer_continuation = Some(idx);
                        break;
                    }
                    finished_turn_idx = Some(idx);
                    *is_streaming = false;
                    if let Some(ref mut tm) = timing {
                        if *duration_ms == 0 {
                            *duration_ms = tm.elapsed_ms();
                        }
                        let think_ms = tm.finish_thinking_ms();
                        collapse_active_thinking(thinking, segments, Some(think_ms));
                    }
                    finalize_turn_segments(
                        thinking,
                        work_log,
                        work_log_collapsed,
                        segments,
                        ToolStatus::Unconfirmed,
                    );
                    if !final_text.is_empty() {
                        let streamed_tail = match segments.last() {
                            Some(TurnSegment::Markdown { text, .. }) => text.as_str(),
                            Some(_) => "",
                            None => markdown.as_str(),
                        };
                        if let Some(missing) = final_text.strip_prefix(streamed_tail)
                            && !missing.is_empty()
                        {
                            markdown.push_str(missing);
                            if !segments.is_empty() {
                                append_markdown_segment(segments, missing);
                            }
                        } else if markdown.is_empty() {
                            markdown.push_str(&final_text);
                            append_markdown_segment(segments, &final_text);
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
                    }
                    if let Some(ref wt) = task_worktree {
                        *task_worktree_id = Some(wt.task_id.clone());
                    }
                    break;
                }
            }
            if let Some(idx) = drop_empty_steer_continuation {
                items.remove(idx);
            } else if let Some(fi) = finished_turn_idx {
                finished_turn_idx = Some(relocate_finished_room_turn_before_streaming(items, fi));
            }
            if let Some(ref err_msg) = error {
                let (error_kind, title, enriched_detail) = classify_live_turn_error(err_msg);
                let banner = TimelineItem::ErrorBanner {
                    id: format!("room-err-{}", &Uuid::new_v4().simple().to_string()[..6]),
                    error_kind,
                    title: format!("@{handle} · {title}"),
                    detail: enriched_detail,
                    recoverable: false,
                    dismissed: false,
                };
                let has_streaming_after = finished_turn_idx.is_some_and(|fi| {
                    items[fi + 1..].iter().any(|it| {
                        matches!(
                            it,
                            TimelineItem::AssistantTurn {
                                is_streaming: true,
                                ..
                            }
                        )
                    })
                });
                if has_streaming_after && let Some(fi) = finished_turn_idx {
                    items.insert(fi + 1, banner);
                } else {
                    turn_projection::insert_before_trailing_streaming_turn(items, banner);
                }
            }
            auto_collapse_aged_thinking(
                items,
                &self.user_toggled_thinking,
                THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
            );
        }

        self.refresh_room_aggregate_status(thread_id);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            if t.status == SessionStatus::Idle && error.is_none() {
                t.status = SessionStatus::Completed;
            }
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Some(items) = self.timelines.get(thread_id) {
                let _ = self.db.commit_thread_and_timeline(t, items);
            }
        }
        self.refresh_db_stats();
    }

    pub(in super::super) fn apply_room_feed_appended(&mut self, thread_id: &str, entry: RoomFeedEntry) {
        if entry.kind == qioqio_daemon::local_session::RoomFeedKind::User
            && let Some(req_id) = entry.request_id.as_deref()
            && !req_id.trim().is_empty()
        {
            self.room_msg_feed_seqs
                .insert((thread_id.to_owned(), req_id.to_owned()), entry.seq);
        }
        if let Some(wt) = entry.task_worktree {
            self.record_task_worktree(thread_id, wt);
        }
    }

    pub(in super::super) fn record_task_worktree(&mut self, thread_id: &str, wt: RoomTaskWorktree) {
        let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) else {
            return;
        };
        let Some(cfg) = t.room_config.as_mut() else {
            return;
        };
        if let Some(existing) = cfg
            .task_worktrees
            .iter_mut()
            .find(|item| item.task_id == wt.task_id)
        {
            *existing = wt;
        } else {
            cfg.task_worktrees.push(wt);
        }
        let _ = self.db.upsert_thread(t);
    }

    fn resolve_member_id_for_turn(&self, thread_id: &str, turn_id: &str) -> Option<String> {
        if let Some(mid) = self.room_turn_members.get(turn_id) {
            return Some(mid.clone());
        }
        if let Some(((_, mid), _)) = self.room_member_runtime.iter().find(|((tid, _), view)| {
            tid == thread_id && view.active_turn_id.as_deref() == Some(turn_id)
        }) {
            return Some(mid.clone());
        }
        self.timelines.get(thread_id)?.iter().rev().find_map(|item| {
            if let TimelineItem::AssistantTurn {
                id,
                is_streaming: true,
                participant: Some(tag),
                ..
            } = item
                && id == turn_id
            {
                return Some(tag.member_id.clone());
            }
            None
        })
    }

    pub(in super::super) fn record_room_member_tool_update(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        entry: &WorkLogEntry,
    ) {
        let Some(member_id) = self.resolve_member_id_for_turn(thread_id, turn_id) else {
            return;
        };
        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id))
            .or_default();
        if let Some(existing) = view.recent_tools.iter_mut().find(|e| e.id == entry.id) {
            merge_work_log_entry(existing, entry.clone());
        } else {
            view.recent_tools.push(entry.clone());
            if view.recent_tools.len() > 64 {
                let excess = view.recent_tools.len() - 64;
                view.recent_tools.drain(0..excess);
            }
        }
        if entry.status == ToolStatus::Running {
            view.active_tool = Some(entry.title.clone());
            if !view.needs_attention() {
                view.state = RoomMemberState::RunningTools;
            }
        } else {
            if view.active_tool.as_deref() == Some(entry.title.as_str()) {
                view.active_tool = None;
            }
            if view.state == RoomMemberState::RunningTools {
                view.state = RoomMemberState::Streaming;
            }
        }
        self.refresh_room_aggregate_status(thread_id);
    }

    pub(in super::super) fn record_room_member_stream_activity(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        next_state: RoomMemberState,
    ) {
        let Some(member_id) = self.resolve_member_id_for_turn(thread_id, turn_id) else {
            return;
        };
        if let Some(view) = self
            .room_member_runtime
            .get_mut(&(thread_id.to_owned(), member_id))
            && !view.needs_attention()
            && view.state != next_state
        {
            view.state = next_state;
            self.refresh_room_aggregate_status(thread_id);
        }
    }

    /// Derives the aggregate [`SessionStatus`] of a Room thread from all member states and
    /// pending approvals without letting one idle or streaming member clobber another's attention
    /// requirement.
    pub(in super::super) fn refresh_room_aggregate_status(&mut self, thread_id: &str) {
        if !self.is_room_thread(thread_id) {
            return;
        }
        let mut has_approval = false;
        let mut has_input = false;
        let mut has_tools = false;
        let mut has_streaming = false;
        let mut has_thinking = false;
        let mut has_error = false;

        for (owner, approval) in self.local_approvals.values() {
            if owner != thread_id {
                continue;
            }
            if approval.allow_once_choice.is_some() {
                has_approval = true;
            } else {
                has_input = true;
            }
        }
        for ((tid, _), view) in &self.room_member_runtime {
            if tid != thread_id {
                continue;
            }
            match view.state {
                RoomMemberState::PendingApproval => has_approval = true,
                RoomMemberState::WaitingUserInput => has_input = true,
                RoomMemberState::RunningTools => has_tools = true,
                RoomMemberState::Streaming => has_streaming = true,
                RoomMemberState::Thinking => has_thinking = true,
                RoomMemberState::Error => has_error = true,
                RoomMemberState::Idle => {}
            }
        }
        let status = if has_approval {
            SessionStatus::PendingApproval
        } else if has_input {
            SessionStatus::WaitingUserInput
        } else if has_tools {
            SessionStatus::RunningTools
        } else if has_streaming {
            SessionStatus::Streaming
        } else if has_thinking {
            SessionStatus::Thinking
        } else if has_error {
            SessionStatus::Error
        } else {
            SessionStatus::Idle
        };
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = status;
        }
    }

    pub(in super::super) fn apply_private_room_thinking_delta(
        &mut self,
        turn_id: &str,
        text: &str,
        append: bool,
        duration_ms: u64,
    ) -> bool {
        let Some((tid, mid)) = self.private_room_turns.get(turn_id).cloned() else {
            return false;
        };
        if let Some(view) = self.room_member_runtime.get_mut(&(tid.clone(), mid)) {
            if !view.needs_attention() {
                view.state = RoomMemberState::Thinking;
            }
            if let Some(turn) = view.private_turns.iter_mut().rev().find(|t| t.id == turn_id) {
                collapse_finished_tool_groups(
                    &turn.tools,
                    &mut turn.work_log_collapsed,
                    &mut turn.segments,
                );
                if append {
                    turn.thinking.push_str(text);
                    append_thinking_segment_delta(&mut turn.segments, text, duration_ms);
                } else {
                    turn.thinking = text.to_owned();
                    upsert_thinking_segment(&mut turn.segments, text.to_owned(), duration_ms);
                }
                turn.thinking_active = true;
                turn.thinking_expanded = true;
                turn.thinking_duration_ms = duration_ms;
                if let Some(exp) = auto_collapse_aged_thinking_segments(
                    &turn.id,
                    &mut turn.segments,
                    &self.user_toggled_thinking,
                    THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                ) {
                    turn.thinking_expanded = exp;
                }
            }
        }
        self.refresh_room_aggregate_status(&tid);
        true
    }

    pub(in super::super) fn apply_private_room_markdown_chunk(
        &mut self,
        turn_id: &str,
        chunk: &str,
    ) -> bool {
        let Some((tid, mid)) = self.private_room_turns.get(turn_id).cloned() else {
            return false;
        };
        let think_ms = self
            .active_turn_timings
            .get_mut(turn_id)
            .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
        if let Some(view) = self.room_member_runtime.get_mut(&(tid.clone(), mid)) {
            if !view.needs_attention() {
                view.state = RoomMemberState::Streaming;
            }
            if let Some(turn) = view.private_turns.iter_mut().rev().find(|t| t.id == turn_id) {
                let mut top_thinking = (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                    text: turn.thinking.clone(),
                    duration_ms: turn.thinking_duration_ms,
                    expanded: turn.thinking_expanded,
                    is_active: turn.thinking_active,
                });
                collapse_active_thinking(&mut top_thinking, &mut turn.segments, think_ms);
                collapse_finished_tool_groups(
                    &turn.tools,
                    &mut turn.work_log_collapsed,
                    &mut turn.segments,
                );
                turn.thinking_active = false;
                if let Some(ms) = think_ms
                    && ms > 0
                {
                    turn.thinking_duration_ms = ms;
                }
                let starting_new_md_seg =
                    !matches!(turn.segments.last(), Some(TurnSegment::Markdown { .. }));
                if starting_new_md_seg
                    && !turn.markdown.is_empty()
                    && !turn.markdown.ends_with('\n')
                    && !chunk.starts_with('\n')
                {
                    turn.markdown.push_str("\n\n");
                }
                turn.markdown.push_str(chunk);
                append_markdown_segment(&mut turn.segments, chunk);
                if let Some(exp) = auto_collapse_aged_thinking_segments(
                    &turn.id,
                    &mut turn.segments,
                    &self.user_toggled_thinking,
                    THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                ) {
                    turn.thinking_expanded = exp;
                }
            }
        }
        self.refresh_room_aggregate_status(&tid);
        true
    }

    pub(in super::super) fn apply_private_room_tool_update(
        &mut self,
        turn_id: &str,
        entry: &WorkLogEntry,
    ) -> bool {
        let Some((tid, mid)) = self.private_room_turns.get(turn_id).cloned() else {
            return false;
        };
        let think_ms = self
            .active_turn_timings
            .get_mut(turn_id)
            .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
        if let Some(view) = self.room_member_runtime.get_mut(&(tid, mid))
            && let Some(turn) = view.private_turns.iter_mut().rev().find(|t| t.id == turn_id)
        {
            let mut top_thinking = (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                text: turn.thinking.clone(),
                duration_ms: turn.thinking_duration_ms,
                expanded: turn.thinking_expanded,
                is_active: turn.thinking_active,
            });
            collapse_active_thinking(&mut top_thinking, &mut turn.segments, think_ms);
            turn.thinking_active = false;
            if let Some(ms) = think_ms
                && ms > 0
            {
                turn.thinking_duration_ms = ms;
            }
            upsert_work_log_and_segment(&mut turn.tools, &mut turn.segments, entry.clone());
            if let Some(exp) = auto_collapse_aged_thinking_segments(
                &turn.id,
                &mut turn.segments,
                &self.user_toggled_thinking,
                THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
            ) {
                turn.thinking_expanded = exp;
            }
        }
        true
    }

    pub(in super::super) fn finish_room_runtime(&mut self, thread_id: &str) {
        self.rewind_in_flight.remove(thread_id);
        let pending_rewinds: Vec<String> = self
            .pending_room_rewinds
            .iter()
            .filter(|(_, (owner, _))| owner == thread_id)
            .map(|(req_id, _)| req_id.clone())
            .collect();
        for req_id in pending_rewinds {
            if let Some((_, reply)) = self.pending_room_rewinds.remove(&req_id) {
                let _ = reply.send(Err("Room host exited before confirming rewind".to_owned()));
            }
        }
        let mut finished_turn_ids: Vec<String> = self
            .private_room_turns
            .iter()
            .filter(|(_, (tid, _))| tid == thread_id)
            .map(|(turn_id, _)| turn_id.clone())
            .collect();
        self.private_room_turns.retain(|_, (tid, _)| tid != thread_id);

        let mut dirty_private_members: Vec<(String, Vec<MemberPrivateTurn>)> = Vec::new();
        for ((tid, mid), view) in &mut self.room_member_runtime {
            if tid == thread_id {
                if view.is_active_work()
                    || matches!(
                        view.state,
                        RoomMemberState::PendingApproval | RoomMemberState::WaitingUserInput
                    )
                {
                    view.state = RoomMemberState::Idle;
                }
                view.active_tool = None;
                if let Some(active_tid) = view.active_turn_id.take() {
                    finished_turn_ids.push(active_tid);
                }
                let mut private_changed = false;
                for turn in &mut view.private_turns {
                    if turn.is_streaming {
                        turn.is_streaming = false;
                        finished_turn_ids.push(turn.id.clone());
                        let mut top_thinking =
                            (!turn.thinking.trim().is_empty()).then(|| ThinkingBlock {
                                text: turn.thinking.clone(),
                                duration_ms: turn.thinking_duration_ms,
                                expanded: turn.thinking_expanded,
                                is_active: turn.thinking_active,
                            });
                        finalize_turn_segments(
                            &mut top_thinking,
                            &mut turn.tools,
                            &mut turn.work_log_collapsed,
                            &mut turn.segments,
                            ToolStatus::Unconfirmed,
                        );
                        turn.thinking_active = false;
                        turn.thinking_expanded = false;
                        private_changed = true;
                    }
                }
                if private_changed {
                    dirty_private_members.push((mid.clone(), view.private_turns.clone()));
                }
            }
        }
        for (mid, turns) in dirty_private_members {
            let _ = self.db.replace_room_private_turns(thread_id, &mid, &turns);
        }

        let mut timeline_changed = false;
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
                if let TimelineItem::AssistantTurn {
                    id,
                    is_streaming,
                    thinking,
                    work_log,
                    work_log_collapsed,
                    segments,
                    ..
                } = item
                    && *is_streaming
                {
                    *is_streaming = false;
                    finished_turn_ids.push(id.clone());
                    self.active_turn_timings.remove(id);
                    finalize_turn_segments(
                        thinking,
                        work_log,
                        work_log_collapsed,
                        segments,
                        ToolStatus::Unconfirmed,
                    );
                    timeline_changed = true;
                }
            }
        }
        for tid in finished_turn_ids {
            self.room_turn_members.remove(&tid);
            self.cancelled_room_turns.remove(&tid);
            self.active_turn_timings.remove(&tid);
        }
        self.refresh_room_aggregate_status(thread_id);
        if timeline_changed
            && let Some(t) = self.threads.iter().find(|t| t.id == thread_id)
            && let Some(items) = self.timelines.get(thread_id)
        {
            let _ = self.db.commit_thread_and_timeline(t, items);
        }
    }
}

/// Relocates a newly finished Room `AssistantTurn` before any earlier still-streaming
/// `AssistantTurn` within the same timeline wave (bounded by the nearest preceding
/// `UserMessage`, `ContextCompaction`, or `SessionHandoff`).
///
/// Prevents a faster sibling or delegated sub-member (e.g. `@antigravity` finishing a
/// `spawn_subagent` call while Lead `@qioqio` continues running) from remaining pinned at the
/// bottom of the timeline underneath an earlier turn that is still actively streaming.
fn relocate_finished_room_turn_before_streaming(
    items: &mut Vec<TimelineItem>,
    finished_idx: usize,
) -> usize {
    if finished_idx == 0 || finished_idx >= items.len() {
        return finished_idx;
    }
    let wave_start = items[..finished_idx]
        .iter()
        .rposition(|item| {
            matches!(
                item,
                TimelineItem::UserMessage { .. }
                    | TimelineItem::ContextCompaction { .. }
                    | TimelineItem::SessionHandoff { .. }
            )
        })
        .map_or(0, |pos| pos + 1);
    let Some(first_streaming_rel) = items[wave_start..finished_idx].iter().position(|item| {
        matches!(
            item,
            TimelineItem::AssistantTurn {
                is_streaming: true,
                ..
            }
        )
    }) else {
        return finished_idx;
    };
    let dest = wave_start + first_streaming_rel;
    let finished_turn = items.remove(finished_idx);
    items.insert(dest, finished_turn);
    dest
}
