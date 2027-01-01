//! Room roster queries, member CRUD, team presets, modal state, and inspector selection.

use super::RoomMemberModalState;
use super::super::*;

impl DesktopStore {
    #[must_use]
    pub fn is_room_thread(&self, thread_id: &str) -> bool {
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(Thread::is_multi_agent_room)
    }

    #[must_use]
    pub fn has_live_room_session(&self, thread_id: &str) -> bool {
        self.local_sessions
            .get(thread_id)
            .is_some_and(|handle| handle.is_room)
    }

    #[must_use]
    pub fn is_any_room_member_busy(&self, thread_id: &str) -> bool {
        self.room_member_runtime
            .iter()
            .any(|((tid, _), view)| tid == thread_id && view.is_active_work())
    }

    #[must_use]
    pub fn room_member_view(&self, thread_id: &str, member_id: &str) -> Option<&MemberRuntimeView> {
        self.room_member_runtime
            .get(&(thread_id.to_owned(), member_id.to_owned()))
    }

    /// Resolves the default recipient for a Room thread:
    /// `Lead > default_target_member_id > first participant`.
    #[must_use]
    pub fn default_room_target(&self, thread_id: &str) -> Option<&RoomParticipant> {
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(RoomConfig::default_target)
    }

    #[must_use]
    pub fn room_participant_tag(
        &self,
        thread_id: &str,
        member_id: Option<&str>,
        member_handle: Option<&str>,
    ) -> Option<ParticipantTag> {
        let cfg = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref());
        if let Some(cfg) = cfg {
            if let Some(mid) = member_id
                && let Some(tag) = cfg.participant_tag(mid)
            {
                return Some(tag);
            }
            if let Some(handle) = member_handle
                && let Some(tag) = cfg.participant_tag_by_handle(handle)
            {
                return Some(tag);
            }
        }
        let mid = member_id.or(member_handle)?;
        let handle = member_handle.unwrap_or(mid);
        Some(ParticipantTag {
            member_id: mid.to_owned(),
            handle: handle.to_owned(),
            display_name: handle.to_owned(),
            accent_slot: 0,
        })
    }

    fn validate_member_model_compliance(
        backend: AgentBackend,
        model_id: Option<&str>,
    ) -> Result<(), String> {
        if backend != AgentBackend::AcpAntigravity
            && let Some(mid) = model_id.map(str::trim).filter(|s| !s.is_empty())
            && crate::infra::env_check::is_forbidden_abuse_provider_id(mid)
        {
            return Err("QioQio 不支持滥用".to_owned());
        }
        Ok(())
    }

    fn resolve_native_fallback_model(&self, thread: &Thread) -> String {
        if thread.agent_backend == AgentBackend::Native && !thread.model_id.trim().is_empty() {
            thread.model_id.clone()
        } else {
            self.config.default_model_id.clone()
        }
    }

    pub(super) fn build_member_wire_spec(
        &self,
        member: &RoomParticipant,
        fallback_model: &str,
        fallback_effort: ReasoningEffort,
    ) -> RoomMemberSpec {
        let mut spec = member.to_wire_spec(fallback_model, fallback_effort);
        if member.backend == AgentBackend::Native {
            let raw_model = spec.model_id.as_deref().unwrap_or(fallback_model);
            let route = self.resolve_native_harness_route(raw_model);
            spec.provider = route.provider;
            if let Some(routed_model) = route.model_id {
                spec.model_id = Some(routed_model);
            }
            spec.context_window = route
                .extra_env
                .iter()
                .find(|(k, _)| k == "QIOQIO_CONTEXT_WINDOW")
                .and_then(|(_, v)| v.trim().parse::<u64>().ok())
                .filter(|&n| n > 0);
        }
        // Hard compliance rule: Antigravity is strictly official local `acp:antigravity`.
        if member.backend == AgentBackend::AcpAntigravity {
            spec.executor = "acp:antigravity".to_owned();
            spec.provider = None;
            spec.context_window = None;
        }
        spec
    }

    #[must_use]
    pub fn room_wire_specs(&self, thread_id: &str) -> Vec<RoomMemberSpec> {
        let Some(thread) = self.threads.iter().find(|t| t.id == thread_id) else {
            return Vec::new();
        };
        let Some(cfg) = thread.room_config.as_ref() else {
            return Vec::new();
        };
        let fallback_model = self.resolve_native_fallback_model(thread);
        let fallback_effort = thread.reasoning_effort;
        cfg.participants
            .iter()
            .map(|m| self.build_member_wire_spec(m, &fallback_model, fallback_effort))
            .collect()
    }

    /// Adds a participant to `thread_id`.
    ///
    /// If `thread_id` is currently a single-agent thread, smoothly promotes its existing
    /// `(agent_backend, model_id, reasoning_effort)` as the first participant before adding
    /// `participant`. Syncs any running Room Host via `RoomUpsertMember`.
    pub fn add_room_member(
        &mut self,
        thread_id: &str,
        mut participant: RoomParticipant,
    ) -> Result<RoomParticipant, String> {
        let handle = validate_room_handle(&participant.handle).map_err(str::to_owned)?;
        Self::validate_member_model_compliance(participant.backend, participant.model_id.as_deref())?;
        participant.handle = handle;
        if participant.backend != AgentBackend::Native {
            participant.read_only = false;
        }
        if participant.id.trim().is_empty() {
            participant.id = format!("member-{}", &Uuid::new_v4().simple().to_string()[..8]);
        }
        if participant.display_name.trim().is_empty() {
            participant.display_name = participant.backend.display_name().to_owned();
        }

        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let fallback_model = self.resolve_native_fallback_model(&self.threads[t_idx]);
        let thread_model = self.threads[t_idx].model_id.clone();
        let fallback_effort = self.threads[t_idx].reasoning_effort;

        let mut promoted_first: Option<RoomParticipant> = None;
        let existing_cfg = self.threads[t_idx].room_config.clone();
        let promoting_from_single = existing_cfg.as_ref().is_none_or(|c| c.participants.is_empty());
        let mut cfg = match existing_cfg {
            Some(cfg) if !cfg.participants.is_empty() => cfg,
            existing => {
                let existing_backend = self.threads[t_idx].agent_backend;
                let base_handle = default_handle_for_backend(existing_backend);
                let first = RoomParticipant {
                    id: format!("member-{base_handle}"),
                    handle: base_handle.to_owned(),
                    display_name: existing_backend.display_name().to_owned(),
                    backend: existing_backend,
                    model_id: (!thread_model.trim().is_empty()).then(|| thread_model.clone()),
                    reasoning_effort: Some(fallback_effort),
                    role_prompt: None,
                    read_only: false,
                    is_lead: !participant.is_lead,
                };
                promoted_first = Some(first.clone());
                RoomConfig {
                    participants: vec![first.clone()],
                    default_target_member_id: Some(first.id),
                    task_worktrees: existing.map(|c| c.task_worktrees).unwrap_or_default(),
                }
            }
        };

        // Validate collision BEFORE cancelling any active single-agent turn.
        if cfg
            .participants
            .iter()
            .any(|p| p.handle.eq_ignore_ascii_case(&participant.handle))
        {
            return Err(format!("Handle '@{}' is already in use", participant.handle));
        }
        if promoting_from_single {
            self.settle_non_room_inflight_turn(thread_id);
        }
        if cfg.participants.iter().any(|p| p.id == participant.id) {
            participant.id = format!("member-{}", &Uuid::new_v4().simple().to_string()[..8]);
        }
        let mut cleared_leads = Vec::new();
        let prev_default = cfg.default_target_member_id.clone();
        if participant.is_lead {
            for existing in &mut cfg.participants {
                if existing.is_lead {
                    existing.is_lead = false;
                    cleared_leads.push(existing.clone());
                }
            }
            cfg.default_target_member_id = Some(participant.id.clone());
        } else if cfg.default_target_member_id.is_none() {
            cfg.default_target_member_id = Some(participant.id.clone());
        }

        let next_default_for_host = cfg.default_target().map(|p| p.id.clone());
        let default_changed = cfg.default_target_member_id != prev_default;
        cfg.participants.push(participant.clone());
        self.threads[t_idx].room_config = Some(cfg.clone());
        if let Err(err) = self.db.upsert_thread(&self.threads[t_idx]) {
            tracing::warn!(%err, thread_id, "failed persisting room member addition");
        }

        if promoting_from_single {
            self.warn_bound_schedules_on_room_promotion(thread_id);
        }

        for member in &cfg.participants {
            self.room_member_runtime
                .entry((thread_id.to_owned(), member.id.clone()))
                .or_default();
        }

        let specs_to_sync: Vec<RoomMemberSpec> = promoted_first
            .iter()
            .chain(cleared_leads.iter())
            .chain(std::iter::once(&participant))
            .map(|m| self.build_member_wire_spec(m, &fallback_model, fallback_effort))
            .collect();
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            for spec in specs_to_sync {
                handle.upsert_room_member(spec);
            }
            if default_changed {
                handle.set_room_default_target(next_default_for_host);
            }
        }
        Ok(participant)
    }

    fn warn_bound_schedules_on_room_promotion(&mut self, thread_id: &str) {
        let has_bound_reuse = self.scheduled_tasks.iter().any(|task| {
            task.enabled
                && task.thread_id.as_deref() == Some(thread_id)
                && task.effective_session_mode() == ScheduleSessionMode::ReuseThread
        });
        if has_bound_reuse {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Bound schedules will use new threads",
                    "该对话绑定的定时计划将改用新对话运行",
                ),
                Some(
                    tr(
                        locale,
                        "Scheduled tasks bound to this thread do not run inside multi-agent rooms.",
                        "多 Agent 群聊不支持复用为定时计划目标，已绑定的定时计划将在触发时自动新建对话。",
                    )
                    .to_owned(),
                ),
            );
        }
    }

    pub fn update_room_member(
        &mut self,
        thread_id: &str,
        mut updated: RoomParticipant,
    ) -> Result<RoomParticipant, String> {
        updated.handle = validate_room_handle(&updated.handle).map_err(str::to_owned)?;
        Self::validate_member_model_compliance(updated.backend, updated.model_id.as_deref())?;
        if updated.backend != AgentBackend::Native {
            updated.read_only = false;
        }
        if updated.display_name.trim().is_empty() {
            updated.display_name = updated.backend.display_name().to_owned();
        }
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let fallback_model = self.resolve_native_fallback_model(&self.threads[t_idx]);
        let fallback_effort = self.threads[t_idx].reasoning_effort;
        let Some(mut cfg) = self.threads[t_idx].room_config.clone() else {
            return Err("Thread is not a multi-agent room".to_owned());
        };
        let Some(pos) = cfg.participants.iter().position(|p| p.id == updated.id) else {
            return Err(format!("Member '{}' not found", updated.id));
        };
        if cfg
            .participants
            .iter()
            .enumerate()
            .any(|(idx, p)| idx != pos && p.handle.eq_ignore_ascii_case(&updated.handle))
        {
            return Err(format!("Handle '@{}' is already in use", updated.handle));
        }

        let mut cleared_leads = Vec::new();
        let prev_default = cfg.default_target_member_id.clone();
        if updated.is_lead {
            for (idx, p) in cfg.participants.iter_mut().enumerate() {
                if idx != pos && p.is_lead {
                    p.is_lead = false;
                    cleared_leads.push(p.clone());
                }
            }
            cfg.default_target_member_id = Some(updated.id.clone());
        }
        cfg.participants[pos] = updated.clone();
        let default_changed = cfg.default_target_member_id != prev_default;
        let next_default_for_host = cfg.default_target().map(|p| p.id.clone());
        self.threads[t_idx].room_config = Some(cfg);
        let _ = self.db.upsert_thread(&self.threads[t_idx]);

        let specs_to_sync: Vec<RoomMemberSpec> = cleared_leads
            .iter()
            .chain(std::iter::once(&updated))
            .map(|m| self.build_member_wire_spec(m, &fallback_model, fallback_effort))
            .collect();
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            for spec in specs_to_sync {
                handle.upsert_room_member(spec);
            }
            if default_changed {
                handle.set_room_default_target(next_default_for_host);
            }
        }
        Ok(updated)
    }

    pub fn remove_room_member(&mut self, thread_id: &str, member_id: &str) -> Result<(), String> {
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let Some(mut cfg) = self.threads[t_idx].room_config.clone() else {
            return Err("Thread is not a multi-agent room".to_owned());
        };
        let Some(pos) = cfg.participants.iter().position(|p| p.id == member_id) else {
            return Err(format!("Member '{member_id}' not found"));
        };
        let removed_member = cfg.participants.remove(pos);

        self.resolve_and_close_room_approvals(thread_id, Some(member_id));
        self.finalize_member_active_turns(thread_id, member_id, ToolStatus::Cancelled);
        let _ = self
            .db
            .delete_room_private_turns_for_member(thread_id, member_id);

        if cfg.participants.is_empty() {
            // Removing the last member (1 -> 0) dissolves the Room cleanly back to a 1:1 thread,
            // preserving the last member's execution backend/model/effort and tearing down the
            // live Room Host so subsequent single-agent sends are never blocked.
            let t = &mut self.threads[t_idx];
            t.agent_backend = removed_member.backend;
            if let Some(mid) = removed_member
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                t.model_id = mid.to_owned();
            }
            if let Some(effort) = removed_member.reasoning_effort {
                t.reasoning_effort = effort;
            }
            t.room_config = None;
            t.status = SessionStatus::Idle;
            let _ = self.db.upsert_thread(t);
            self.thread_backends
                .insert(thread_id.to_owned(), removed_member.backend);
            if self.active_thread_id.as_deref() == Some(thread_id) {
                self.active_agent_backend = removed_member.backend;
            }
            self.teardown_room_thread_runtime(thread_id);
            return Ok(());
        }

        // Keep 1-member (and multi-member) Rooms as Rooms.
        let prev_default = cfg.default_target_member_id.clone();
        if cfg.default_target_member_id.as_deref() == Some(member_id)
            || (cfg.participants.len() <= 1 && cfg.is_broadcast_all_target())
        {
            cfg.default_target_member_id = None;
            cfg.default_target_member_id = cfg.default_target().map(|p| p.id.clone());
        }
        let default_changed = cfg.default_target_member_id != prev_default;
        let next_default_for_host = cfg.default_target().map(|p| p.id.clone());
        self.threads[t_idx].room_config = Some(cfg);
        let _ = self.db.upsert_thread(&self.threads[t_idx]);

        self.room_member_runtime
            .remove(&(thread_id.to_owned(), member_id.to_owned()));
        if self
            .selected_room_inspector
            .as_ref()
            .is_some_and(|(tid, mid)| tid == thread_id && mid == member_id)
        {
            self.selected_room_inspector = None;
            self.child_review_expanded = false;
        }
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            handle.remove_room_member(member_id);
            if default_changed {
                handle.set_room_default_target(next_default_for_host);
            }
        }
        self.refresh_room_aggregate_status(thread_id);
        Ok(())
    }

    pub fn set_room_lead(
        &mut self,
        thread_id: &str,
        member_id: Option<&str>,
    ) -> Result<(), String> {
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let fallback_model = self.resolve_native_fallback_model(&self.threads[t_idx]);
        let fallback_effort = self.threads[t_idx].reasoning_effort;
        let Some(mut cfg) = self.threads[t_idx].room_config.clone() else {
            return Err("Thread is not a multi-agent room".to_owned());
        };
        if let Some(mid) = member_id
            && !cfg.participants.iter().any(|p| p.id == mid)
        {
            return Err(format!("Member '{mid}' not found"));
        }
        let mut changed = Vec::new();
        for p in &mut cfg.participants {
            let next_lead = member_id.is_some_and(|mid| p.id == mid);
            if p.is_lead != next_lead {
                p.is_lead = next_lead;
                changed.push(p.clone());
            }
        }
        let prev_default = cfg.default_target_member_id.clone();
        if let Some(mid) = member_id {
            cfg.default_target_member_id = Some(mid.to_owned());
        }
        let default_changed = cfg.default_target_member_id != prev_default;
        let next_default_for_host = cfg.default_target().map(|p| p.id.clone());
        self.threads[t_idx].room_config = Some(cfg);
        let _ = self.db.upsert_thread(&self.threads[t_idx]);

        let specs: Vec<RoomMemberSpec> = changed
            .iter()
            .map(|m| self.build_member_wire_spec(m, &fallback_model, fallback_effort))
            .collect();
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            for spec in specs {
                handle.upsert_room_member(spec);
            }
            if default_changed {
                handle.set_room_default_target(next_default_for_host);
            }
        }
        Ok(())
    }

    pub fn set_default_room_target(
        &mut self,
        thread_id: &str,
        member_id: Option<&str>,
    ) -> Result<(), String> {
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let Some(mut cfg) = self.threads[t_idx].room_config.clone() else {
            return Err("Thread is not a multi-agent room".to_owned());
        };
        let normalized_target = match member_id {
            Some(mid) if mid.eq_ignore_ascii_case(ROOM_TARGET_ALL) => {
                Some(ROOM_TARGET_ALL.to_owned())
            }
            Some(mid) => {
                if !cfg.participants.iter().any(|p| p.id == mid) {
                    return Err(format!("Member '{mid}' not found"));
                }
                Some(mid.to_owned())
            }
            None => None,
        };
        cfg.default_target_member_id = normalized_target;
        let host_default = cfg.default_target().map(|p| p.id.clone());
        self.threads[t_idx].room_config = Some(cfg);
        let _ = self.db.upsert_thread(&self.threads[t_idx]);
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            handle.set_room_default_target(host_default);
        }
        Ok(())
    }

    pub fn apply_team_preset(
        &mut self,
        thread_id: &str,
        preset_id: &str,
    ) -> Result<RoomConfig, String> {
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let project_dir = self
            .projects
            .iter()
            .find(|p| p.id == self.threads[t_idx].project_id && !p.is_no_project_sentinel())
            .and_then(|p| crate::infra::git::resolve_existing_dir(&p.root_path));
        let qioqio_home = crate::infra::service::qioqio_home_dir();
        let Some(members) = BuiltInTeamPreset::resolve_members(
            preset_id,
            Some(qioqio_home.as_path()),
            project_dir.as_deref(),
        ) else {
            return Err(format!("Unknown team preset '{preset_id}'"));
        };
        let fallback_model = self.resolve_native_fallback_model(&self.threads[t_idx]);
        let fallback_effort = self.threads[t_idx].reasoning_effort;
        let was_room = self.threads[t_idx].is_multi_agent_room();
        let prev_members = self.threads[t_idx]
            .room_config
            .as_ref()
            .map(|c| c.participants.clone())
            .unwrap_or_default();
        let existing_worktrees = self.threads[t_idx]
            .room_config
            .as_ref()
            .map(|c| c.task_worktrees.clone())
            .unwrap_or_default();

        let default_target_member_id = members
            .iter()
            .find(|m| m.is_lead)
            .or_else(|| members.first())
            .map(|m| m.id.clone());
        let cfg = RoomConfig {
            participants: members,
            default_target_member_id: default_target_member_id.clone(),
            task_worktrees: existing_worktrees,
        };
        self.settle_non_room_inflight_turn(thread_id);
        let new_ids: std::collections::HashSet<&str> =
            cfg.participants.iter().map(|m| m.id.as_str()).collect();
        for old in &prev_members {
            if !new_ids.contains(old.id.as_str()) {
                self.resolve_and_close_room_approvals(thread_id, Some(&old.id));
                self.finalize_member_active_turns(thread_id, &old.id, ToolStatus::Cancelled);
                let _ = self
                    .db
                    .delete_room_private_turns_for_member(thread_id, &old.id);
            }
        }

        self.threads[t_idx].room_config = Some(cfg.clone());
        let _ = self.db.upsert_thread(&self.threads[t_idx]);
        if !was_room {
            self.warn_bound_schedules_on_room_promotion(thread_id);
        }

        self.room_member_runtime
            .retain(|(tid, mid), _| tid != thread_id || new_ids.contains(mid.as_str()));
        for member in &cfg.participants {
            self.room_member_runtime
                .entry((thread_id.to_owned(), member.id.clone()))
                .or_default();
        }
        if let Some((tid, mid)) = self.selected_room_inspector.as_ref()
            && tid == thread_id
            && !new_ids.contains(mid.as_str())
        {
            self.selected_room_inspector = None;
            self.child_review_expanded = false;
        }

        let specs: Vec<RoomMemberSpec> = cfg
            .participants
            .iter()
            .map(|m| self.build_member_wire_spec(m, &fallback_model, fallback_effort))
            .collect();
        if let Some(handle) = self.local_sessions.get(thread_id).filter(|h| h.is_room) {
            for old in &prev_members {
                if !new_ids.contains(old.id.as_str()) {
                    handle.remove_room_member(&old.id);
                }
            }
            for spec in specs {
                handle.upsert_room_member(spec);
            }
            handle.set_room_default_target(default_target_member_id);
        }
        self.refresh_room_aggregate_status(thread_id);
        Ok(cfg)
    }

    /// Promotes the pending agent-switch source thread into a 2-member collaborative Room
    /// containing `[from_backend, to_backend]` instead of discarding or starting a separate session.
    pub fn collaborate_pending_agent_switch(&mut self) -> Result<ThreadId, String> {
        let Some(req) = self.pending_agent_switch.take() else {
            return Err("No pending agent switch".to_owned());
        };
        let thread_id = req.source_thread_id.clone();
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return Err(format!("Thread '{thread_id}' not found"));
        };
        let fallback_model = self.resolve_native_fallback_model(&self.threads[t_idx]);
        let thread_model = self.threads[t_idx].model_id.clone();
        let fallback_effort = self.threads[t_idx].reasoning_effort;

        let already_room = self.threads[t_idx].is_multi_agent_room();
        if already_room {
            let existing = self.threads[t_idx].room_participants().to_vec();
            let handle = unique_room_handle(default_handle_for_backend(req.to_backend), &existing);
            let added = RoomParticipant {
                id: format!("member-{handle}"),
                handle,
                display_name: req.to_backend.display_name().to_owned(),
                backend: req.to_backend,
                model_id: None,
                reasoning_effort: None,
                role_prompt: None,
                read_only: false,
                is_lead: false,
            };
            let added = self.add_room_member(&thread_id, added)?;
            let _ = self.set_default_room_target(&thread_id, Some(&added.id));
        } else {
            self.settle_non_room_inflight_turn(&thread_id);
            let from_handle = default_handle_for_backend(req.from_backend).to_owned();
            let first = RoomParticipant {
                id: format!("member-{from_handle}"),
                handle: from_handle,
                display_name: req.from_backend.display_name().to_owned(),
                backend: req.from_backend,
                model_id: (!thread_model.trim().is_empty()).then(|| thread_model.clone()),
                reasoning_effort: Some(fallback_effort),
                role_prompt: None,
                read_only: false,
                is_lead: true,
            };
            let to_handle = unique_room_handle(
                default_handle_for_backend(req.to_backend),
                std::slice::from_ref(&first),
            );
            let second = RoomParticipant {
                id: format!("member-{to_handle}"),
                handle: to_handle,
                display_name: req.to_backend.display_name().to_owned(),
                backend: req.to_backend,
                model_id: None,
                reasoning_effort: (req.to_backend == AgentBackend::Native)
                    .then_some(fallback_effort),
                role_prompt: None,
                read_only: false,
                is_lead: false,
            };
            let default_id = second.id.clone();
            let cfg = RoomConfig {
                participants: vec![first.clone(), second.clone()],
                default_target_member_id: Some(default_id.clone()),
                task_worktrees: Vec::new(),
            };
            self.threads[t_idx].room_config = Some(cfg);
            let _ = self.db.upsert_thread(&self.threads[t_idx]);
            self.warn_bound_schedules_on_room_promotion(&thread_id);
            self.room_member_runtime
                .entry((thread_id.clone(), first.id.clone()))
                .or_default();
            self.room_member_runtime
                .entry((thread_id.clone(), second.id.clone()))
                .or_default();
            let specs = [
                self.build_member_wire_spec(&first, &fallback_model, fallback_effort),
                self.build_member_wire_spec(&second, &fallback_model, fallback_effort),
            ];
            if let Some(handle) = self.local_sessions.get(&thread_id).filter(|h| h.is_room) {
                for spec in specs {
                    handle.upsert_room_member(spec);
                }
                handle.set_room_default_target(Some(default_id));
            }
        }

        Ok(thread_id)
    }

    /// Cancels any stale single-agent session and settles/removes dangling empty streaming
    /// turns when promoting a thread into a multi-agent Room so zombie "Thinking" spinners
    /// never linger above the new room conversation.
    fn settle_non_room_inflight_turn(&mut self, thread_id: &str) {
        let should_cancel_single = self
            .local_sessions
            .get(thread_id)
            .is_some_and(|h| !h.is_room);
        if should_cancel_single && let Some(handle) = self.local_sessions.remove(thread_id) {
            handle.cancel();
        }
        let mut timeline_changed = false;
        if let Some(items) = self.timelines.get_mut(thread_id) {
            items.retain_mut(|item| {
                if let TimelineItem::AssistantTurn {
                    is_streaming,
                    participant,
                    thinking,
                    work_log,
                    markdown,
                    segments,
                    ..
                } = item
                    && *is_streaming
                    && participant.is_none()
                {
                    *is_streaming = false;
                    if let Some(tb) = thinking.as_mut() {
                        tb.is_active = false;
                    }
                    for seg in segments.iter_mut() {
                        if let TurnSegment::Thinking(tb) = seg {
                            tb.is_active = false;
                        }
                    }
                    timeline_changed = true;
                    let has_visible = !markdown.trim().is_empty()
                        || !work_log.is_empty()
                        || thinking
                            .as_ref()
                            .is_some_and(|tb| !tb.text.trim().is_empty());
                    return has_visible;
                }
                true
            });
            if timeline_changed {
                let _ = self.db.replace_thread_timeline(thread_id, items);
            }
        }
        if timeline_changed
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id)
            && t.status.is_active_work()
        {
            t.status = SessionStatus::Idle;
        }
    }

    pub fn open_add_room_member_modal(&mut self, thread_id: &str) {
        self.room_member_modal = Some(RoomMemberModalState::new_member(thread_id));
    }

    pub fn open_edit_room_member_modal(&mut self, thread_id: &str, member_id: &str) {
        let member = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|cfg| cfg.participant(member_id))
            .cloned();
        if let Some(member) = member {
            self.room_member_modal = Some(RoomMemberModalState::edit_member(thread_id, &member));
        }
    }

    pub fn close_room_member_modal(&mut self) {
        self.room_member_modal = None;
    }

    pub fn toggle_room_next_isolation(&mut self) {
        self.room_next_isolation = match self.room_next_isolation {
            RoomTaskIsolation::Shared => RoomTaskIsolation::Worktree,
            RoomTaskIsolation::Worktree => RoomTaskIsolation::Shared,
        };
    }

    /// Opens `RightDockTab::ChildConversation` focused on a specific Room participant so the user
    /// can inspect that member's tool trace and send an independent steer draft.
    pub fn open_room_member_inspector(&mut self, member_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let exists = self
            .threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| t.room_config.as_ref())
            .is_some_and(|cfg| cfg.participant(member_id).is_some());
        if !exists {
            return false;
        }
        self.room_member_runtime
            .entry((tid.clone(), member_id.to_owned()))
            .or_default();
        self.children.selected = None;
        self.selected_room_inspector = Some((tid, member_id.to_owned()));
        self.summary_expand.narrow_overlay_expanded = false;
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::ChildConversation;
        self.child_review_expanded = false;
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        true
    }

    pub fn close_room_member_inspector(&mut self) {
        self.selected_room_inspector = None;
    }

    #[must_use]
    pub fn active_room_inspector(
        &self,
    ) -> Option<(&str, &RoomParticipant, Option<&MemberRuntimeView>)> {
        if !self.right_dock_open
            || self.right_dock_tab != RightDockTab::ChildConversation
            || self.primary_mode != PrimaryMode::Workspace
        {
            return None;
        }
        let (tid, mid) = self.selected_room_inspector.as_ref()?;
        if self.active_thread_id.as_deref() != Some(tid.as_str()) {
            return None;
        }
        let member = self
            .threads
            .iter()
            .find(|t| t.id == *tid)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|cfg| cfg.participant(mid))?;
        let runtime = self.room_member_runtime.get(&(tid.clone(), mid.clone()));
        Some((tid.as_str(), member, runtime))
    }

    pub fn set_room_member_steer_draft(&mut self, thread_id: &str, member_id: &str, draft: String) {
        self.room_member_runtime
            .entry((thread_id.to_owned(), member_id.to_owned()))
            .or_default()
            .draft_steer = draft;
    }

}
