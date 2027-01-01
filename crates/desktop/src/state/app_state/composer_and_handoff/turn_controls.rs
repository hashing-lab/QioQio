//! Pause, error dismissal, rollback, checkpoints and staged diff controls.

use super::super::*;

impl DesktopStore {
    /// SSOT helper that records a non-destructive pre-turn Git checkpoint marker when
    /// `auto_checkpoint` is enabled and `workdir` has tracked modifications.
    pub(crate) fn maybe_insert_auto_checkpoint(
        &mut self,
        thread_id: &str,
        workdir: &std::path::Path,
        insert_before_tail_count: usize,
    ) {
        if !self.config.auto_checkpoint || detect_git_branch(workdir).is_none() {
            return;
        }
        let Ok(cp) = git_create_checkpoint(workdir) else {
            return;
        };
        if cp.files_changed == 0 && cp.added == 0 && cp.removed == 0 {
            return;
        }
        let turn_idx = self
            .timelines
            .get(thread_id)
            .map(|v| {
                v.iter()
                    .filter(|i| {
                        matches!(i, TimelineItem::CheckpointMarker { .. })
                            && !i.is_empty_checkpoint()
                    })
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
        let items = self.timelines.entry(thread_id.to_owned()).or_default();
        let insert_pos = items.len().saturating_sub(insert_before_tail_count);
        items.insert(insert_pos, marker);
    }

    /// Opens the "Confirm Undo" secondary confirmation dialog targeting user message `msg_id`,
    /// inspecting the nearest pre-turn checkpoint and any changed files since that point.
    pub fn request_undo_to_user_message(&mut self, msg_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        if self.rewind_in_flight.contains(&tid) {
            return;
        }
        let Some(items) = self.timelines.get(&tid) else {
            return;
        };
        let Some(idx) = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
        }) else {
            return;
        };
        let (prompt_preview, attachment_count) = match &items[idx] {
            TimelineItem::UserMessage { text, chips, .. } => {
                (text.chars().take(120).collect::<String>(), chips.len())
            }
            _ => return,
        };
        let (checkpoint_turn, checkpoint_git_ref) = items[..idx]
            .iter()
            .rev()
            .find_map(|item| match item {
                TimelineItem::CheckpointMarker {
                    turn_index,
                    git_ref,
                    ..
                } => Some((Some(*turn_index), Some(git_ref.clone()))),
                _ => None,
            })
            .unwrap_or((None, None));

        let changed_files = if let Some(ref gref) = checkpoint_git_ref {
            let live = self
                .active_workdir()
                .map(|wd| git_changed_files_since_ref(&wd, gref))
                .unwrap_or_default();
            if !live.is_empty() {
                live.into_iter()
                    .map(|(path, added, removed)| UndoChangedFile {
                        path,
                        added,
                        removed,
                    })
                    .collect()
            } else {
                self.diffs
                    .get(&tid)
                    .map(|files| {
                        files
                            .iter()
                            .map(|f| UndoChangedFile {
                                path: f.path.clone(),
                                added: f.added,
                                removed: f.removed,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
        } else {
            Vec::new()
        };

        let has_worktrees_in_range = items[idx..].iter().any(|item| {
            matches!(
                item,
                TimelineItem::AssistantTurn {
                    task_worktree_id: Some(_),
                    ..
                }
            )
        });
        let has_acp_context = self
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| {
                if let Some(cfg) = t.room_config.as_ref() {
                    cfg.participants
                        .iter()
                        .any(|p| p.backend != AgentBackend::Native)
                } else {
                    t.agent_backend != AgentBackend::Native
                }
            });

        self.pending_undo_confirm = Some(PendingUndoConfirm {
            thread_id: tid,
            msg_id: msg_id.to_owned(),
            prompt_preview,
            attachment_count,
            checkpoint_turn,
            checkpoint_git_ref,
            changed_files,
            revert_files: false,
            has_acp_context,
            has_worktrees_in_range,
        });
    }

    pub fn cancel_pending_undo(&mut self) {
        self.pending_undo_confirm = None;
    }

    /// Inspects a target user message prior to true backend rollback, returning
    /// `(user_ordinal, prompt_text, is_room)`.
    pub(crate) fn undo_target_metadata(&self, tid: &str, msg_id: &str) -> Option<(usize, String, bool)> {
        let items = self.timelines.get(tid)?;
        let idx = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
        })?;
        let prompt_text = match &items[idx] {
            TimelineItem::UserMessage { text, .. } => text.clone(),
            _ => return None,
        };
        let user_ordinal = items[..idx]
            .iter()
            .filter(|item| matches!(item, TimelineItem::UserMessage { .. }))
            .count();
        let is_room = self.is_room_thread(tid);
        Some((user_ordinal, prompt_text, is_room))
    }

    /// Atomically commits a verified UI + SQLite timeline rewind to just before `msg_id`
    /// (persisting via `commit_thread_and_timeline`, restoring composer chips, prompt text,
    /// room target selection, and clearing stale runtime / approval views).
    pub(crate) fn commit_reverted_thread_projection(
        &mut self,
        tid: &str,
        msg_id: &str,
        reset_context_usage_to_zero: bool,
    ) -> Option<RevertedPrompt> {
        let (original_text, original_chips, target_handles, idx) = {
            let items = self.timelines.get(tid)?;
            let idx = items.iter().position(|item| {
                matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
            })?;
            match &items[idx] {
                TimelineItem::UserMessage {
                    text,
                    chips,
                    target_member_handles,
                    ..
                } => (
                    text.clone(),
                    chips.clone(),
                    target_member_handles.clone(),
                    idx,
                ),
                _ => return None,
            }
        };

        let prev_timeline = self.timelines.get(tid).cloned().unwrap_or_default();
        let truncated_timeline = prev_timeline[..idx].to_vec();

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            let prev_thread = t.clone();
            t.status = SessionStatus::Idle;
            t.updated_at = local_hhmm_now();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if reset_context_usage_to_zero {
                t.context_used_tokens = 0;
                t.last_input_tokens = None;
                t.last_turn_input_tokens = None;
            }
            if let Some(cfg) = t.room_config.as_mut() {
                if !target_handles.is_empty() {
                    let matched_ids: Vec<String> = cfg
                        .participants
                        .iter()
                        .filter(|p| {
                            target_handles.iter().any(|h| {
                                p.handle
                                    .trim_start_matches('@')
                                    .eq_ignore_ascii_case(h.trim_start_matches('@'))
                            })
                        })
                        .map(|p| p.id.clone())
                        .collect();
                    if matched_ids.len() > 1 && matched_ids.len() == cfg.participants.len() {
                        cfg.default_target_member_id = Some(crate::domain::ROOM_TARGET_ALL.to_owned());
                    } else if let Some(first_id) = matched_ids.into_iter().next() {
                        cfg.default_target_member_id = Some(first_id);
                    }
                }
                let remaining_wt_ids: std::collections::HashSet<&str> = truncated_timeline
                    .iter()
                    .filter_map(|item| match item {
                        TimelineItem::AssistantTurn {
                            task_worktree_id: Some(wt_id),
                            ..
                        } => Some(wt_id.as_str()),
                        _ => None,
                    })
                    .collect();
                cfg.task_worktrees
                    .retain(|wt| remaining_wt_ids.contains(wt.task_id.as_str()));
            }
            if let Err(err) = self.db.commit_thread_and_timeline(t, &truncated_timeline) {
                *t = prev_thread;
                self.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(
                        self.active_locale(),
                        "Could not persist rewound conversation",
                        "无法保存撤回后的对话记录",
                    ),
                    Some(err.to_string()),
                );
                return None;
            }
        }

        if let DiffScope::TaskWorktree { ref task_id, .. } = self.diff_scope
            && self.active_thread_id.as_deref() == Some(tid)
            && !self
                .threads
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.room_config.as_ref())
                .is_some_and(|cfg| cfg.task_worktrees.iter().any(|w| w.task_id == *task_id))
        {
            self.diff_scope = DiffScope::Uncommitted;
        }

