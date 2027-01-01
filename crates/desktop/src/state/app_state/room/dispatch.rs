//! Room message dispatch, non-blocking steer, cancellation, and lazy Room Host spawning.

use super::mentions::{format_context_chip_header, task_label_slug};
use super::RoomDispatchPlan;
use super::super::*;

impl DesktopStore {
    pub fn submit_room_member_steer(
        &mut self,
        thread_id: &str,
        member_id: &str,
        prompt_override: Option<&str>,
    ) -> bool {
        let prompt = prompt_override
            .map(str::trim)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.room_member_runtime
                    .get(&(thread_id.to_owned(), member_id.to_owned()))
                    .map(|v| v.draft_steer.trim().to_owned())
                    .unwrap_or_default()
            });
        if prompt.is_empty() {
            return false;
        }
        let steer_id = format!("steer-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.steer_room_member_ex(member_id, &prompt, Some(steer_id.clone()), true));
        if sent {
            let view = self
                .room_member_runtime
                .entry((thread_id.to_owned(), member_id.to_owned()))
                .or_default();
            view.draft_steer.clear();
            view.private_turns.push(MemberPrivateTurn {
                id: steer_id.clone(),
                request_id: steer_id,
                user_prompt: prompt,
                is_steer_note: true,
                timestamp: local_hhmm_now(),
                ..Default::default()
            });
            if view.private_turns.len() > 64 {
                let drop_n = view.private_turns.len() - 64;
                view.private_turns.drain(..drop_n);
            }
            self.persist_room_member_private_turns(thread_id, member_id);
        }
        sent
    }

    pub fn cancel_room_member(&mut self, thread_id: &str, member_id: &str) -> bool {
        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.cancel_room_member(member_id));
        self.resolve_and_close_room_approvals(thread_id, Some(member_id));
        self.finalize_member_active_turns(thread_id, member_id, ToolStatus::Cancelled);
        if let Some(view) = self
            .room_member_runtime
            .get_mut(&(thread_id.to_owned(), member_id.to_owned()))
        {
            view.state = RoomMemberState::Idle;
            view.active_tool = None;
            view.active_turn_id = None;
        }
        self.refresh_room_aggregate_status(thread_id);
        sent
    }

    pub fn reset_room_member(&mut self, thread_id: &str, member_id: &str) -> bool {
        let handle_label = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|c| c.participant(member_id))
            .map(|p| format!("@{}", p.handle))
            .unwrap_or_else(|| member_id.to_owned());

        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.reset_room_member(member_id));

        let mut cleared_offline = false;
        if !sent {
            let safe: String = member_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let member_dir = self.thread_session_dir(thread_id).join("members").join(safe);
            if member_dir.is_dir() {
                if let Err(err) = std::fs::remove_dir_all(&member_dir) {
                    tracing::warn!(%err, path = %member_dir.display(), "failed offline room member reset");
                } else {
                    cleared_offline = true;
                }
            } else {
                cleared_offline = true;
            }
        }

        self.resolve_and_close_room_approvals(thread_id, Some(member_id));
        self.finalize_member_active_turns(thread_id, member_id, ToolStatus::Cancelled);
        if let Some(view) = self
            .room_member_runtime
            .get_mut(&(thread_id.to_owned(), member_id.to_owned()))
        {
            view.state = RoomMemberState::Idle;
            view.active_tool = None;
            view.active_turn_id = None;
            view.recent_tools.clear();
            view.private_turns.clear();
        }
        let _ = self
            .db
            .delete_room_private_turns_for_member(thread_id, member_id);
        self.refresh_room_aggregate_status(thread_id);

        if sent || cleared_offline {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Info,
                tr(locale, "Member session reset", "已重置成员上下文"),
                Some(handle_label),
            );
            true
        } else {
            false
        }
    }

    pub fn close_room_session(&mut self, thread_id: &str) {
        if let Some(handle) = self.local_sessions.get(thread_id)
            && handle.is_room
        {
            handle.close_room();
        }
    }

    /// Prepares and routes a Room user message without blocking on busy sibling members.
    ///
    /// - Routes strictly to the recipient(s) explicitly selected in the composer target selector
    ///   (`RoomConfig::selected_targets`, either one member or `@all`). Inline `@handle` mentions
    ///   in `raw_text` stay prompt content so users can instruct the active agent to delegate work.
    /// - Single target currently busy (`is_active_work`) with a live Room Host -> non-blocking
    ///   `RoomSteer`.
    /// - Idle targets -> appends `UserMessage` with `target_member_handles`, resets
    ///   `room_next_isolation` to `Shared`, and sends `RoomSend` immediately if the Room Host is
    ///   already live, or returns [`RoomDispatchPlan::StartHostAndSend`] for lazy spawning.
    pub fn prepare_room_message(
        &mut self,
        thread_id: &str,
        raw_text: &str,
    ) -> Option<RoomDispatchPlan> {
        self.prepare_room_message_with_options(thread_id, raw_text, None, None)
    }

    pub(in super::super) fn prepare_room_message_with_options(
        &mut self,
        thread_id: &str,
        raw_text: &str,
        chips_override: Option<Vec<ContextChip>>,
        target_member_ids_override: Option<&[String]>,
    ) -> Option<RoomDispatchPlan> {
        let from_remote = chips_override.is_some() || target_member_ids_override.is_some();
        if let Some(detail) = self.workspace_storage_error.clone() {
            if !from_remote {
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        self.active_locale(),
                        "Workspace storage unavailable; message not sent",
                        "工作区存储不可用，消息未发送",
                    ),
                    Some(detail),
                );
            }
            return None;
        }
        if self.rewind_in_flight.contains(thread_id) {
            if !from_remote {
                self.push_toast(
                    ToastLevel::Info,
                    tr(
                        self.active_locale(),
                        "Rewind in progress; please wait a moment",
                        "正在撤回上下文，请稍候再发送",
                    ),
                    None,
                );
            }
            return None;
        }
        let text = raw_text.trim();
        let has_chips = chips_override
            .as_ref()
            .map_or(!self.composer_chips.is_empty(), |c| !c.is_empty());
        if text.is_empty() && !has_chips {
            return None;
        }
        let (target_ids, target_handles): (Vec<String>, Vec<String>) = {
            let cfg = self
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .and_then(|t| t.room_config.as_ref())?;
            let selected: Vec<&RoomParticipant> = match target_member_ids_override {
                Some(override_ids) if !override_ids.is_empty() => {
                    if override_ids.iter().any(|raw| {
                        let clean = raw.trim().trim_start_matches('@');
                        clean.eq_ignore_ascii_case("all") || clean.eq_ignore_ascii_case("everyone")
                    }) {
                        cfg.participants.iter().collect()
                    } else {
                        let mut resolved = Vec::new();
                        for raw in override_ids {
                            let clean = raw.trim().trim_start_matches('@');
                            if let Some(member) = cfg.participants.iter().find(|p| {
                                p.id == raw.trim()
                                    || p.id == clean
                                    || p.handle.eq_ignore_ascii_case(clean)
                            }) && !resolved.iter().any(|m: &&RoomParticipant| m.id == member.id)
                            {
                                resolved.push(member);
                            }
                        }
                        resolved
                    }
                }
                _ => cfg.selected_targets(),
            };
            if selected.is_empty() {
                return None;
            }
            selected
                .into_iter()
                .map(|m| (m.id.clone(), m.handle.clone()))
                .unzip()
        };

        if !from_remote {
            self.prompt_history_cursor = None;
            self.prompt_history_draft = None;
            if !text.is_empty() && self.prompt_history.last().map(String::as_str) != Some(text) {
                self.prompt_history.push(text.to_owned());
                if self.prompt_history.len() > 50 {
                    self.prompt_history.remove(0);
                }
            }
        }

        let has_live_host = self.has_live_room_session(thread_id);
        let is_member_busy = |mid: &str| {
            has_live_host
                && self
                    .room_member_runtime
                    .get(&(thread_id.to_owned(), mid.to_owned()))
                    .is_some_and(|v| {
                        v.is_active_work()
                            || matches!(
                                v.state,
                                RoomMemberState::PendingApproval | RoomMemberState::WaitingUserInput
                            )
                    })
        };

        // Partition into idle vs busy targets so busy siblings never block idle targets,
        // while ALL selected targets receive the message (idle via `RoomSend`, busy via `RoomSteer`).
        let mut all_target_ids = Vec::with_capacity(target_ids.len());
        let mut all_target_handles = Vec::with_capacity(target_handles.len());
        let mut idle_ids = Vec::new();
        let mut busy_targets = Vec::new();
        for (mid, handle) in target_ids.into_iter().zip(target_handles) {
            all_target_ids.push(mid.clone());
            all_target_handles.push(handle.clone());
            if is_member_busy(&mid) {
                busy_targets.push((mid, handle));
            } else {
                idle_ids.push(mid);
            }
        }

        let chips = match chips_override {
            Some(c) => c,
            None => std::mem::take(&mut self.composer_chips),
        };
        let retry_chips = chips.clone();
        let prompt_for_agent = format!("{}{}", format_context_chip_header(&chips), text);
        let prev_isolation = self.room_next_isolation;
        let will_send_new_turn = !idle_ids.is_empty() || !has_live_host;
        let isolation = if !from_remote && will_send_new_turn {
            std::mem::replace(&mut self.room_next_isolation, RoomTaskIsolation::Shared)
        } else {
            RoomTaskIsolation::Shared
        };
        let task_label = (isolation == RoomTaskIsolation::Worktree)
            .then(|| task_label_slug(text))
            .flatten();

        if will_send_new_turn
            && isolation == RoomTaskIsolation::Shared
            && self.remote_ssh_target_for_thread(thread_id).is_none()
            && let Some(wd) = self.workdir_for_thread(thread_id)
        {
            self.maybe_insert_auto_checkpoint(thread_id, &wd, 0);
        }

        let busy_active_turn_ids: Vec<String> = busy_targets
            .iter()
            .filter_map(|(mid, _)| {
                self.room_member_runtime
                    .get(&(thread_id.to_owned(), mid.clone()))
                    .and_then(|v| v.active_turn_id.clone())
            })
            .collect();

        let msg_id = format!("u-{}", &Uuid::new_v4().to_string()[..8]);
        let user_msg = TimelineItem::UserMessage {
            id: msg_id.clone(),
            text: text.to_owned(),
            chips,
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            target_member_handles: all_target_handles,
        };
        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        let previous_len = timeline.len();
        let previous_timeline = (!busy_active_turn_ids.is_empty()).then(|| timeline.clone());
        split_steered_turns_and_append_user_message(
            timeline,
            &busy_active_turn_ids,
            user_msg,
        );

        let is_background_remote =
            from_remote && self.active_thread_id.as_deref() != Some(thread_id);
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
            if is_background_remote {
                t.unread = true;
            }
            t.updated_at = "now".to_owned();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) = self.db.commit_thread_and_timeline(t, timeline) {
                *t = previous_thread;
                if let Some(prev) = previous_timeline {
                    *timeline = prev;
                } else {
                    timeline.truncate(previous_len);
                }
                if !from_remote {
                    self.composer_chips = retry_chips;
                    self.room_next_isolation = prev_isolation;
                    self.push_toast(
                        ToastLevel::Error,
                        "Message not sent: could not save the turn",
                        Some(err.to_string()),
                    );
                }
                return None;
            }
        } else {
            if let Some(prev) = previous_timeline {
                *timeline = prev;
            } else {
                timeline.truncate(previous_len);
            }
            if !from_remote {
                self.composer_chips = retry_chips;
                self.room_next_isolation = prev_isolation;
            }
            return None;
        }

        if !from_remote && self.active_thread_id.as_deref() == Some(thread_id) {
            self.pending_scroll_to_bottom = true;
            self.timeline_scrolled_up = false;
        }
        // Reuse `msg_id` as `RoomSend.request_id` / `RoomSteer.request_id` so `room_feed.jsonl`
        // entries anchor 1:1 to `TimelineItem::UserMessage::id` without adding schema fields.
        let request_id = msg_id;

        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            let mut failed_targets = Vec::new();
            if !idle_ids.is_empty() {
                if handle.send_room_message(
                    request_id.clone(),
                    prompt_for_agent.clone(),
                    idle_ids.clone(),
                    isolation,
                    task_label.clone(),
                ) {
                    for mid in &idle_ids {
                        let view = self
                            .room_member_runtime
                            .entry((thread_id.to_owned(), mid.clone()))
                            .or_default();
                        if matches!(view.state, RoomMemberState::Idle | RoomMemberState::Error) {
                            view.state = RoomMemberState::Thinking;
                        }
                    }
                } else {
                    failed_targets.extend(idle_ids.iter().cloned());
                }
            }
            for (mid, _) in &busy_targets {
                if !handle.steer_room_member_ex(
                    mid,
                    &prompt_for_agent,
                    Some(request_id.clone()),
                    false,
                ) {
                    failed_targets.push(mid.clone());
                }
            }
            if failed_targets.is_empty() {
                self.refresh_room_aggregate_status(thread_id);
                return Some(RoomDispatchPlan::Dispatched);
            }
            return Some(RoomDispatchPlan::StartHostAndSend {
                thread_id: thread_id.to_owned(),
                request_id,
                prompt: prompt_for_agent,
                target_member_ids: failed_targets,
                isolation,
                task_label,
                private: false,
            });
        }

        Some(RoomDispatchPlan::StartHostAndSend {
            thread_id: thread_id.to_owned(),
            request_id,
            prompt: prompt_for_agent,
            target_member_ids: all_target_ids,
            isolation,
            task_label,
            private: false,
        })
    }

    /// Prepares a private direct-message turn to a single Room member from the Right Dock
    /// Member Inspector. Does NOT append to the shared public timeline or `room_feed.jsonl`.
    pub fn prepare_room_private_message(
        &mut self,
        thread_id: &str,
        member_id: &str,
        raw_text: &str,
    ) -> Option<RoomDispatchPlan> {
        if self.rewind_in_flight.contains(thread_id) {
            self.push_toast(
                ToastLevel::Info,
                tr(
                    self.active_locale(),
                    "Rewind in progress; please wait a moment",
                    "正在撤回上下文，请稍候再发送",
                ),
                None,
            );
            return None;
        }
        let text = raw_text.trim();
        if text.is_empty() {
            return None;
        }
        let member_exists = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .is_some_and(|cfg| cfg.participant(member_id).is_some());
        if !member_exists {
            return None;
        }
        let member_model_id = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| {
                let member = t
                    .room_config
                    .as_ref()
                    .and_then(|cfg| cfg.participant(member_id));
                let b = member.map(|m| m.backend).unwrap_or(t.agent_backend);
                member
                    .and_then(|p| p.model_id.clone())
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| {
                        if b == t.agent_backend {
                            t.model_id.clone()
                        } else {
                            String::new()
                        }
                    })
            })
            .unwrap_or_default();
        let request_id = format!("room-dm-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let pending_id = format!("pending-{request_id}");
        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id.to_owned()))
            .or_default();
        view.draft_steer.clear();
        let member_busy = view.is_active_work()
            || matches!(
                view.state,
                RoomMemberState::PendingApproval | RoomMemberState::WaitingUserInput
            );
        if !member_busy {
            view.state = RoomMemberState::Thinking;
            view.active_tool = None;
        }
        view.private_turns.push(MemberPrivateTurn {
            id: pending_id,
            request_id: request_id.clone(),
            user_prompt: text.to_owned(),
            model_id: member_model_id,
            is_streaming: true,
            timestamp: local_hhmm_now(),
            ..Default::default()
        });
        if view.private_turns.len() > 64 {
            let drop_n = view.private_turns.len() - 64;
            view.private_turns.drain(..drop_n);
        }
        self.persist_room_member_private_turns(thread_id, member_id);

        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room)
            && handle.send_room_message_ex(
                request_id.clone(),
                text.to_owned(),
                vec![member_id.to_owned()],
                RoomTaskIsolation::Shared,
                None,
                true,
            )
        {
            self.refresh_room_aggregate_status(thread_id);
            return Some(RoomDispatchPlan::Dispatched);
        }

        Some(RoomDispatchPlan::StartHostAndSend {
            thread_id: thread_id.to_owned(),
            request_id,
            prompt: text.to_owned(),
            target_member_ids: vec![member_id.to_owned()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: true,
        })
    }

    pub(super) fn rollback_failed_room_dispatch(
        &mut self,
        thread_id: &str,
        request_id: &str,
        target_member_ids: &[String],
        private: bool,
    ) {
        if private {
            for mid in target_member_ids {
                if let Some(view) = self
                    .room_member_runtime
                    .get_mut(&(thread_id.to_owned(), mid.clone()))
                {
                    view.private_turns.retain(|t| t.request_id != request_id);
                    if view.active_turn_id.is_none() && view.state == RoomMemberState::Thinking {
                        view.state = RoomMemberState::Idle;
                    }
                }
                self.persist_room_member_private_turns(thread_id, mid);
            }
        }
        self.refresh_room_aggregate_status(thread_id);
    }

    fn collect_room_host_extra_env(&self, thread_id: &str) -> Vec<(String, String)> {
        let mut extra_env = self.live_turn_env_overrides.clone();
        if !extra_env.iter().any(|(k, _)| k == "QIOQIO_LANG") {
            extra_env.push((
                "QIOQIO_LANG".to_owned(),
                self.active_locale().tag().to_owned(),
            ));
        }
        if !extra_env
            .iter()
            .any(|(k, _)| k == "QIOQIO_SCENARIO_CAPABILITIES_JSON")
            && let Some(json) = self.config.scenario_capabilities_env_json()
        {
            extra_env.push(("QIOQIO_SCENARIO_CAPABILITIES_JSON".to_owned(), json));
        }
        // Inject BOTH Anthropic and OpenAI loopback Gateway proxy pairs whenever qioqiod has a
        // valid control token and no explicit direct API keys were supplied. This ensures
        // multi-provider Native rooms and hot-added Native members authenticate cleanly without
        // leaking a process-global `QIOQIO_CONTEXT_WINDOW` (which travels per-member on
        // `RoomMemberSpec::context_window`). Antigravity stays strictly `acp:antigravity`.
        let has_explicit_direct_key = self.live_turn_env_overrides.iter().any(|(k, v)| {
            !v.trim().is_empty()
                && matches!(
                    k.as_str(),
                    "OPENROUTER_API_KEY"
                        | "OPENAI_API_KEY"
                        | "ANTHROPIC_API_KEY"
                        | "ANTHROPIC_AUTH_TOKEN"
                        | "DEEPSEEK_API_KEY"
                        | "GEMINI_API_KEY"
                        | "ZHIPU_API_KEY"
                )
        });
        if let Some(gw) = self.http_client.gateway_config() {
            let base = gw.base_url.trim().trim_end_matches('/').to_owned();
            if !has_explicit_direct_key
                && let Some(token) = gw
                    .bearer_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
            {
                let gateway_pairs = [
                    ("ANTHROPIC_BASE_URL", base.clone()),
                    ("ANTHROPIC_API_KEY", token.to_owned()),
                    ("OPENAI_BASE_URL", format!("{base}/v1")),
                    ("OPENAI_API_KEY", token.to_owned()),
                ];
                for (k, v) in gateway_pairs {
                    if !extra_env.iter().any(|(ek, _)| ek == k) {
                        extra_env.push((k.to_owned(), v));
                    }
                }
            }
            extra_env.push(("QIOQIO_GATEWAY_CONTROL_URL".to_owned(), gw.base_url.clone()));
            extra_env.push(("QIOQIO_GATEWAY_BASE_URL".to_owned(), gw.base_url));
            if let Some(tok) = gw.bearer_token {
                extra_env.push(("QIOQIO_GATEWAY_TOKEN".to_owned(), tok));
            }
        }
        extra_env.extend(self.collect_web_research_env_vars());
        let room_project = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| self.projects.iter().find(|p| p.id == t.project_id));
        let asset_proj_root = room_project
            .filter(|p| !p.is_remote())
            .and_then(|p| crate::infra::git::resolve_existing_dir(&p.root_path));
        let asset_proj_id = room_project.map(|p| p.id.as_str());
        extra_env.extend(
            self.collect_asset_space_env_vars(asset_proj_root.as_deref(), asset_proj_id),
        );
        extra_env
    }
}

