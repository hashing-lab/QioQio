//! Asynchronous true rollback (`confirm_pending_undo`) orchestration across single sessions
//! (Native, ACP, Remote SSH) and Multi-Agent Rooms (live Room Host & offline fallback).

use super::*;

impl AppState {
    /// Confirms and executes a true backend + UI + SQLite rollback for the pending Undo dialog,
    /// restoring the prompt + attachments to the composer and optionally restoring tracked Git
    /// files back to the pre-turn checkpoint.
    pub fn confirm_pending_undo(&mut self, cx: &mut Context<Self>) -> Option<RevertedPrompt> {
        let pending = self.store.pending_undo_confirm.take()?;
        let tid = pending.thread_id.clone();
        if self.store.rewind_in_flight.contains(&tid) {
            return None;
        }
        if self.store.active_thread_id.as_deref() != Some(tid.as_str()) {
            self.store.select_thread(&tid);
        }
        let Some((user_ordinal, prompt_text, is_room)) =
            self.store.undo_target_metadata(&tid, &pending.msg_id)
        else {
            cx.notify();
            return None;
        };

        let session_dir = self.store.thread_session_dir(&tid);
        let remote_ssh_target = self.store.remote_ssh_target_for_thread(&tid);
        let has_live_room_host = is_room
            && self
                .store
                .local_sessions
                .get(&tid)
                .is_some_and(|h| h.is_room);
        let has_room_feed = is_room && session_dir.join("room_feed.jsonl").is_file();
        let has_single_events = !is_room && session_dir.join("events.jsonl").is_file();
        let has_active_single_local = !is_room && self.store.local_sessions.contains_key(&tid);

        // Fast synchronous path for in-memory mock/preset threads (or threads with zero persisted
        // backend history yet): preserves instant deterministic UI test behavior while still
        // committing atomically to SQLite.
        let needs_async_backend = remote_ssh_target.is_some()
            || has_live_room_host
            || has_room_feed
            || has_single_events
            || has_active_single_local;
        if !needs_async_backend {
            let reverted = self.store.revert_thread_to_user_message(&pending.msg_id);
            if reverted.is_some() {
                self.store.pending_restored_composer_prompt = None;
                if pending.revert_files
                    && let (Some(turn_idx), Some(git_ref)) =
                        (pending.checkpoint_turn, pending.checkpoint_git_ref)
                {
                    self.restore_checkpoint_live(turn_idx, git_ref, cx);
                }
            }
            cx.notify();
            return reverted;
        }

        self.store.rewind_in_flight.insert(tid.clone());
        if is_room {
            self.confirm_room_undo(
                pending,
                session_dir,
                remote_ssh_target.is_some(),
                user_ordinal,
                prompt_text,
                cx,
            )
        } else {
            self.confirm_single_session_undo(
                pending,
                session_dir,
                remote_ssh_target,
                has_active_single_local,
                user_ordinal,
                prompt_text,
                cx,
            );
            None
        }
    }

