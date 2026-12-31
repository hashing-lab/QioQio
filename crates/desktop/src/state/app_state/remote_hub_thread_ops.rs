//! Non-intrusive thread metadata, deletion, queue management, and banner dismissal RPC handlers
//! for Mobile & Browser Remote Hub.

use std::path::Path;

use chrono::Utc;
use gpui_kit::Context;
use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteContextChip, RemoteQueueAction, RemoteThreadMetaUpdate,
    RemoteThreadSummary, fs_browse,
};
use uuid::Uuid;

use crate::domain::{ContextChip, ContextChipKind, SessionStatus, TimelineItem, ToastLevel};
use crate::i18n::tr;
use crate::infra::git::{git_restore_checkpoint, inspect_workspace_git};

use super::{AppState, local_hhmm_now, resolve_thread_workdir};

pub(super) fn convert_remote_chips(chips: Vec<RemoteContextChip>) -> Vec<ContextChip> {
    chips
        .into_iter()
        .filter(|c| !c.label.trim().is_empty())
        .map(|c| {
            let kind = match c.kind.trim().to_ascii_lowercase().as_str() {
                "skill" => ContextChipKind::Skill,
                "image" => ContextChipKind::Image,
                "pr" | "pull_request" => ContextChipKind::PullRequest,
                "paste" => ContextChipKind::Paste,
                "agent" => ContextChipKind::Agent,
                "asset" => ContextChipKind::Asset,
                "web_page" | "web" => ContextChipKind::WebPage,
                _ => ContextChipKind::File,
            };
            ContextChip {
                id: if c.id.trim().is_empty() {
                    format!("chip-{}", &Uuid::new_v4().to_string()[..8])
                } else {
                    c.id
                },
                kind,
                label: c.label,
                detail: c.detail,
            }
        })
        .collect()
}

