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
        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.steer_room_member(member_id, &prompt));
        if sent {
            let view = self
                .room_member_runtime
                .entry((thread_id.to_owned(), member_id.to_owned()))
                .or_default();
            view.draft_steer.clear();
            view.private_turns.push(MemberPrivateTurn {
                id: format!("steer-{}", &Uuid::new_v4().simple().to_string()[..8]),
                user_prompt: prompt,
                is_steer_note: true,
                timestamp: local_hhmm_now(),
                ..Default::default()
            });
            if view.private_turns.len() > 64 {
                let drop_n = view.private_turns.len() - 64;
                view.private_turns.drain(..drop_n);
            }
        }
        sent
    }

    pub fn cancel_room_member(&mut self, thread_id: &str, member_id: &str) -> bool {
        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.cancel_room_member(member_id));
        if sent {
            if let Some(view) = self
                .room_member_runtime
                .get_mut(&(thread_id.to_owned(), member_id.to_owned()))
            {
                view.state = RoomMemberState::Idle;
                view.active_tool = None;
                view.active_turn_id = None;
            }
            self.refresh_room_aggregate_status(thread_id);
        }
        sent
    }

    pub fn reset_room_member(&mut self, thread_id: &str, member_id: &str) -> bool {
        let sent = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| h.reset_room_member(member_id));
        if sent {
            if let Some(view) = self
                .room_member_runtime
                .get_mut(&(thread_id.to_owned(), member_id.to_owned()))
            {
                view.state = RoomMemberState::Idle;
                view.active_tool = None;
                view.active_turn_id = None;
                view.recent_tools.clear();
            }
            self.refresh_room_aggregate_status(thread_id);
        }
        sent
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
            return None;
        }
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
        if text.is_empty() && self.composer_chips.is_empty() {
            return None;
        }
        let (target_ids, target_handles): (Vec<String>, Vec<String>) = {
            let cfg = self
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .and_then(|t| t.room_config.as_ref())?;
            let selected = cfg.selected_targets();
            if selected.is_empty() {
                return None;
            }
            selected
                .into_iter()
                .map(|m| (m.id.clone(), m.handle.clone()))
                .unzip()
        };

        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;
        if !text.is_empty() && self.prompt_history.last().map(String::as_str) != Some(text) {
            self.prompt_history.push(text.to_owned());
            if self.prompt_history.len() > 50 {
                self.prompt_history.remove(0);
            }
        }

        let has_live_host = self.has_live_room_session(thread_id);
        let is_member_busy = |mid: &str| {
            has_live_host
                && self
                    .room_member_runtime
                    .get(&(thread_id.to_owned(), mid.to_owned()))
                    .is_some_and(MemberRuntimeView::is_active_work)
        };

        // Single busy target -> non-blocking mid-flight RoomSteer.
        if target_ids.len() == 1 && is_member_busy(&target_ids[0]) {
            let chips = std::mem::take(&mut self.composer_chips);
            let prompt_for_agent = format!("{}{}", format_context_chip_header(&chips), text);
            let target_id = &target_ids[0];
            if self
                .local_sessions
                .get(thread_id)
                .is_some_and(|h| h.steer_room_member(target_id, &prompt_for_agent))
            {
                return Some(RoomDispatchPlan::Dispatched);
            }
            self.composer_chips = chips;
        }

        // Partition into idle vs busy targets so busy siblings never block idle targets.
        let mut idle_ids = Vec::new();
        let mut idle_handles = Vec::new();
        let mut busy_targets = Vec::new();
        for (mid, handle) in target_ids.into_iter().zip(target_handles) {
            if is_member_busy(&mid) {
                busy_targets.push((mid, handle));
            } else {
                idle_ids.push(mid);
                idle_handles.push(handle);
            }
        }

        // All explicitly targeted members are busy -> non-blocking steer to each busy target.
        if idle_ids.is_empty() && !busy_targets.is_empty() {
            let chips = std::mem::take(&mut self.composer_chips);
            let prompt_for_agent = format!("{}{}", format_context_chip_header(&chips), text);
            let mut steered = Vec::new();
            if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
                for (mid, h_name) in &busy_targets {
                    if handle.steer_room_member(mid, &prompt_for_agent) {
                        steered.push(format!("@{h_name}"));
                    }
                }
            }
            if !steered.is_empty() {
                return Some(RoomDispatchPlan::Dispatched);
            }
            self.composer_chips = chips;
            return None;
        }

        let chips = std::mem::take(&mut self.composer_chips);
        let retry_chips = chips.clone();
        let prompt_for_agent = format!("{}{}", format_context_chip_header(&chips), text);
        let isolation = std::mem::replace(&mut self.room_next_isolation, RoomTaskIsolation::Shared);
        let task_label = (isolation == RoomTaskIsolation::Worktree)
            .then(|| task_label_slug(text))
            .flatten();

        if isolation == RoomTaskIsolation::Shared
            && self.remote_ssh_target_for_thread(thread_id).is_none()
            && let Some(wd) = self.workdir_for_thread(thread_id)
        {
            self.maybe_insert_auto_checkpoint(thread_id, &wd, 0);
        }

        let msg_id = format!("u-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        let previous_len = timeline.len();
        timeline.push(TimelineItem::UserMessage {
            id: msg_id.clone(),
            text: text.to_owned(),
            chips,
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            target_member_handles: idle_handles,
        });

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
            t.updated_at = "now".to_owned();
            t.last_activity_ms = Utc::now().timestamp_millis();
            if let Err(err) = self.db.commit_thread_and_timeline(t, timeline) {
                *t = previous_thread;
                timeline.truncate(previous_len);
                self.composer_chips = retry_chips;
                self.room_next_isolation = isolation;
                self.push_toast(
                    ToastLevel::Error,
                    "Message not sent: could not save the turn",
                    Some(err.to_string()),
                );
                return None;
            }
        } else {
            timeline.truncate(previous_len);
            self.composer_chips = retry_chips;
            self.room_next_isolation = isolation;
            return None;
        }

        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.pending_scroll_to_bottom = true;
            self.timeline_scrolled_up = false;
        }
        // Reuse `msg_id` as `RoomSend.request_id` so `room_feed.jsonl` entries anchor 1:1 to
        // `TimelineItem::UserMessage::id` without adding schema fields.
        let request_id = msg_id;

        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room)
            && handle.send_room_message(
                request_id.clone(),
                prompt_for_agent.clone(),
                idle_ids.clone(),
                isolation,
                task_label.clone(),
            )
        {
            for mid in &idle_ids {
                let view = self
                    .room_member_runtime
                    .entry((thread_id.to_owned(), mid.clone()))
                    .or_default();
                if view.state == RoomMemberState::Idle {
                    view.state = RoomMemberState::Thinking;
                }
            }
            self.refresh_room_aggregate_status(thread_id);
            return Some(RoomDispatchPlan::Dispatched);
        }

        Some(RoomDispatchPlan::StartHostAndSend {
            thread_id: thread_id.to_owned(),
            request_id,
            prompt: prompt_for_agent,
            target_member_ids: idle_ids,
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
                t.room_config
                    .as_ref()
                    .and_then(|cfg| cfg.participant(member_id))
                    .and_then(|p| p.model_id.clone())
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| t.model_id.clone())
            })
            .unwrap_or_default();
        let request_id = format!("room-dm-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let pending_id = format!("pending-{request_id}");
        let view = self
            .room_member_runtime
            .entry((thread_id.to_owned(), member_id.to_owned()))
            .or_default();
        view.draft_steer.clear();
        view.state = RoomMemberState::Thinking;
        view.active_tool = None;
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
        if let Some(thread) = self.threads.iter().find(|t| t.id == thread_id) {
            // Only Native members route through loopback Gateway proxy env vars.
            // Antigravity members strictly run official local `agy acp`.
            if let Some(native_member) = thread
                .room_participants()
                .iter()
                .find(|p| p.backend == AgentBackend::Native)
            {
                let raw_model = native_member
                    .model_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(thread.model_id.as_str());
                let route = self.resolve_native_harness_route(raw_model);
                for (k, v) in route.extra_env {
                    if !extra_env.iter().any(|(ek, _)| ek == &k) {
                        extra_env.push((k, v));
                    }
                }
            }
        }
        if let Some(gw) = self.http_client.gateway_config() {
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
    pub fn submit_room_private_message(
        &mut self,
        thread_id: String,
        member_id: String,
        raw_text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(plan) =
            self.store
                .prepare_room_private_message(&thread_id, &member_id, &raw_text)
        else {
            cx.notify();
            return;
        };
        self.execute_room_dispatch_plan(plan, cx);
    }

    fn execute_room_dispatch_plan(&mut self, plan: RoomDispatchPlan, cx: &mut Context<Self>) {
        match plan {
            RoomDispatchPlan::Dispatched => {
                cx.notify();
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
                let use_mock_only = self.store.config.use_in_memory_db
                    && std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_err();
                let harness_bin = if use_mock_only {
                    None
                } else {
                    self.store
                        .resolved_harness_bin_override
                        .clone()
                        .filter(|p| p.is_file())
                        .or_else(find_qioqio_harness_bin)
                };
                let Some(harness_bin) = harness_bin else {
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
                    return;
                };

                let target_thread = self
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .cloned();
                let workdir = self
                    .store
                    .workdir_for_thread(&thread_id)
                    .unwrap_or_else(|| {
                        DesktopConfig::ensure_session_scratch_dir(&thread_id)
                            .unwrap_or_else(|_| DesktopConfig::session_scratch_dir(&thread_id))
                    });
                if !workdir.exists() && workdir == DesktopConfig::session_scratch_dir(&thread_id) {
                    let _ = std::fs::create_dir_all(&workdir);
                }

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
                    remote_ssh: None,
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
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    while let Some(ev) = rx.recv().await {
                        let (refresh_diff, public_ok_done) = match &ev {
                            LiveTurnEvent::LocalOutput {
                                output:
                                    qioqio_daemon::local_session::LocalSessionOutput::RoomMemberTurnFinished {
                                        private,
                                        error,
                                        ..
                                    },
                                ..
                            } => (true, !*private && error.is_none()),
                            _ => (false, false),
                        };
                        if weak
                            .update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
                                if refresh_diff {
                                    this.refresh_live_git_diff(cx);
                                }
                                if public_ok_done {
                                    this.schedule_auto_thread_title(&room_tid, false, cx);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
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