        self.timelines.insert(tid.to_owned(), truncated_timeline);
        self.invalidate_composer_suggestion(tid);
        self.local_approvals
            .retain(|_, (thread_id, _)| thread_id != tid);
        for ((rt_tid, _), view) in &mut self.room_member_runtime {
            if rt_tid == tid {
                view.state = RoomMemberState::Idle;
                view.active_tool = None;
                view.active_turn_id = None;
            }
        }
        if reset_context_usage_to_zero {
            self.local_session_status.remove(tid);
            self.thread_context_breakdown.remove(tid);
        }
        if self.active_thread_id.as_deref() == Some(tid) {
            self.composer_chips = original_chips.clone();
            self.pending_restored_composer_prompt = Some(original_text.clone());
            self.prompt_history_cursor = None;
            self.prompt_history_draft = None;
        }
        Some(RevertedPrompt {
            text: original_text,
            chips: original_chips,
        })
    }

    /// Reverts the active thread to just before the user message `msg_id`, returning its original
    /// prompt text and attachments (`composer_chips`) so the composer can repopulate both.
    pub fn revert_thread_to_user_message(&mut self, msg_id: &str) -> Option<RevertedPrompt> {
        let tid = self.active_thread_id.clone()?;
        let is_room = self.is_room_thread(&tid);
        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.sim_generation += 1;
            if !is_room
                && let Some(handle) = self.local_sessions.get(&tid)
            {
                handle.cancel();
            }
            if let Some(bridge) = &self.active_harness_bridge {
                let _ = bridge.cancel_current_turn(None);
            }
        }
        let reset_zero = self
            .undo_target_metadata(&tid, msg_id)
            .is_some_and(|(ord, _, _)| ord == 0);
        self.commit_reverted_thread_projection(&tid, msg_id, reset_zero)
    }

    pub fn dismiss_error_banner(&mut self, banner_id: &str) {
        let mut dismissed_handle: Option<String> = None;
        let mut active_tid: Option<String> = None;
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::ErrorBanner {
                    id,
                    title,
                    dismissed,
                    ..
                } = item
                    && id == banner_id
                {
                    *dismissed = true;
                    if let Some(rest) = title.strip_prefix('@') {
                        let handle: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                            .collect();
                        if !handle.is_empty() {
                            dismissed_handle = Some(handle);
                        }
                    }
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
            active_tid = Some(tid);
        }
        if let Some(tid) = active_tid
            && self.is_room_thread(&tid)
        {
            let target_mid = dismissed_handle.as_deref().and_then(|h| {
                self.threads
                    .iter()
                    .find(|t| t.id == tid)
                    .and_then(|t| t.room_config.as_ref())
                    .and_then(|cfg| cfg.participant_by_handle(h))
                    .map(|p| p.id.clone())
            });
            for ((rt_tid, mid), view) in &mut self.room_member_runtime {
                if rt_tid == &tid
                    && view.state == RoomMemberState::Error
                    && target_mid.as_deref().is_none_or(|target| target == mid)
                {
                    view.state = RoomMemberState::Idle;
                }
            }
            self.refresh_room_aggregate_status(&tid);
            return;
        }
        self.set_active_status(SessionStatus::Idle);
    }

    pub fn toggle_diff_file_staged(&mut self, file_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    file.staged = !file.staged;
                    for hunk in &mut file.hunks {
                        hunk.staged = file.staged;
                    }
                }
            }
        }
    }

    pub fn toggle_hunk_staged(&mut self, file_id: &str, hunk_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    for hunk in &mut file.hunks {
                        if hunk.id == hunk_id {
                            hunk.staged = !hunk.staged;
                        }
                    }
                    file.staged = file.hunks.iter().all(|h| h.staged);
                }
            }
        }
    }

    pub fn stop_thread(&mut self, thread_id: &str) {
        self.stop_thread_inner(thread_id, true);
    }

    /// Cancels an active turn cleanly without emitting a `"Generation paused"` toast
    /// (used when immediately dispatching a queued message via "Send now").
    pub fn stop_thread_quietly(&mut self, thread_id: &str) {
        self.stop_thread_inner(thread_id, false);
    }

    fn stop_thread_inner(&mut self, thread_id: &str, notify_toast: bool) {
        self.sim_generation += 1;
        let is_room = self.is_room_thread(thread_id)
            || self
                .local_sessions
                .get(thread_id)
                .is_some_and(|h| h.is_room);
        if is_room {
            let member_ids: Vec<String> = self
                .room_member_runtime
                .iter()
                .filter(|((tid, _), view)| {
                    tid == thread_id
                        && (view.is_active_work()
                            || view.needs_attention()
                            || view.private_turns.iter().any(|t| t.is_streaming))
                })
                .map(|((_, mid), _)| mid.clone())
                .collect();
            if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
                for mid in &member_ids {
                    handle.cancel_room_member(mid);
                }
            }
            self.resolve_and_close_room_approvals(thread_id, None);
            for mid in &member_ids {
                self.finalize_member_active_turns(thread_id, mid, ToolStatus::Cancelled);
                if let Some(view) = self
                    .room_member_runtime
                    .get_mut(&(thread_id.to_owned(), mid.clone()))
                {
                    view.state = RoomMemberState::Idle;
                    view.active_tool = None;
                    view.active_turn_id = None;
                }
            }
        } else if let Some(handle) = self.local_sessions.get(thread_id) {
            let turn_id = handle.turn_id.clone();
            handle.cancel();
            self.disconnect_children(thread_id, &turn_id);
        }
        if self.active_thread_id.as_deref() == Some(thread_id)
            && let Some(bridge) = &self.active_harness_bridge
        {
            let _ = bridge.cancel_current_turn(None);
        }
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items.iter_mut() {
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
                {
                    if !*is_streaming {
                        continue;
                    }
                    if let Some(mut timing) = self.active_turn_timings.remove(id) {
                        if *duration_ms == 0 {
                            *duration_ms = timing.elapsed_ms();
                        }
                        let think_ms = timing.finish_thinking_ms();
                        collapse_active_thinking(thinking, segments, Some(think_ms));
                    }
                    *is_streaming = false;
                    finalize_turn_segments(thinking, work_log, work_log_collapsed, segments, ToolStatus::Cancelled);
                }
            }
            auto_collapse_aged_thinking(
                items,
                &self.user_toggled_thinking,
                THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
            );
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Idle;
            let save = match self.timelines.get(thread_id) {
                Some(items) => self.db.commit_thread_and_timeline(t, items),
                None => self.db.upsert_thread(t),
            };
            if let Err(err) = save {
                tracing::error!(%err, thread_id, "failed persisting stopped turn");
                self.push_toast(ToastLevel::Error, "Stopped, but could not save", Some(err.to_string()));
            }
        }
        self.invalidate_composer_suggestion(thread_id);
        self.refresh_db_stats();
        let _ = notify_toast;
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(tid) = self.active_thread_id.clone() {
            self.stop_thread(&tid);
        } else {
            self.sim_generation += 1;
        }
    }
}