impl AppState {
    /// Adds a local directory to `RemoteHubDesktopSettings.allowed_browse_roots`, saves
    /// `desktop.toml`, and refreshes the active `DesktopRemoteBridge` snapshot.
    pub fn add_remote_browse_root(&mut self, path: &Path, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let Ok(canon) = std::fs::canonicalize(path) else {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Invalid Directory", "目录无效"),
                Some(path.display().to_string()),
            );
            cx.notify();
            return;
        };
        if !canon.is_dir() {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Path Is Not a Directory", "所选路径不是目录"),
                Some(canon.display().to_string()),
            );
            cx.notify();
            return;
        }
        if canon.components().any(|c| match c {
            std::path::Component::Normal(s) => s.to_str().is_some_and(fs_browse::is_sensitive_name),
            _ => false,
        }) {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Sensitive Directory Blocked", "禁止添加敏感目录"),
                Some(canon.display().to_string()),
            );
            cx.notify();
            return;
        }
        let canon_str = canon.to_string_lossy().into_owned();
        if !self
            .store
            .config
            .remote_hub
            .allowed_browse_roots
            .iter()
            .any(|existing| existing == &canon_str)
        {
            self.store
                .config
                .remote_hub
                .allowed_browse_roots
                .push(canon_str.clone());
            let _ = self.store.config.save(&self.store.config_path);
            if let Some(ref hub) = self.store.desktop_remote_hub {
                hub.bridge.sync_from_store(&self.store);
            }
            let _ = canon_str;
        }
        cx.notify();
    }

    /// Removes a configured directory from `RemoteHubDesktopSettings.allowed_browse_roots`, saves
    /// `desktop.toml`, and refreshes the active `DesktopRemoteBridge` snapshot.
    pub fn remove_remote_browse_root(&mut self, root: &str, cx: &mut Context<Self>) {
        let before = self.store.config.remote_hub.allowed_browse_roots.len();
        self.store
            .config
            .remote_hub
            .allowed_browse_roots
            .retain(|entry| entry != root);
        if self.store.config.remote_hub.allowed_browse_roots.len() != before {
            let _ = self.store.config.save(&self.store.config_path);
            if let Some(ref hub) = self.store.desktop_remote_hub {
                hub.bridge.sync_from_store(&self.store);
            }
        }
        cx.notify();
    }

    pub(super) fn execute_remote_update_thread_meta(
        &mut self,
        thread_id: &str,
        update: RemoteThreadMetaUpdate,
        cx: &mut Context<Self>,
    ) -> DaemonResult<RemoteThreadSummary> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }

        if let Some(archive_flag) = update.archived
            && archive_flag
        {
            let is_working = self
                .store
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .is_some_and(|t| t.status.is_active_work())
                || self.store.is_local_session_busy(thread_id);
            if is_working {
                self.store.stop_thread_quietly(thread_id);
            }
        }

        let now_ms = Utc::now().timestamp_millis();
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            if let Some(raw_title) = update.title {
                let trimmed = raw_title.trim();
                if trimmed.is_empty() {
                    return Err(DaemonError::InvalidTarget(
                        "thread title must not be empty".to_owned(),
                    ));
                }
                let normalized = crate::domain::normalize_single_line_title(trimmed, 80);
                t.title = normalized;
                t.title_source = crate::domain::ThreadTitleSource::UserLocked;
            }
            if let Some(pinned) = update.pinned {
                t.pinned = pinned;
                t.pinned_at_ms = if pinned { now_ms } else { 0 };
            }
            if let Some(archived) = update.archived {
                t.archived = archived;
                t.archived_at_ms = if archived { now_ms } else { 0 };
                if archived {
                    t.pinned = false;
                    t.pinned_at_ms = 0;
                }
            }
            t.updated_at = local_hhmm_now();
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.refresh_db_stats();
        cx.notify();
        self.project_remote_thread_summary(thread_id)
    }

    pub(super) fn execute_remote_delete_thread(
        &mut self,
        thread_id: &str,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }

        let was_active = self.store.active_thread_id.as_deref() == Some(thread_id);
        let is_working = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| t.status.is_active_work())
            || self.store.is_local_session_busy(thread_id);
        if is_working {
            self.store.stop_thread_quietly(thread_id);
        }

        self.store.forget_thread_dock(thread_id);
        self.store.close_web_tabs_for_thread(thread_id);
        self.store.delete_live_views_for_thread(thread_id);
        self.store.threads.retain(|t| t.id != thread_id);
        self.store.timelines.remove(thread_id);
        self.store.diffs.remove(thread_id);
        self.store.queued_messages.remove(thread_id);
        self.store.thread_backends.remove(thread_id);
        self.store.composer_next_suggestions.remove(thread_id);
        self.store.nav_history.retain(|id| id != thread_id);
        if self.store.nav_index >= self.store.nav_history.len() {
            self.store.nav_index = self.store.nav_history.len().saturating_sub(1);
        }
        let _ = self.store.db.delete_thread(thread_id);

        if was_active {
            let fallback = self
                .store
                .threads
                .iter()
                .find(|t| !t.archived)
                .map(|t| t.id.clone());
            self.store.active_thread_id = fallback;
            self.store.web_expanded = false;
            self.store.restore_thread_dock();
        }
        self.store.refresh_db_stats();
        cx.notify();
        Ok(())
    }

    pub(super) fn execute_remote_manage_queue(
        &mut self,
        thread_id: &str,
        action: RemoteQueueAction,
        msg_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }

        match action {
            RemoteQueueAction::Clear => {
                self.store.queued_messages.remove(thread_id);
                cx.notify();
                Ok(())
            }
            RemoteQueueAction::Remove => {
                let Some(mid) = msg_id.as_deref().filter(|s| !s.is_empty()) else {
                    return Err(DaemonError::InvalidTarget(
                        "msg_id is required for remove".to_owned(),
                    ));
                };
                if let Some(list) = self.store.queued_messages.get_mut(thread_id) {
                    list.retain(|m| m.id != mid);
                    if list.is_empty() {
                        self.store.queued_messages.remove(thread_id);
                    }
                }
                cx.notify();
                Ok(())
            }
            RemoteQueueAction::SendNow => {
                if self.store.compaction_in_flight.as_deref() == Some(thread_id) {
                    return Err(DaemonError::InvalidTarget(
                        "waiting for context compaction to finish".to_owned(),
                    ));
                }
                let item = {
                    let Some(list) = self.store.queued_messages.get_mut(thread_id) else {
                        return Err(DaemonError::InvalidTarget("queue is empty".to_owned()));
                    };
                    let idx = if let Some(ref mid) = msg_id {
                        list.iter().position(|m| &m.id == mid)
                    } else {
                        (!list.is_empty()).then_some(0)
                    };
                    let Some(pos) = idx else {
                        return Err(DaemonError::InvalidTarget(
                            "queued message not found".to_owned(),
                        ));
                    };
                    let taken = list.remove(pos);
                    if list.is_empty() {
                        self.store.queued_messages.remove(thread_id);
                    }
                    taken
                };

                if let Some(handle) = self.store.local_sessions.get(thread_id) {
                    handle.cancel();
                    self.store
                        .queued_messages
                        .entry(thread_id.to_owned())
                        .or_default()
                        .insert(0, item);
                    cx.notify();
                    return Ok(());
                }
                if self
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .is_some_and(|t| t.status.is_active_work())
                {
                    self.store.stop_thread_quietly(thread_id);
                }
                let maybe_job = self
                    .store
                    .prepare_turn_for_thread_with_chips(thread_id, &item.text, item.chips)
                    .map_err(DaemonError::Backend)?;
                cx.notify();
                if let Some(job) = maybe_job {
                    self.dispatch_turn_job(job, cx);
                }
                Ok(())
            }
        }
    }

    pub(super) fn execute_remote_dismiss_error_banner(
        &mut self,
        thread_id: &str,
        banner_id: &str,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        let Some(items) = self.store.timelines.get_mut(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        for item in items.iter_mut() {
            if let TimelineItem::ErrorBanner { id, dismissed, .. } = item
                && id == banner_id
            {
                *dismissed = true;
            }
        }
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id)
            && t.status == SessionStatus::Error
        {
            t.status = SessionStatus::Idle;
            let _ = self.store.db.upsert_thread(t);
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn execute_remote_rewind_thread(
        &mut self,
        thread_id: &str,
        target_message_id: &str,
        revert_files: bool,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        let Some(thread) = self.store.threads.iter().find(|t| t.id == thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let is_active_work = thread.status.is_active_work();
        let Some(items) = self.store.timelines.get(thread_id) else {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        };
        let Some(msg_idx) = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == target_message_id)
        }) else {
            return Err(DaemonError::InvalidTarget(format!(
                "user message '{target_message_id}' not found in thread '{thread_id}'"
            )));
        };

        let checkpoint_git_ref = if revert_files {
            items[..msg_idx].iter().rev().find_map(|item| match item {
                TimelineItem::CheckpointMarker { git_ref, .. } => Some(git_ref.clone()),
                _ => None,
            })
        } else {
            None
        };
        let workdir = if revert_files && checkpoint_git_ref.is_some() {
            resolve_thread_workdir(&self.store, thread)
        } else {
            None
        };

        let is_room = self.store.is_room_thread(thread_id);
        let (user_ordinal, prompt_text) = self
            .store
            .undo_target_metadata(thread_id, target_message_id)
            .map(|(ord, txt, _)| (ord, txt))
            .unwrap_or((0, String::new()));
        let session_dir = self.store.thread_session_dir(thread_id);
        let is_active = self.store.active_thread_id.as_deref() == Some(thread_id);

        if is_room {
            let feed_path = session_dir.join("room_feed.jsonl");
            let cached_seq = self
                .store
                .room_msg_feed_seqs
                .get(&(thread_id.to_owned(), target_message_id.to_owned()))
                .copied();
            if let Some(target_seq) = qioqio_daemon::room_rewind::resolve_room_feed_target_seq(
                &feed_path,
                cached_seq,
                Some(target_message_id),
                user_ordinal,
                &prompt_text,
            ) {
                if let Some(handle) = self
                    .store
                    .local_sessions
                    .get(thread_id)
                    .filter(|h| h.is_room)
                {
                    let req_id = format!(
                        "remote-room-rw-{}",
                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                    );
                    if !handle.rewind_room(req_id, target_seq) {
                        return Err(DaemonError::Backend(
                            "room host rejected rewind command".to_owned(),
                        ));
                    }
                } else {
                    let rt = self.store.runtime.clone();
                    rt.block_on(
                        qioqio_daemon::room_rewind::rewind_room_session_offline(
                            &session_dir,
                            target_seq,
                        ),
                    )
                    .map_err(|err| DaemonError::Backend(format!("room rewind failed: {err}")))?;
                }
            }
        } else {
            let had_active_local = self.store.local_sessions.contains_key(thread_id);
            if is_active_work || self.store.is_local_session_busy(thread_id) {
                self.store.sim_generation += 1;
                if let Some(handle) = self.store.local_sessions.get(thread_id) {
                    handle.cancel();
                }
                if is_active && let Some(bridge) = &self.store.active_harness_bridge {
                    let _ = bridge.cancel_current_turn(None);
                }
            }
            let wait_timeout = if had_active_local {
                std::time::Duration::from_secs(5)
            } else {
                std::time::Duration::from_millis(500)
            };
            let rt = self.store.runtime.clone();
            let dir_clone = session_dir.clone();
            let mid_clone = target_message_id.to_owned();
            let prompt_clone = prompt_text.clone();
            rt.block_on(crate::state::live_turn::rollback_single_session_before_user_message(
                &dir_clone,
                &mid_clone,
                user_ordinal,
                &prompt_clone,
                wait_timeout,
            ))
            .map_err(|err| DaemonError::Backend(format!("session rewind failed: {err}")))?;
        }

        if let Some(items) = self.store.timelines.get_mut(thread_id) {
            items.truncate(msg_idx);
        }
        self.store.invalidate_composer_suggestion(thread_id);
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Idle;
            t.updated_at = local_hhmm_now();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if user_ordinal == 0 {
                t.context_used_tokens = 0;
                t.last_input_tokens = None;
                t.last_turn_input_tokens = None;
            }
            let timeline_slice = self
                .store
                .timelines
                .get(thread_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let _ = self.store.db.commit_thread_and_timeline(t, timeline_slice);
        }
        if !is_room && user_ordinal > 0 {
            self.store.reconcile_thread_projection_from_runtime(thread_id);
        }

        if revert_files
            && let (Some(wd), Some(gref)) = (workdir, checkpoint_git_ref)
        {
            let wd_for_task = wd.clone();
            let rt = self.store.runtime.clone();
            let restore_res = rt
                .block_on(rt.spawn_blocking(move || git_restore_checkpoint(&wd_for_task, &gref)))
                .map_err(|err| DaemonError::Backend(format!("git restore task failed: {err}")))?;
            if let Err(err) = restore_res {
                return Err(DaemonError::Backend(format!(
                    "failed restoring git checkpoint: {err}"
                )));
            }
            if is_active {
                self.refresh_live_git_diff(cx);
            } else {
                let snap = inspect_workspace_git(&wd);
                self.store.apply_git_snapshot(thread_id, snap);
            }
        }

        Ok(())
    }

    pub(super) fn project_remote_thread_summary(
        &self,
        thread_id: &str,
    ) -> DaemonResult<RemoteThreadSummary> {
        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
            return hub
                .bridge
                .thread_summary_sync(thread_id)
                .ok_or_else(|| DaemonError::Backend(format!("failed projecting thread '{thread_id}'")));
        }
        let (tmp_bridge, _rx) = crate::state::remote_bridge::DesktopRemoteBridge::new();
        tmp_bridge.sync_from_store(&self.store);
        tmp_bridge
            .thread_summary_sync(thread_id)
            .ok_or_else(|| DaemonError::Backend(format!("failed projecting thread '{thread_id}'")))
    }
}
