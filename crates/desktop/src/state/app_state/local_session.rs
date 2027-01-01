use qioqio_daemon::local_session::{
    LocalApproval, LocalBackgroundJob, LocalSessionAction, LocalSessionOutput, LocalSessionStatus,
};

use super::*;
use crate::state::live_turn::spawn_local_harness_action;

impl DesktopStore {
    pub fn is_local_session_busy(&self, thread_id: &str) -> bool {
        match self.local_sessions.get(thread_id) {
            None => false,
            Some(handle) if handle.is_room => self.room_member_runtime.iter().any(|((tid, _), view)| {
                tid == thread_id && (view.is_active_work() || view.needs_attention())
            }),
            Some(_) => true,
        }
    }

    pub fn active_local_session_status(&self) -> Option<&LocalSessionStatus> {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.local_session_status.get(id))
    }

    pub fn active_background_jobs(&self) -> &[LocalBackgroundJob] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.local_background_jobs.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn background_job_output(
        &self,
        thread_id: &str,
        job_id: &str,
    ) -> Option<&BackgroundJobOutputCache> {
        self.background_job_outputs
            .get(&(thread_id.to_owned(), job_id.to_owned()))
    }

    pub fn can_control_background_job(&self, thread_id: &str) -> bool {
        self.local_sessions
            .get(thread_id)
            .is_some_and(|handle| handle.is_turn)
    }

    pub fn request_inspect_background_job(
        &mut self,
        thread_id: &str,
        job_id: &str,
        tail_lines: Option<usize>,
    ) -> bool {
        let Some(handle) = self.local_sessions.get(thread_id) else {
            return false;
        };
        if !handle.inspect_background_job(job_id.to_owned(), tail_lines) {
            return false;
        }
        let key = (thread_id.to_owned(), job_id.to_owned());
        let entry = self.background_job_outputs.entry(key).or_default();
        entry.loading = true;
        entry.error = None;
        true
    }

    pub fn request_kill_background_job(&mut self, thread_id: &str, job_id: &str) -> bool {
        let Some(handle) = self.local_sessions.get(thread_id) else {
            return false;
        };
        if !handle.kill_background_job(job_id.to_owned()) {
            return false;
        }
        let key = (thread_id.to_owned(), job_id.to_owned());
        let entry = self.background_job_outputs.entry(key).or_default();
        entry.loading = true;
        entry.error = None;
        true
    }

    pub(super) fn apply_local_session_output(
        &mut self,
        thread_id: &str,
        output: LocalSessionOutput,
    ) {
        if self.threads.iter().all(|thread| thread.id != thread_id) {
            return;
        }
        match output {
            LocalSessionOutput::LocalStatus { status } => {
                self.set_thread_scenario(thread_id, &status.scenario);
                if (status.context_used_tokens > 0 || status.context_window_tokens > 0)
                    && let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id)
                {
                    if status.context_used_tokens > 0 && t.active_context_tokens_est.is_none() {
                        t.active_context_tokens_est = Some(status.context_used_tokens);
                        t.context_used_tokens = status.context_used_tokens;
                    }
                    if status.context_window_tokens > 0 && t.context_limit_tokens == 0 {
                        t.context_limit_tokens = status.context_window_tokens;
                    }
                }
                self.local_session_status
                    .insert(thread_id.to_owned(), status);
            }
            LocalSessionOutput::LocalBlackboard { entries } => {
                self.local_blackboard.insert(
                    thread_id.to_owned(),
                    entries
                        .into_iter()
                        .map(|entry| BlackboardEntrySummary {
                            key: entry.key,
                            owner: entry.owner,
                            status: entry.status,
                            kind: Some(entry.kind),
                            preview: entry.preview,
                        })
                        .collect(),
                );
                if self.active_thread_id.as_deref() == Some(thread_id) {
                    self.blackboard_ui.invalidate();
                    self.research_ui.invalidate();
                }
            }
            LocalSessionOutput::LocalApproval { approval } => {
                self.register_local_approval(thread_id, approval)
            }
            LocalSessionOutput::LocalNotice { message } => {
                self.push_toast(ToastLevel::Info, message, None);
            }
            LocalSessionOutput::LocalBackgroundJobs { jobs } => {
                for job in &jobs {
                    let key = (thread_id.to_owned(), job.id.clone());
                    if let Some(cached) = self.background_job_outputs.get_mut(&key) {
                        cached.alive = job.alive;
                    }
                }
                self.local_background_jobs.insert(thread_id.to_owned(), jobs);
            }
            LocalSessionOutput::LocalBackgroundJobOutput {
                job_id,
                output,
                alive,
                error,
            } => {
                let key = (thread_id.to_owned(), job_id.clone());
                let entry = self.background_job_outputs.entry(key).or_default();
                if !output.is_empty() || error.is_none() {
                    entry.output = output;
                }
                entry.alive = alive;
                entry.error = error;
                entry.loading = false;
                if let Some(jobs) = self.local_background_jobs.get_mut(thread_id)
                    && let Some(job) = jobs.iter_mut().find(|j| j.id == job_id)
                {
                    job.alive = alive;
                }
            }
            LocalSessionOutput::LocalBlackboardMutation { key, .. } => {
                self.record_blackboard_mutation(thread_id, Some(key));
            }
            LocalSessionOutput::LocalChild { call_id, session_id, writable } => {
                self.bind_child(thread_id, &call_id, session_id, writable);
            }
            LocalSessionOutput::LocalChildActivity {
                session_id,
                tool,
                failed,
                target,
                output_preview,
            } => {
                if let Some(handle) = self.local_sessions.get(thread_id) {
                    let turn_id = handle.turn_id.clone();
                    self.record_child_activity(
                        thread_id,
                        &turn_id,
                        &session_id,
                        tool,
                        target,
                        output_preview,
                        failed,
                    );
                }
            }
            LocalSessionOutput::LocalChildTranscript {
                session_id,
                kind,
                text,
            } => {
                if let Some(handle) = self.local_sessions.get(thread_id) {
                    let turn_id = handle.turn_id.clone();
                    self.record_child_transcript(thread_id, &turn_id, &session_id, kind, text);
                }
            }
            LocalSessionOutput::LocalChildReceipt { session_id, request_id, delivery } => {
                if let Some(handle) = self.local_sessions.get(thread_id) {
                    let turn_id = handle.turn_id.clone();
                    self.record_child_receipt(thread_id, &turn_id, &session_id, &request_id, delivery);
                }
            }
            LocalSessionOutput::RoomReady {
                members,
                latest_seq,
            } => {
                self.apply_room_ready(thread_id, members, latest_seq);
            }
            LocalSessionOutput::RoomMemberStatus {
                member_id,
                handle,
                state,
                active_tool,
                turn_id,
            } => {
                self.apply_room_member_status(
                    thread_id,
                    member_id,
                    handle,
                    state,
                    active_tool,
                    turn_id,
                );
            }
            LocalSessionOutput::RoomMemberTurnStarted {
                member_id,
                handle,
                turn_id,
                request_id,
                task_worktree,
                private,
            } => {
                self.apply_room_member_turn_started(
                    thread_id,
                    member_id,
                    handle,
                    turn_id,
                    request_id,
                    task_worktree,
                    private,
                );
            }
            LocalSessionOutput::RoomMemberStream {
                member_id: _,
                turn_id,
                payload,
            } => {
                if let Some(event) =
                    crate::state::live_turn::decode_room_member_stream(thread_id, &turn_id, &payload)
                    && !matches!(event, LiveTurnEvent::TurnComplete { .. })
                {
                    self.apply_live_turn_event(event);
                }
            }
            LocalSessionOutput::RoomMemberTurnFinished {
                member_id,
                handle,
                turn_id,
                final_text,
                tokens_in,
                tokens_out,
                cached_tokens,
                error,
                task_worktree,
                private,
            } => {
                self.apply_room_member_turn_finished(
                    thread_id,
                    member_id,
                    handle,
                    turn_id,
                    final_text,
                    tokens_in,
                    tokens_out,
                    cached_tokens,
                    error,
                    task_worktree,
                    private,
                );
            }
            LocalSessionOutput::RoomFeedAppended { entry } => {
                self.apply_room_feed_appended(thread_id, entry);
            }
            LocalSessionOutput::UserInputPersisted { .. } => {}
            LocalSessionOutput::RoomRewound {
                request_id,
                latest_seq,
                rewound_members,
                error,
            } => {
                if let Some((_, reply)) = self.pending_room_rewinds.remove(&request_id) {
                    let res = match error {
                        Some(err) => Err(err),
                        None => Ok((latest_seq, rewound_members)),
                    };
                    let _ = reply.send(res);
                }
            }
            LocalSessionOutput::LocalDone => {}
        }
    }

    fn register_local_approval(&mut self, thread_id: &str, approval: LocalApproval) {
        let id = approval.id.clone();
        let requires_approval = approval.allow_once_choice.is_some();
        let participant = self.room_participant_tag(
            thread_id,
            approval.member_id.as_deref(),
            approval.member_handle.as_deref(),
        );
        let member_id = approval.member_id.clone();
        let item = if requires_approval {
            TimelineItem::ApprovalCard {
                id: id.clone(),
                tier: if approval.high_risk {
                    ApprovalTier::HighRisk
                } else {
                    ApprovalTier::Standard
                },
                tool_name: approval
                    .tool
                    .clone()
                    .unwrap_or_else(|| "sandbox".to_owned()),
                target: approval
                    .target
                    .clone()
                    .unwrap_or_else(|| approval.question.clone()),
                preview: String::new(),
                reason: if approval.target.is_some() {
                    approval.question.clone()
                } else {
                    String::new()
                },
                resolution: None,
                participant,
            }
        } else {
            TimelineItem::AskUserCard {
                id: id.clone(),
                question: approval.question.clone(),
                options: approval
                    .options
                    .iter()
                    .enumerate()
                    .map(|(index, label)| QuestionOption {
                        id: index.to_string(),
                        label: label.clone(),
                        description: String::new(),
                    })
                    .collect(),
                multi_select: approval.multi_select,
                selected_ids: approval
                    .default_choice
                    .map(|value| value.to_string())
                    .into_iter()
                    .collect(),
                custom_note: String::new(),
                submitted: false,
                participant,
            }
        };
        self.local_approvals
            .insert(id.clone(), (thread_id.to_owned(), approval));
        let member_id_ref = member_id.as_deref();
        if let Some(mid) = member_id.clone() {
            let view = self
                .room_member_runtime
                .entry((thread_id.to_owned(), mid))
                .or_default();
            view.state = if requires_approval {
                RoomMemberState::PendingApproval
            } else {
                RoomMemberState::WaitingUserInput
            };
        }
        let timeline = self.timelines.entry(thread_id.to_owned()).or_default();
        super::turn_projection::anchor_interaction_in_active_turn(timeline, member_id_ref, &id);
        timeline.push(item);
        super::turn_projection::auto_collapse_aged_thinking(
            timeline,
            &self.user_toggled_thinking,
            super::turn_projection::THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
        );
        let _ = self.db.replace_thread_timeline(thread_id, timeline);
        self.refresh_local_approval_status(thread_id);
    }

    pub(super) fn settle_pending_local_approvals_for_full_access(&mut self, thread_id: &str) {
        let pending_ids: Vec<String> = self
            .local_approvals
            .iter()
            .filter(|(_, (tid, approval))| tid == thread_id && approval.allow_once_choice.is_some())
            .map(|(card_id, _)| card_id.clone())
            .collect();
        for card_id in pending_ids {
            self.close_local_approval(&card_id, ApprovalDecision::AllowFullAccess);
        }
    }

    pub(super) fn resolve_local_approval(&mut self, card_id: &str, decision: ApprovalDecision) {
        if let Some((thread_id, approval)) = self.local_approvals.get(card_id).cloned() {
            if decision == ApprovalDecision::AllowFullAccess {
                self.set_thread_work_mode_only(&thread_id, WorkMode::FullAccess);
                if let Some(handle) = self.local_sessions.get(&thread_id) {
                    let _ = handle.resolve(card_id, approval.allow_once_choice);
                }
                self.close_local_approval(card_id, ApprovalDecision::AllowFullAccess);
                return;
            }
            let choice = match decision {
                ApprovalDecision::AllowOnce => approval.allow_once_choice,
                ApprovalDecision::Deny => None,
                ApprovalDecision::AllowSession => {
                    let Some(choice) = approval.allow_session_choice() else {
                        return;
                    };
                    Some(choice)
                }
                ApprovalDecision::AllowSessionAll => {
                    let Some(choice) = approval.allow_session_all_choice() else {
                        return;
                    };
                    Some(choice)
                }
                ApprovalDecision::AllowFullAccess => approval.allow_once_choice,
            };
            if let Some(handle) = self.local_sessions.get(&thread_id) {
                let _ = handle.resolve(card_id, choice);
            }
            self.close_local_approval(card_id, decision);
            return;
        }
        // Fallback for orphaned local/room approval cards restored after a restart or closed turn:
        // settle the card in-place and persist so it never remains stuck above the composer.
        let mut resolved_thread: Option<ThreadId> = None;
        for (tid, items) in &mut self.timelines {
            let mut changed = false;
            for item in items.iter_mut().filter(|item| item.id() == card_id) {
                if let TimelineItem::ApprovalCard { resolution, .. } = item
                    && resolution.is_none()
                {
                    *resolution = Some(decision);
                    changed = true;
                }
            }
            if changed {
                let _ = self.db.replace_thread_timeline(tid, items);
                resolved_thread = Some(tid.clone());
                break;
            }
        }
        if let Some(tid) = resolved_thread {
            if decision == ApprovalDecision::AllowFullAccess {
                self.set_thread_work_mode_only(&tid, WorkMode::FullAccess);
            }
            self.refresh_local_approval_status(&tid);
        }
    }

    pub fn supports_session_approval(&self, card_id: &str) -> bool {
        self.local_approvals.get(card_id).map_or(
            !card_id.starts_with("local-hitl-") && !card_id.starts_with("room-hitl-"),
            |(_, approval)| approval.allow_session_choice().is_some(),
        )
    }

    pub fn supports_session_all_approval(&self, card_id: &str) -> bool {
        self.local_approvals
            .get(card_id)
            .is_some_and(|(_, approval)| approval.allow_session_all_choice().is_some())
    }

    pub(super) fn submit_local_answer_directive(
        &mut self,
        card_id: &str,
        display_note: &str,
        wire_answer: &str,
    ) {
        if let Some((thread_id, _)) = self.local_approvals.get(card_id).cloned() {
            if let Some(items) = self.timelines.get_mut(&thread_id) {
                for item in items.iter_mut() {
                    if let TimelineItem::AskUserCard {
                        id,
                        selected_ids,
                        custom_note,
                        ..
                    } = item
                        && id == card_id
                    {
                        selected_ids.clear();
                        *custom_note = display_note.to_owned();
                    }
                }
            }
            if let Some(handle) = self.local_sessions.get(&thread_id) {
                let _ = handle.resolve_with_answer(card_id, None, Some(wire_answer.to_owned()));
            }
            self.close_local_approval(card_id, ApprovalDecision::AllowOnce);
            return;
        }
        self.submit_local_answer(card_id, Some(display_note));
    }

    pub(super) fn submit_local_answer(&mut self, card_id: &str, custom_note: Option<&str>) {
        let clean_note = custom_note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some((thread_id, _)) = self.local_approvals.get(card_id).cloned() {
            let resolved_payload = self.timelines.get_mut(&thread_id).and_then(|items| {
                items.iter_mut().find_map(|item| {
                    if let TimelineItem::AskUserCard {
                        id,
                        options,
                        selected_ids,
                        custom_note: note_slot,
                        ..
                    } = item
                        && id == card_id
                    {
                        if let Some(ref note) = clean_note {
                            *note_slot = note.clone();
                        }
                        let selected_labels: Vec<String> = options
                            .iter()
                            .filter(|opt| selected_ids.iter().any(|sel| sel == &opt.id))
                            .map(|opt| opt.label.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                        let choice = if selected_ids.len() == 1 && note_slot.trim().is_empty() {
                            selected_ids.first().and_then(|s| s.parse::<usize>().ok())
                        } else {
                            None
                        };
                        let note_trimmed = note_slot.trim();
                        let answer = match (selected_labels.is_empty(), note_trimmed.is_empty()) {
                            (false, false) => {
                                Some(format!("{} — {}", selected_labels.join(", "), note_trimmed))
                            }
                            (false, true) => Some(selected_labels.join(", ")),
                            (true, false) => Some(note_trimmed.to_owned()),
                            (true, true) => None,
                        };
                        return Some((choice, answer));
                    }
                    None
                })
            });
            let (choice, answer) = resolved_payload.unwrap_or((None, clean_note));
            if let Some(handle) = self.local_sessions.get(&thread_id) {
                let _ = handle.resolve_with_answer(card_id, choice, answer);
            }
            self.close_local_approval(card_id, ApprovalDecision::AllowOnce);
            return;
        }
        // Fallback for orphaned AskUser cards restored after restart or closed turn.
        let mut resolved_thread: Option<ThreadId> = None;
        for (tid, items) in &mut self.timelines {
            let mut changed = false;
            for item in items.iter_mut().filter(|item| item.id() == card_id) {
                if let TimelineItem::AskUserCard {
                    submitted,
                    custom_note: note_slot,
                    ..
                } = item
                    && !*submitted
                {
                    if let Some(ref note) = clean_note {
                        *note_slot = note.clone();
                    }
                    *submitted = true;
                    changed = true;
                }
            }
            if changed {
                let _ = self.db.replace_thread_timeline(tid, items);
                resolved_thread = Some(tid.clone());
                break;
            }
        }
        if let Some(tid) = resolved_thread {
            self.refresh_local_approval_status(&tid);
        }
    }

    pub(super) fn resolve_and_close_room_approvals(
        &mut self,
        thread_id: &str,
        member_id: Option<&str>,
    ) {
        let card_ids: Vec<String> = self
            .local_approvals
            .iter()
            .filter(|(_, (owner, appr))| {
                owner == thread_id
                    && member_id.is_none_or(|mid| appr.member_id.as_deref() == Some(mid))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for card_id in card_ids {
            if let Some(handle) = self.local_sessions.get(thread_id) {
                let _ = handle.resolve_with_answer(&card_id, None, None);
            }
            self.close_local_approval(&card_id, ApprovalDecision::Deny);
        }
    }

    pub(super) fn close_local_approval(&mut self, card_id: &str, decision: ApprovalDecision) {
        let Some((thread_id, approval)) = self.local_approvals.remove(card_id) else {
            return;
        };
        if let Some(items) = self.timelines.get_mut(&thread_id) {
            for item in items.iter_mut().filter(|item| item.id() == card_id) {
                match item {
                    TimelineItem::ApprovalCard { resolution, .. } => *resolution = Some(decision),
                    TimelineItem::AskUserCard { submitted, .. } => *submitted = true,
                    _ => (),
                }
            }
            let _ = self.db.replace_thread_timeline(&thread_id, items);
        }
        if let Some(mid) = approval.member_id {
            let mut remaining_state: Option<RoomMemberState> = None;
            for (owner, other) in self.local_approvals.values() {
                if owner == &thread_id && other.member_id.as_deref() == Some(mid.as_str()) {
                    if other.allow_once_choice.is_some() {
                        remaining_state = Some(RoomMemberState::PendingApproval);
                        break;
                    }
                    remaining_state = Some(RoomMemberState::WaitingUserInput);
                }
            }
            if let Some(view) = self
                .room_member_runtime
                .get_mut(&(thread_id.clone(), mid))
            {
                view.state = remaining_state.unwrap_or_else(|| {
                    if view.active_turn_id.is_some() {
                        RoomMemberState::RunningTools
                    } else {
                        RoomMemberState::Idle
                    }
                });
            }
        }
        self.refresh_local_approval_status(&thread_id);
    }

    /// Returns the authoritative waiting status (`PendingApproval` or `WaitingUserInput`) whenever
    /// `thread_id` has an active unresolved approval or `ask_user` card in flight, so racing tool
    /// stream updates never overwrite the sidebar's waiting `?` indicator with a running blue dot.
    #[must_use]
    pub fn pending_interaction_status(&self, thread_id: &str) -> Option<SessionStatus> {
        let mut found_question = false;
        for (owner, approval) in self.local_approvals.values() {
            if owner != thread_id {
                continue;
            }
            if approval.allow_once_choice.is_some() {
                return Some(SessionStatus::PendingApproval);
            }
            found_question = true;
        }
        if let Some(items) = self.timelines.get(thread_id) {
            for item in items {
                match item {
                    TimelineItem::ApprovalCard {
                        resolution: None, ..
                    } => return Some(SessionStatus::PendingApproval),
                    TimelineItem::AskUserCard {
                        submitted: false, ..
                    } => found_question = true,
                    _ => {}
                }
            }
        }
        found_question.then_some(SessionStatus::WaitingUserInput)
    }

    fn refresh_local_approval_status(&mut self, thread_id: &str) {
        if self.is_room_thread(thread_id) {
            self.refresh_room_aggregate_status(thread_id);
            return;
        }
        let status = if let Some(waiting) = self.pending_interaction_status(thread_id) {
            waiting
        } else if self
            .local_sessions
            .get(thread_id)
            .is_some_and(|handle| handle.is_turn)
        {
            SessionStatus::RunningTools
        } else {
            SessionStatus::Idle
        };
        if let Some(thread) = self
            .threads
            .iter_mut()
            .find(|thread| thread.id == thread_id)
        {
            thread.status = status;
        }
    }

    pub(super) fn finish_local_session(&mut self, thread_id: &str, operation_id: &str) {
        let Some(is_room) = self
            .local_sessions
            .get(thread_id)
            .filter(|handle| handle.turn_id == operation_id)
            .map(|handle| handle.is_room)
        else {
            return;
        };
        self.disconnect_children(thread_id, operation_id);
        if let Some(jobs) = self.local_background_jobs.get_mut(thread_id) {
            for job in jobs.iter_mut() {
                job.alive = false;
            }
        }
        for ((owner, _), cache) in &mut self.background_job_outputs {
            if owner == thread_id {
                cache.alive = false;
                cache.loading = false;
            }
        }
        self.local_sessions.remove(thread_id);
        let pending: Vec<_> = self
            .local_approvals
            .iter()
            .filter(|(_, (owner, _))| owner == thread_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in pending {
            self.close_local_approval(&id, ApprovalDecision::Deny);
        }
        if is_room {
            self.finish_room_runtime(thread_id);
        }
    }
}

impl AppState {
    pub fn switch_local_scenario(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(scenario) = qioqio_profiles::canonical_scenario_alias(raw) else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Unknown session scenario", "未识别的会话场景"),
                Some(raw.to_owned()),
            );
            cx.notify();
            return;
        };
        self.start_local_action(
            LocalSessionAction::SwitchScenario {
                scenario: scenario.to_owned(),
            },
            cx,
        );
    }

    pub fn refresh_local_blackboard(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.store.active_thread_id.clone()
            && self.store.remote_ssh_target_for_thread(&tid).is_some()
        {
            self.sync_remote_thread_artifacts(tid, cx);
            return;
        }
        if self
            .store
            .active_thread_id
            .as_deref()
            .is_some_and(|id| self.store.is_room_thread(id))
        {
            self.store.refresh_blackboard_snapshot();
            cx.notify();
            return;
        }
        if self.store.active_harness_bridge.is_none()
            && self.store.active_thread_id.as_ref().is_some_and(|id| {
                !self.store.is_local_session_busy(id)
                    && self
                        .store
                        .thread_session_dir(id)
                        .join("events.jsonl")
                        .is_file()
            })
        {
            self.start_local_action(LocalSessionAction::ReadBlackboard, cx);
        }
    }

    pub fn add_local_blackboard_note(&mut self, raw: &str, cx: &mut Context<Self>) -> bool {
        let raw = raw.trim();
        if raw.is_empty() {
            return false;
        }
        let (key, value) = raw
            .split_once('=')
            .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
            .unwrap_or_else(|| (format!("note/{}", Uuid::new_v4()), raw.to_owned()));
        if key.is_empty() || key.len() > 256 {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Blackboard key must be 1–256 bytes",
                    "共享黑板键名长度需在 1–256 字节之间",
                ),
                None,
            );
            cx.notify();
            return false;
        }
        if self
            .store
            .active_thread_id
            .as_deref()
            .is_some_and(|id| {
                self.store.is_room_thread(id) && self.store.remote_ssh_target_for_thread(id).is_none()
            })
        {
            let ok = self.store.save_blackboard_entry(
                &key,
                &value,
                qioqio_core::BlackboardLayer::Working,
                qioqio_core::BlackboardEntryKind::Fact,
            );
            cx.notify();
            return ok;
        }
        self.start_local_action(LocalSessionAction::WriteBlackboard { key, value }, cx)
    }

    fn start_local_action(&mut self, action: LocalSessionAction, cx: &mut Context<Self>) -> bool {
        let Some(thread) = self.store.active_thread() else {
            return false;
        };
        let thread_id = thread.id.clone();
        let mode = thread.work_mode;
        let scenario_id = thread.scenario_id.clone();

        if self.store.active_harness_bridge.is_some() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Attached session manages its own runtime settings",
                    "当前已挂载的会话由远端或守护进程管理运行设置",
                ),
                None,
            );
            cx.notify();
            return false;
        }
        if self.store.is_local_session_busy(&thread_id)
            || self.store.compaction_in_flight.as_deref() == Some(thread_id.as_str())
        {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                tr(
                    locale,
                    "Wait for the active session operation to finish",
                    "请等待当前会话操作完成",
                ),
                None,
            );
            cx.notify();
            return false;
        }
        let remote_ssh_pair = self.store.remote_ssh_target_for_thread(&thread_id);
        let harness_bin = if remote_ssh_pair.is_some() {
            PathBuf::new()
        } else {
            let Some(bin) = self
                .store
                .resolved_harness_bin_override
                .clone()
                .filter(|path| path.is_file())
                .or_else(find_qioqio_harness_bin)
            else {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Warning,
                    tr(
                        locale,
                        "Local qioqio-harness is unavailable",
                        "未找到本地 qioqio-harness 执行程序",
                    ),
                    Some(
                        tr(
                            locale,
                            "Check Settings → Environment to verify the local runtime.",
                            "请在「设置 → 环境」检查本地运行时状态。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
                return false;
            };
            bin
        };
        let remote_ssh_target = remote_ssh_pair
            .map(|(host_spec, remote_wd)| self.build_remote_ssh_turn_target(host_spec, remote_wd, cx));
        let workdir = if remote_ssh_target.is_some() {
            PathBuf::new()
        } else {
            self.store.active_workdir().unwrap_or_else(|| {
                DesktopConfig::ensure_session_scratch_dir(&thread_id)
                    .unwrap_or_else(|_| DesktopConfig::session_scratch_dir(&thread_id))
            })
        };
        let session_dir = self.store.thread_session_dir(&thread_id);
        let profile_overlays = self
            .store
            .materialize_thread_module_overlay(&thread_id)
            .into_iter()
            .collect();
        let mut extra_env = self.store.live_turn_env_overrides.clone();
        if !extra_env.iter().any(|(k, _)| k == "QIOQIO_LANG") {
            extra_env.push((
                "QIOQIO_LANG".to_owned(),
                self.store.active_locale().tag().to_owned(),
            ));
        }
        if !extra_env
            .iter()
            .any(|(k, _)| k == "QIOQIO_SCENARIO_CAPABILITIES_JSON")
            && let Some(json) = self.store.config.scenario_capabilities_env_json()
        {
            extra_env.push(("QIOQIO_SCENARIO_CAPABILITIES_JSON".to_owned(), json));
        }
        let req = LiveTurnRequest {
            harness_bin,
            workdir,
            thread_id: thread_id.clone(),
            turn_id: format!("local-action-{}", Uuid::new_v4()),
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
            adaptive_plugins: false,
            extra_env,
            remote_ssh: remote_ssh_target,
        };
        let (handle, mut events) =
            spawn_local_harness_action(&self.store.runtime, req, mode, action);
        self.store.local_sessions.insert(thread_id.clone(), handle);
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Some(event) = events.recv().await {
                let done = matches!(event, LiveTurnEvent::SessionActionFinished { .. });
                if weak
                    .update(cx, |this, cx| {
                        this.store.apply_live_turn_event(event);
                        if done {
                            this.sync_bound_schedules_from_thread(&thread_id, cx);
                            let _ = this.drain_next_queued_for_thread(&thread_id, cx);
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
        true
    }
}