    fn confirm_room_undo(
        &mut self,
        pending: PendingUndoConfirm,
        session_dir: PathBuf,
        is_remote_ssh: bool,
        user_ordinal: usize,
        prompt_text: String,
        cx: &mut Context<Self>,
    ) -> Option<RevertedPrompt> {
        let tid = pending.thread_id;
        let msg_id = pending.msg_id;
        let revert_files = pending.revert_files;
        let checkpoint_turn = pending.checkpoint_turn;
        let checkpoint_git_ref = pending.checkpoint_git_ref;

        let feed_path = session_dir.join("room_feed.jsonl");
        let cached_seq = self
            .store
            .room_msg_feed_seqs
            .get(&(tid.clone(), msg_id.clone()))
            .copied();
        let target_seq = qioqio_daemon::room_rewind::resolve_room_feed_target_seq(
            &feed_path,
            cached_seq,
            Some(&msg_id),
            user_ordinal,
            &prompt_text,
        );

        let Some(target_seq) = target_seq else {
            if is_remote_ssh || feed_path.is_file() {
                self.store.rewind_in_flight.remove(&tid);
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(locale, "Room rewind failed", "群聊撤回失败"),
                    Some(
                        crate::i18n::tr(
                            locale,
                            "Could not locate this message in the room feed log.",
                            "无法在群聊历史日志中定位该消息。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
                return None;
            }
            // Message was never appended to `room_feed.jsonl`; commit projection immediately.
            self.store.rewind_in_flight.remove(&tid);
            let reverted = self.store.commit_reverted_thread_projection(
                &tid,
                &msg_id,
                user_ordinal == 0,
            );
            if reverted.is_some() {
                self.store.pending_restored_composer_prompt = None;
                if revert_files
                    && let (Some(turn_idx), Some(git_ref)) = (checkpoint_turn, checkpoint_git_ref)
                {
                    self.restore_checkpoint_live(turn_idx, git_ref, cx);
                }
            }
            cx.notify();
            return reverted;
        };

        let weak = cx.entity().downgrade();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let mut live_req_id: Option<String> = None;

        if let Some(handle) = self.store.local_sessions.get(&tid).filter(|h| h.is_room) {
            let req_id = format!("room-rw-{}", &Uuid::new_v4().simple().to_string()[..8]);
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.store
                .pending_room_rewinds
                .insert(req_id.clone(), (tid.clone(), tx));
            if !handle.rewind_room(req_id.clone(), target_seq) {
                self.store.pending_room_rewinds.remove(&req_id);
                self.store.rewind_in_flight.remove(&tid);
                self.store.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(
                        self.store.active_locale(),
                        "Room rewind failed",
                        "群聊撤回失败",
                    ),
                    Some("Room host input channel closed".to_owned()),
                );
                cx.notify();
                return None;
            }
            live_req_id = Some(req_id);
            let rt = self.store.runtime.clone();
            rt.spawn(async move {
                let res =
                    match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
                        Ok(Ok(inner)) => inner,
                        Ok(Err(_)) => Err("Room host closed before confirming rewind".to_owned()),
                        Err(_) => Err("Timed out waiting for room rewind confirmation".to_owned()),
                    };
                let _ = done_tx.send(res);
            });
        } else if is_remote_ssh {
            self.store.rewind_in_flight.remove(&tid);
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Error,
                crate::i18n::tr(locale, "Room rewind failed", "群聊撤回失败"),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Rewinding a Remote SSH room requires an active room session.",
                        "远程 SSH 群聊撤回需要当前房间会话处于连接状态。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return None;
        } else {
            let rt = self.store.runtime.clone();
            rt.spawn(async move {
                let res = qioqio_daemon::room_rewind::rewind_room_session_offline(
                    &session_dir,
                    target_seq,
                )
                .await;
                let _ = done_tx.send(res);
            });
        }

        cx.spawn(async move |_, cx| {
            let Ok(res) = done_rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(ref rid) = live_req_id {
                        this.store.pending_room_rewinds.remove(rid);
                    }
                    this.store.rewind_in_flight.remove(&tid);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if let Some(ref rid) = live_req_id {
                    this.store.pending_room_rewinds.remove(rid);
                }
                this.store.rewind_in_flight.remove(&tid);
                match res {
                    Ok((latest_seq, _rewound_members)) => {
                        this.store
                            .room_msg_feed_seqs
                            .retain(|(rt_tid, _), seq| rt_tid != &tid || *seq <= latest_seq);
                        let reverted = this.store.commit_reverted_thread_projection(
                            &tid,
                            &msg_id,
                            latest_seq == 0,
                        );
                        if reverted.is_some()
                            && revert_files
                            && let (Some(turn_idx), Some(git_ref)) =
                                (checkpoint_turn, checkpoint_git_ref)
                        {
                            this.restore_checkpoint_live(turn_idx, git_ref, cx);
                        }
                    }
                    Err(err) => {
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Error,
                            crate::i18n::tr(locale, "Room rewind failed", "群聊撤回失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm_single_session_undo(
        &mut self,
        pending: PendingUndoConfirm,
        session_dir: PathBuf,
        remote_ssh_target: Option<(String, String)>,
        has_active_single_local: bool,
        user_ordinal: usize,
        prompt_text: String,
        cx: &mut Context<Self>,
    ) {
        let tid = pending.thread_id;
        let msg_id = pending.msg_id;
        let revert_files = pending.revert_files;
        let checkpoint_turn = pending.checkpoint_turn;
        let checkpoint_git_ref = pending.checkpoint_git_ref;

        self.store.sim_generation += 1;
        if let Some(handle) = self.store.local_sessions.get(&tid) {
            handle.cancel();
        }
        if self.store.active_thread_id.as_deref() == Some(tid.as_str())
            && let Some(bridge) = &self.store.active_harness_bridge
        {
            let _ = bridge.cancel_current_turn(None);
        }

        if let Some((host_spec, _remote_wd)) = remote_ssh_target {
            self.confirm_remote_ssh_single_undo(tid, msg_id, host_spec, user_ordinal, cx);
            return;
        }

        let wait_timeout = if has_active_single_local {
            std::time::Duration::from_secs(5)
        } else {
            std::time::Duration::from_millis(500)
        };
        let rt = self.store.runtime.clone();
        let msg_id_bg = msg_id.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = rollback_single_session_before_user_message(
                &session_dir,
                &msg_id_bg,
                user_ordinal,
                &prompt_text,
                wait_timeout,
            )
            .await;
            let _ = done_tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = done_rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    this.store.rewind_in_flight.remove(&tid);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.rewind_in_flight.remove(&tid);
                match res {
                    Ok(resolved_head) => {
                        let reset_zero = matches!(resolved_head, Some(None)) || user_ordinal == 0;
                        let reverted = this.store.commit_reverted_thread_projection(
                            &tid,
                            &msg_id,
                            reset_zero,
                        );
                        if reverted.is_some() {
                            if !reset_zero {
                                this.store.reconcile_thread_projection_from_runtime(&tid);
                            }
                            if revert_files
                                && let (Some(turn_idx), Some(git_ref)) =
                                    (checkpoint_turn, checkpoint_git_ref)
                            {
                                this.restore_checkpoint_live(turn_idx, git_ref, cx);
                            }
                        }
                    }
                    Err(err) => {
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Error,
                            crate::i18n::tr(locale, "Could not rewind session", "撤回对话失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_remote_ssh_single_undo(
        &mut self,
        tid: String,
        msg_id: String,
        host_spec: String,
        user_ordinal: usize,
        cx: &mut Context<Self>,
    ) {
        let params = self.remote_connect_params(&host_spec);
        let cached_events = self
            .store
            .remote_session_events
            .get(&tid)
            .cloned()
            .unwrap_or_default();
        let target_remote_event = cached_events
            .iter()
            .filter(|ev| ev.kind == "user")
            .nth(user_ordinal)
            .map(|ev| {
                ev.parent_id
                    .clone()
                    .unwrap_or_else(|| "__session_start__".to_owned())
            });
        let rt = self.store.runtime.clone();
        let tid_bg = tid.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res: Result<bool, String> = match target_remote_event {
                None => Ok(user_ordinal == 0),
                Some(target_ev) => {
                    let reset_zero = target_ev == "__session_start__";
                    match crate::state::app_state::remote_ssh_ops::connect_or_reuse_remote_client(
                        params,
                    )
                    .await
                    {
                        Ok((_key, client, _info)) => match client
                            .control_request(qioqio_daemon::RemoteControlRequest::RewindSession {
                                thread_id: tid_bg,
                                event_id: target_ev,
                            })
                            .await
                        {
                            Ok(qioqio_daemon::RemoteControlResponse::SessionRewound { .. }) => {
                                Ok(reset_zero)
                            }
                            Ok(qioqio_daemon::RemoteControlResponse::Error { message, .. }) => {
                                Err(message)
                            }
                            Ok(_) => Err("unexpected RewindSession response".to_owned()),
                            Err(err) => Err(err.to_string()),
                        },
                        Err(err) => Err(err),
                    }
                }
            };
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    this.store.rewind_in_flight.remove(&tid);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.rewind_in_flight.remove(&tid);
                match res {
                    Ok(reset_zero) => {
                        let _ =
                            this.store
                                .commit_reverted_thread_projection(&tid, &msg_id, reset_zero);
                        this.sync_remote_thread_artifacts(tid.clone(), cx);
                    }
                    Err(err) => {
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Error,
                            crate::i18n::tr(locale, "Could not rewind session", "撤回对话失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
