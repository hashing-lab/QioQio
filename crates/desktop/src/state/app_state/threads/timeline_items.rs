use super::*;

impl DesktopStore {
    pub fn toggle_terminal_drawer(&mut self) {
        let file_expanded = self.file_preview_expansion() == Some(true);
        self.set_file_preview_expanded(false);
        let leaving_review = std::mem::take(&mut self.diff_review_expanded)
            || std::mem::take(&mut self.blackboard_expanded)
            || std::mem::take(&mut self.research_expanded);
        self.terminal_open = leaving_review || file_expanded || !self.terminal_open;
    }

    pub fn toggle_right_dock(&mut self, tab: RightDockTab) {
        self.set_file_preview_expanded(false);
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.research_expanded = false;
        if self.right_dock_open && self.right_dock_tab == tab {
            self.right_dock_open = false;
        } else {
            self.right_dock_open = true;
            self.right_dock_tab = tab;
            if tab == RightDockTab::Blackboard {
                self.blackboard_ui.clear_unread();
                self.blackboard_ui.invalidate();
            } else if tab == RightDockTab::Research {
                self.research_ui.invalidate();
            }
        }
    }

    pub fn toggle_thinking_expanded(&mut self, item_id: &str) {
        self.user_toggled_thinking
            .insert((item_id.to_owned(), None));
        if let Some(tid) = self.active_thread_id.clone() {
            if let Some(items) = self.timelines.get_mut(&tid) {
                for item in items {
                    if let TimelineItem::AssistantTurn {
                        id,
                        thinking,
                        segments,
                        ..
                    } = item
                        && id == item_id
                    {
                        if let Some(tb) = thinking.as_mut() {
                            tb.expanded = !tb.expanded;
                        }
                        for seg in segments.iter_mut() {
                            if let TurnSegment::Thinking(tb) = seg {
                                tb.expanded = !tb.expanded;
                            }
                        }
                    }
                }
            }
            for ((rt_tid, _), view) in &mut self.room_member_runtime {
                if rt_tid != &tid {
                    continue;
                }
                for turn in &mut view.private_turns {
                    if turn.id == item_id {
                        turn.thinking_expanded = !turn.thinking_expanded;
                        for seg in &mut turn.segments {
                            if let TurnSegment::Thinking(tb) = seg {
                                tb.expanded = !tb.expanded;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_thinking_segment_expanded(&mut self, turn_id: &str, seg_idx: usize) {
        self.user_toggled_thinking
            .insert((turn_id.to_owned(), Some(seg_idx)));
        if let Some(tid) = self.active_thread_id.clone() {
            if let Some(items) = self.timelines.get_mut(&tid) {
                for item in items {
                    if let TimelineItem::AssistantTurn {
                        id,
                        thinking,
                        segments,
                        ..
                    } = item
                        && id == turn_id
                    {
                        if let Some(TurnSegment::Thinking(tb)) = segments.get_mut(seg_idx) {
                            tb.expanded = !tb.expanded;
                            if let Some(top) = thinking.as_mut() {
                                top.expanded = tb.expanded;
                            }
                        } else if let Some(tb) = thinking.as_mut() {
                            tb.expanded = !tb.expanded;
                        }
                    }
                }
            }
            for ((rt_tid, _), view) in &mut self.room_member_runtime {
                if rt_tid != &tid {
                    continue;
                }
                for turn in &mut view.private_turns {
                    if turn.id == turn_id {
                        if let Some(TurnSegment::Thinking(tb)) = turn.segments.get_mut(seg_idx) {
                            tb.expanded = !tb.expanded;
                            turn.thinking_expanded = tb.expanded;
                        } else {
                            turn.thinking_expanded = !turn.thinking_expanded;
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_handoff_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::SessionHandoff { id, expanded, .. } = item
                    && id == item_id
                {
                    *expanded = !*expanded;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    pub fn toggle_compaction_card_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::ContextCompaction { id, expanded, .. } = item
                    && id == item_id
                {
                    *expanded = !*expanded;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    pub fn toggle_work_log_collapsed(&mut self, turn_id: &str) {
        if let Some(tid) = self.active_thread_id.clone() {
            if let Some(items) = self.timelines.get_mut(&tid) {
                for item in items {
                    if let TimelineItem::AssistantTurn {
                        id,
                        work_log_collapsed,
                        segments,
                        ..
                    } = item
                        && id == turn_id
                    {
                        *work_log_collapsed = !*work_log_collapsed;
                        for seg in segments.iter_mut() {
                            if let TurnSegment::ToolGroup { collapsed, .. } = seg {
                                *collapsed = *work_log_collapsed;
                            }
                        }
                    }
                }
            }
            for ((rt_tid, _), view) in &mut self.room_member_runtime {
                if rt_tid != &tid {
                    continue;
                }
                for turn in &mut view.private_turns {
                    if turn.id == turn_id {
                        turn.work_log_collapsed = !turn.work_log_collapsed;
                        for seg in &mut turn.segments {
                            if let TurnSegment::ToolGroup { collapsed, .. } = seg {
                                *collapsed = turn.work_log_collapsed;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_tool_group_collapsed(&mut self, turn_id: &str, group_id: &str) {
        if let Some(tid) = self.active_thread_id.clone() {
            if let Some(items) = self.timelines.get_mut(&tid) {
                for item in items {
                    if let TimelineItem::AssistantTurn {
                        id,
                        work_log_collapsed,
                        segments,
                        ..
                    } = item
                        && id == turn_id
                    {
                        let mut toggled = false;
                        for seg in segments.iter_mut() {
                            if let TurnSegment::ToolGroup {
                                id: gid,
                                collapsed,
                                ..
                            } = seg
                                && gid == group_id
                            {
                                *collapsed = !*collapsed;
                                toggled = true;
                            }
                        }
                        if !toggled {
                            *work_log_collapsed = !*work_log_collapsed;
                        }
                    }
                }
            }
            for ((rt_tid, _), view) in &mut self.room_member_runtime {
                if rt_tid != &tid {
                    continue;
                }
                for turn in &mut view.private_turns {
                    if turn.id == turn_id {
                        let mut toggled = false;
                        for seg in &mut turn.segments {
                            if let TurnSegment::ToolGroup {
                                id: gid,
                                collapsed,
                                ..
                            } = seg
                                && gid == group_id
                            {
                                *collapsed = !*collapsed;
                                toggled = true;
                            }
                        }
                        if !toggled {
                            turn.work_log_collapsed = !turn.work_log_collapsed;
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_work_log_entry_expanded(&mut self, turn_id: &str, entry_id: &str) {
        if let Some(tid) = self.active_thread_id.clone() {
            if let Some(items) = self.timelines.get_mut(&tid) {
                for item in items {
                    if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                        && id == turn_id
                    {
                        for entry in work_log {
                            if entry.id == entry_id {
                                entry.expanded = !entry.expanded;
                            }
                        }
                    }
                }
            }
            for ((rt_tid, _), view) in &mut self.room_member_runtime {
                if rt_tid != &tid {
                    continue;
                }
                for turn in &mut view.private_turns {
                    if turn.id == turn_id {
                        for entry in &mut turn.tools {
                            if entry.id == entry_id {
                                entry.expanded = !entry.expanded;
                            }
                        }
                    }
                }
                for entry in &mut view.recent_tools {
                    if entry.id == entry_id {
                        entry.expanded = !entry.expanded;
                    }
                }
            }
        }
    }

    pub fn resolve_approval(&mut self, card_id: &str, decision: ApprovalDecision) {
        if self.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.resolve_local_approval(card_id, decision);
            return;
        }
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                    && id == card_id
                {
                    *resolution = Some(decision);
                }
            }
        }
        let next_status = match decision {
            ApprovalDecision::Deny => SessionStatus::Idle,
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowSessionAll => SessionStatus::Completed,
        };
        if let Some(bridge) = &self.active_harness_bridge {
            let approved = !matches!(decision, ApprovalDecision::Deny);
            let _ = bridge.resolve_hitl(card_id, approved, Some(decision.label().to_owned()));
        }
        self.set_active_status(next_status);
        self.push_toast(
            match decision {
                ApprovalDecision::Deny => ToastLevel::Warning,
                _ => ToastLevel::Success,
            },
            format!("Approval: {}", decision.label()),
            None,
        );
    }

    pub fn resolve_active_approval_key(&mut self, key: &str) -> bool {
        if !self.approvals_drawer_open {
            return false;
        }
        let Some((id, tier)) = self.active_timeline().iter().rev().find_map(|item| match item {
            TimelineItem::ApprovalCard { id, tier, resolution: None, .. } => Some((id.clone(), *tier)),
            _ => None,
        }) else {
            // Repeated Enter after a high-risk denial must stay in the approval
            // drawer so it cannot submit a draft that was waiting underneath.
            return key == "enter" && self.active_timeline().iter().rev().find_map(|item| match item {
                TimelineItem::ApprovalCard { tier, resolution, .. } => Some(
                    *tier == ApprovalTier::HighRisk && *resolution == Some(ApprovalDecision::Deny),
                ),
                _ => None,
            }).unwrap_or(false);
        };
        let decision = match (tier, key) {
            (_, "escape" | "n") | (ApprovalTier::HighRisk, "enter") => ApprovalDecision::Deny,
            (ApprovalTier::Standard, "enter" | "y") => ApprovalDecision::AllowOnce,
            (ApprovalTier::Standard, "a") if self.supports_session_approval(&id) => ApprovalDecision::AllowSession,
            _ => return false,
        };
        self.resolve_approval(&id, decision);
        true
    }

    pub fn toggle_ask_user_option(&mut self, card_id: &str, option_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard {
                    id,
                    multi_select,
                    selected_ids,
                    submitted,
                    ..
                } = item
                    && id == card_id
                    && !*submitted
                {
                    if *multi_select {
                        if let Some(pos) = selected_ids.iter().position(|x| x == option_id) {
                            selected_ids.remove(pos);
                        } else {
                            selected_ids.push(option_id.to_string());
                        }
                    } else {
                        selected_ids.clear();
                        selected_ids.push(option_id.to_string());
                    }
                }
            }
        }
    }

    pub fn submit_ask_user(&mut self, card_id: &str) {
        if self.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.submit_local_answer(card_id);
            return;
        }
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard { id, submitted, .. } = item
                    && id == card_id
                {
                    *submitted = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Completed);
        self.push_toast(ToastLevel::Success, "Submitted answer to agent", None);
    }

    pub fn resolve_plan(&mut self, card_id: &str, approve: bool) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ProposedPlanCard {
                    id, status, steps, ..
                } = item
                    && id == card_id
                {
                    if approve {
                        *status = PlanStatus::Approved;
                        for step in steps {
                            step.completed = true;
                        }
                    } else {
                        *status = PlanStatus::Rejected;
                    }
                }
            }
        }
        if approve {
            self.set_active_work_mode(WorkMode::Act);
            self.set_active_status(SessionStatus::Completed);
            self.push_toast(
                ToastLevel::Success,
                "Plan approved — switched to Act mode",
                None,
            );
        } else {
            self.set_active_status(SessionStatus::Idle);
            self.push_toast(ToastLevel::Info, "Requested plan revision", None);
        }
    }

    /// Forks the active thread up through `item_id` into a brand-new branch thread and switches to it.
    pub fn fork_thread_at_item(&mut self, item_id: &str) -> Option<String> {
        let src_tid = self.active_thread_id.clone()?;
        let src_thread = self.threads.iter().find(|t| t.id == src_tid)?.clone();
        let src_items = self.timelines.get(&src_tid)?.clone();
        let cut_idx = src_items.iter().position(|item| item.id() == item_id)?;
        let forked_items = src_items[..=cut_idx].to_vec();
        let new_tid = format!("th-fork-{}", &Uuid::new_v4().to_string()[..8]);
        let title = if src_thread.title.starts_with("Fork · ") {
            src_thread.title.clone()
        } else {
            format!("Fork · {}", src_thread.title)
        };
        let mut forked = src_thread;
        forked.id = new_tid.clone();
        forked.title = title;
        forked.status = SessionStatus::Idle;
        forked.pinned = false;
        forked.pinned_at_ms = 0;
        forked.archived = false;
        forked.archived_at_ms = 0;
        forked.unread = false;
        forked.updated_at = local_hhmm_now();
        let now_ms = Utc::now().timestamp_millis();
        forked.created_at_ms = now_ms;
        forked.last_activity_ms = now_ms;

        let parent_backend = self.thread_agent_backend(&src_tid);
        forked.agent_backend = parent_backend;
        let _ = self.db.upsert_thread(&forked);
        self.threads.insert(0, forked);
        self.timelines.insert(new_tid.clone(), forked_items);
        self.thread_backends.insert(new_tid.clone(), parent_backend);
        self.select_thread(&new_tid);
        self.push_toast(
            ToastLevel::Success,
            "Forked thread",
            Some("Branched conversation from selected reply".to_owned()),
        );
        Some(new_tid)
    }

    /// Returns true if the currently active thread already contains conversation messages.
    #[must_use]
    pub fn active_thread_has_messages(&self) -> bool {
        self.active_timeline().iter().any(|item| {
            matches!(
                item,
                TimelineItem::UserMessage { .. }
                    | TimelineItem::SessionHandoff { .. }
                    | TimelineItem::AssistantTurn { .. }
            )
        })
    }

    /// Requests switching execution agent to `target`.
    /// - If the active thread is empty (no messages yet), switches immediately and returns `true`.
    /// - If the active thread already has conversation messages, does NOT mutate the active session's
    ///   agent; instead populates `pending_agent_switch` so the UI opens the secondary confirmation
    ///   dialog explaining that switching starts a new session with auto-compressed context.
    pub fn request_agent_backend_switch(&mut self, target: AgentBackend) -> bool {
        if target == self.active_agent_backend {
            self.pending_agent_switch = None;
            return true;
        }
        if !self.active_thread_has_messages() {
            self.active_agent_backend = target;
            if let Some(tid) = self.active_thread_id.clone() {
                self.set_thread_agent_backend(&tid, target);
                let resolved_model = self.effective_turn_model_id(&tid, target);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.model_id != resolved_model
                {
                    t.model_id = resolved_model;
                    let _ = self.db.upsert_thread(t);
                }
            }
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            } else {
                self.reconcile_active_reasoning_effort();
            }
            self.pending_agent_switch = None;
            self.push_toast(
                ToastLevel::Info,
                format!("Agent -> {}", target.display_name()),
                None,
            );
            return true;
        }

        let Some(src_tid) = self.active_thread_id.clone() else {
            self.active_agent_backend = target;
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            }
            return true;
        };
        let src_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Current session".to_owned());
        let timeline = self.active_timeline();
        let mut message_count = 0usize;
        let mut turn_count = 0usize;
        for item in timeline {
            match item {
                TimelineItem::UserMessage { .. } => {
                    message_count += 1;
                    turn_count += 1;
                }
                TimelineItem::AssistantTurn { .. } => {
                    message_count += 1;
                }
                _ => {}
            }
        }
        let preview_summary =
            self.build_session_handoff_prompt(&src_tid, self.active_agent_backend, target);
        self.pending_agent_switch = Some(PendingAgentSwitch {
            from_backend: self.active_agent_backend,
            to_backend: target,
            source_thread_id: src_tid,
            source_title: src_title,
            message_count,
            turn_count,
            preview_summary,
        });
        false
    }
}
