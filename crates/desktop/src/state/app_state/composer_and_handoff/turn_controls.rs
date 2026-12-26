//! Pause, error dismissal, rollback, checkpoints and staged diff controls.

use super::super::*;

impl DesktopStore {
    /// Opens the "Confirm Undo" secondary confirmation dialog targeting user message `msg_id`,
    /// inspecting the nearest pre-turn checkpoint and any changed files since that point.
    pub fn request_undo_to_user_message(&mut self, msg_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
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

        self.pending_undo_confirm = Some(PendingUndoConfirm {
            thread_id: tid,
            msg_id: msg_id.to_owned(),
            prompt_preview,
            attachment_count,
            checkpoint_turn,
            checkpoint_git_ref,
            changed_files,
            revert_files: false,
        });
    }

    pub fn cancel_pending_undo(&mut self) {
        self.pending_undo_confirm = None;
    }

    /// Reverts the active thread to just before the user message `msg_id`, returning its original
    /// prompt text and attachments (`composer_chips`) so the composer can repopulate both.
    pub fn revert_thread_to_user_message(&mut self, msg_id: &str) -> Option<RevertedPrompt> {
        let tid = self.active_thread_id.clone()?;
        let (original_text, original_chips, idx) = {
            let items = self.timelines.get(&tid)?;
            let idx = items.iter().position(|item| {
                matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
            })?;
            match &items[idx] {
                TimelineItem::UserMessage { text, chips, .. } => {
                    (text.clone(), chips.clone(), idx)
                }
                _ => return None,
            }
        };

        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.sim_generation += 1;
            if let Some(handle) = self.local_sessions.get(&tid) {
                handle.cancel();
            }
            if let Some(bridge) = &self.active_harness_bridge {
                let _ = bridge.cancel_current_turn(None);
            }
        }

        if let Some(items) = self.timelines.get_mut(&tid) {
            items.truncate(idx);
        }
        self.invalidate_composer_suggestion(&tid);
        self.composer_chips = original_chips.clone();
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Idle;
            t.updated_at = local_hhmm_now();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }
        let detail = if original_chips.is_empty() {
            "Prompt restored to input box for editing".to_owned()
        } else {
            format!(
                "Prompt and {} attachment(s) restored to input box",
                original_chips.len()
            )
        };
        self.push_toast(ToastLevel::Info, "Reverted to message", Some(detail));
        Some(RevertedPrompt {
            text: original_text,
            chips: original_chips,
        })
    }

    pub fn dismiss_error_banner(&mut self, banner_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ErrorBanner { id, dismissed, .. } = item
                    && id == banner_id
                {
                    *dismissed = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Idle);
    }

    pub fn restore_checkpoint(&mut self, turn_index: usize, git_ref: &str) {
        self.diff_scope = DiffScope::Checkpoint(turn_index);
        self.push_toast(
            ToastLevel::Info,
            format!("Restored checkpoint #{turn_index}"),
            Some(format!("Mock worktree reset to {git_ref}")),
        );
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
        if let Some(handle) = self.local_sessions.get(thread_id) {
            if handle.is_room {
                let active_members: Vec<String> = self
                    .room_member_runtime
                    .iter()
                    .filter(|((tid, _), view)| {
                        tid == thread_id && (view.is_active_work() || view.needs_attention())
                    })
                    .map(|((_, mid), _)| mid.clone())
                    .collect();
                for mid in &active_members {
                    handle.cancel_room_member(mid);
                    if let Some(view) = self
                        .room_member_runtime
                        .get_mut(&(thread_id.to_owned(), mid.clone()))
                    {
                        view.state = RoomMemberState::Idle;
                        view.active_tool = None;
                        view.active_turn_id = None;
                    }
                }
            } else {
                let turn_id = handle.turn_id.clone();
                handle.cancel();
                self.disconnect_children(thread_id, &turn_id);
            }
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
        if notify_toast {
            self.push_toast(ToastLevel::Info, "Generation paused", None);
        }
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(tid) = self.active_thread_id.clone() {
            self.stop_thread(&tid);
        } else {
            self.sim_generation += 1;
        }
    }
}