impl AppState {
    /// Submits a message inside a multi-agent Room thread: never blocks on busy sibling members,
    /// routes single-busy-target prompts as `RoomSteer`, and lazily spawns the persistent Room
    /// Host subprocess when needed.
    pub fn submit_room_message(&mut self, raw_text: String, cx: &mut Context<Self>) {
        let Some(thread_id) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(plan) = self.store.prepare_room_message(&thread_id, &raw_text) else {
            cx.notify();
            return;
        };
        self.execute_room_dispatch_plan(plan, cx);
    }

    /// Submits a private DM directly to a single Room member from the Right Dock Inspector
    /// without posting the prompt or reply to the shared public timeline.
    /// Returns `true` when the private turn was dispatched (or Room Host launched), or `false`
    /// if dispatch could not proceed and rolled back so the caller can preserve the user's draft.
    pub fn submit_room_private_message(
        &mut self,
        thread_id: String,
        member_id: String,
        raw_text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(plan) =
            self.store
                .prepare_room_private_message(&thread_id, &member_id, &raw_text)
        else {
            cx.notify();
            return false;
        };
        self.execute_room_dispatch_plan(plan, cx)
    }

    pub(in super::super) fn execute_room_dispatch_plan(
        &mut self,
        plan: RoomDispatchPlan,
        cx: &mut Context<Self>,
    ) -> bool {
        match plan {
            RoomDispatchPlan::Dispatched => {
                cx.notify();
                true
            }
            RoomDispatchPlan::StartHostAndSend {
                thread_id,
                request_id,
                prompt,
                target_member_ids,
                isolation,
                task_label,
                private,
            } => {
                let remote_ssh_pair = self.store.remote_ssh_target_for_thread(&thread_id);
                let use_mock_only = self.store.config.use_in_memory_db
                    && std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_err();
                let harness_bin = if remote_ssh_pair.is_some() {
                    PathBuf::new()
                } else {
                    let bin = if use_mock_only {
                        None
                    } else {
                        self.store
                            .resolved_harness_bin_override
                            .clone()
                            .filter(|p| p.is_file())
                            .or_else(find_qioqio_harness_bin)
                    };
                    let Some(harness_bin) = bin else {
                        self.store.rollback_failed_room_dispatch(
                            &thread_id,
                            &request_id,
                            &target_member_ids,
                            private,
                        );
                        self.store.push_toast(
                            ToastLevel::Warning,
                            tr(
                                self.store.active_locale(),
                                "Local Harness is unavailable for multi-agent Room",
                                "本地 Harness 不可用，无法启动多智能体房间",
                            ),
                            None,
                        );
                        cx.notify();
                        return false;
                    };
                    harness_bin
                };

                let target_thread = self
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .cloned();
                let remote_ssh = remote_ssh_pair
                    .map(|(host_spec, remote_wd)| self.build_remote_ssh_turn_target(host_spec, remote_wd, cx));
                let workdir = if let Some(ref remote) = remote_ssh {
                    PathBuf::from(&remote.remote_workdir)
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

                let work_mode = target_thread
                    .as_ref()
                    .map(|t| t.work_mode)
                    .unwrap_or(self.store.config.default_work_mode);
                let scenario_id = target_thread.as_ref().and_then(|t| t.scenario_id.clone());
                let default_target_member_id = target_thread
                    .as_ref()
                    .and_then(|t| t.room_config.as_ref())
                    .and_then(RoomConfig::default_target)
                    .map(|p| p.id.clone());
                let members = self.store.room_wire_specs(&thread_id);
                let session_dir = self.store.thread_session_dir(&thread_id);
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
                let extra_env = self.store.collect_room_host_extra_env(&thread_id);
                let room_op_id = format!("room-host-{}", &Uuid::new_v4().simple().to_string()[..8]);
                let req = LiveTurnRequest {
                    harness_bin,
                    workdir,
                    thread_id: thread_id.clone(),
                    turn_id: room_op_id,
                    prompt: String::new(),
                    client_msg_id: None,
                    provider: None,
                    model_id: None,
                    effort: None,
                    executor: None,
                    scenario_id,
                    session_dir: Some(session_dir),
                    profile_overlays,
                    mock_script: None,
                    adaptive_plugins: self.store.config.adaptive_plugin_routing,
                    extra_env,
                    remote_ssh,
                };
                let (handle, mut rx) = crate::state::live_turn::spawn_room_session(
                    &self.store.runtime,
                    req,
                    work_mode,
                    members,
                    default_target_member_id,
                );
                let sent = handle.send_room_message_ex(
                    request_id,
                    prompt,
                    target_member_ids.clone(),
                    isolation,
                    task_label,
                    private,
                );
                self.store.local_sessions.insert(thread_id.clone(), handle);
                if sent {
                    for mid in &target_member_ids {
                        let view = self
                            .store
                            .room_member_runtime
                            .entry((thread_id.clone(), mid.clone()))
                            .or_default();
                        if view.state == RoomMemberState::Idle {
                            view.state = RoomMemberState::Thinking;
                        }
                    }
                    self.store.refresh_room_aggregate_status(&thread_id);
                }
                cx.notify();

                let room_tid = thread_id.clone();
                let room_op_id = self
                    .store
                    .local_sessions
                    .get(&thread_id)
                    .map(|h| h.turn_id.clone())
                    .unwrap_or_else(|| format!("room-{thread_id}"));
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    while let Some(ev) = rx.recv().await {
                        let (refresh_diff, public_ok_done, schedule_updated, live_view_updated, loopback_hint) =
                            match &ev {
                                LiveTurnEvent::LocalOutput {
                                    output:
                                        qioqio_daemon::local_session::LocalSessionOutput::RoomMemberTurnFinished {
                                            private,
                                            error,
                                            ..
                                        },
                                    ..
                                } => (true, !*private && error.is_none(), false, false, None),
                                LiveTurnEvent::ScheduleUpdated { .. } => {
                                    (false, false, true, false, None)
                                }
                                LiveTurnEvent::LiveViewUpdated { .. } => {
                                    (false, false, false, true, None)
                                }
                                LiveTurnEvent::MarkdownChunk { chunk, .. } => (
                                    false,
                                    false,
                                    false,
                                    false,
                                    crate::state::app_state::live_views::has_loopback_url_hint(chunk)
                                        .then(|| chunk.clone()),
                                ),
                                LiveTurnEvent::ToolUpdate { entry, .. } => {
                                    let candidate = format!("{}\n{}", entry.summary, entry.detail_output);
                                    (
                                        false,
                                        false,
                                        false,
                                        false,
                                        crate::state::app_state::live_views::has_loopback_url_hint(
                                            &candidate,
                                        )
                                        .then_some(candidate),
                                    )
                                }
                                _ => (false, false, false, false, None),
                            };
                        if weak
                            .update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
                                if schedule_updated {
                                    this.refresh_schedules_from_daemon(cx);
                                }
                                if live_view_updated {
                                    this.probe_active_thread_live_views(false, cx);
                                }
                                if let Some(text) = loopback_hint {
                                    this.maybe_auto_open_loopback_web_preview(&room_tid, &text, cx);
                                }
                                if refresh_diff {
                                    this.refresh_live_git_diff(cx);
                                }
                                if public_ok_done && !this.store.is_any_room_member_busy(&room_tid) {
                                    this.schedule_auto_thread_title(&room_tid, false, cx);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    let _ = weak.update(cx, |this, cx| {
                        this.store.finish_local_session(&room_tid, &room_op_id);
                        cx.notify();
                    });
                })
                .detach();
                sent
            }
        }
    }

    /// Promotes the pending agent switch modal into a 2-member collaborative Room on the same thread.
    pub fn collaborate_pending_agent_switch(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.store.collaborate_pending_agent_switch() {
            self.store.push_toast(
                ToastLevel::Warning,
                "Could not start multi-agent room",
                Some(err),
            );
        }
        cx.notify();
    }
}

/// Inserts a public Room `UserMessage` in chronological order relative to any actively streaming
/// `AssistantTurn`s targeted by a mid-flight `RoomSteer`:
///
/// - If a targeted streaming turn already has visible content (thinking, tools, or markdown), it
///   is finalized and archived in place above the new `UserMessage` (`{turn_id}-pre-steer-*`), and
///   a fresh streaming continuation with the original `turn_id` is placed below the `UserMessage`
///   so all post-steer deltas stream chronologically underneath the user's steer bubble.
/// - If a targeted streaming turn is still completely empty (e.g. just started thinking or steered
///   twice in a row), it is relocated directly below the `UserMessage` without leaving an empty
///   placeholder above it.
fn split_steered_turns_and_append_user_message(
    timeline: &mut Vec<TimelineItem>,
    busy_active_turn_ids: &[String],
    user_msg: TimelineItem,
) {
    if busy_active_turn_ids.is_empty() {
        timeline.push(user_msg);
        return;
    }

    let mut continuations: Vec<TimelineItem> = Vec::new();
    for active_tid in busy_active_turn_ids {
        let Some(pos) = timeline.iter().rposition(|item| {
            matches!(
                item,
                TimelineItem::AssistantTurn {
                    id,
                    is_streaming: true,
                    ..
                } if id == active_tid
            )
        }) else {
            continue;
        };

        let has_visible_content = matches!(
            &timeline[pos],
            TimelineItem::AssistantTurn {
                thinking,
                work_log,
                markdown,
                segments,
                ..
            } if thinking.as_ref().is_some_and(|tb| !tb.text.trim().is_empty())
                || !work_log.is_empty()
                || !markdown.trim().is_empty()
                || !segments.is_empty()
        );

        if !has_visible_content {
            continuations.push(timeline.remove(pos));
            continue;
        }

        if let TimelineItem::AssistantTurn {
            id,
            model_id,
            agent_backend,
            participant,
            task_worktree_id,
            thinking,
            work_log,
            work_log_collapsed,
            segments,
            is_streaming,
            ..
        } = &mut timeline[pos]
        {
            let continuation = TimelineItem::AssistantTurn {
                id: id.clone(),
                model_id: model_id.clone(),
                agent_backend: *agent_backend,
                participant: participant.clone(),
                task_worktree_id: task_worktree_id.clone(),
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
            };
            *id = format!(
                "{active_tid}-pre-steer-{}",
                &Uuid::new_v4().simple().to_string()[..6]
            );
            *is_streaming = false;
            collapse_active_thinking(thinking, segments, None);
            finalize_turn_segments(
                thinking,
                work_log,
                work_log_collapsed,
                segments,
                ToolStatus::Unconfirmed,
            );
            continuations.push(continuation);
        }
    }

    timeline.push(user_msg);
    timeline.extend(continuations);
}
