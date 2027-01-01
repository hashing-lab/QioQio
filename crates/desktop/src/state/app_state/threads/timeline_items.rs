use super::*;

impl DesktopStore {
    pub fn toggle_terminal_drawer(&mut self) {
        let file_expanded = self.file_preview_expansion() == Some(true);
        self.set_file_preview_expanded(false);
        let leaving_review = std::mem::take(&mut self.diff_review_expanded)
            || std::mem::take(&mut self.blackboard_expanded)
            || std::mem::take(&mut self.fact_cloud_expanded)
            || std::mem::take(&mut self.research_expanded);
        self.terminal_open = leaving_review || file_expanded || !self.terminal_open;
    }

    pub fn toggle_right_dock(&mut self, tab: RightDockTab) {
        self.set_file_preview_expanded(false);
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        if self.right_dock_open && self.right_dock_tab == tab {
            self.right_dock_open = false;
        } else {
            self.right_dock_open = true;
            self.right_dock_tab = tab;
            if tab == RightDockTab::Blackboard {
                self.blackboard_ui.clear_unread();
                self.blackboard_ui.invalidate();
            } else if tab == RightDockTab::FactCloud {
                self.refresh_fact_cloud_snapshot();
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

    pub fn toggle_process_fold(&mut self, fold_key: &str) {
        if !self.expanded_process_folds.remove(fold_key) {
            self.expanded_process_folds.insert(fold_key.to_owned());
        }
    }

    /// Toggles the top-level completed-turn process fold (`turn_id`). When collapsing back to the
    /// single summary row, re-collapses inner thinking/tool segments so the fold stays cleanly shut.
    pub fn toggle_turn_process_fold(&mut self, turn_id: &str, fold_key: &str) {
        if self.expanded_process_folds.remove(fold_key) {
            if let Some(tid) = self.active_thread_id.clone() {
                if let Some(items) = self.timelines.get_mut(&tid) {
                    for item in items {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log_collapsed,
                            segments,
                            ..
                        } = item
                            && id == turn_id
                        {
                            *work_log_collapsed = true;
                            if let Some(tb) = thinking.as_mut() {
                                tb.expanded = false;
                            }
                            for seg in segments.iter_mut() {
                                match seg {
                                    TurnSegment::Thinking(tb) => tb.expanded = false,
                                    TurnSegment::ToolGroup { collapsed, .. } => *collapsed = true,
                                    _ => {}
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
                            turn.work_log_collapsed = true;
                            turn.thinking_expanded = false;
                            for seg in &mut turn.segments {
                                match seg {
                                    TurnSegment::Thinking(tb) => tb.expanded = false,
                                    TurnSegment::ToolGroup { collapsed, .. } => *collapsed = true,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        } else {
            self.expanded_process_folds.insert(fold_key.to_owned());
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
                        if !*work_log_collapsed {
                            self.expanded_process_folds.insert(format!("{turn_id}:full"));
                        }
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
            for item in items.iter_mut() {
                if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                    && id == card_id
                {
                    *resolution = Some(decision);
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
        if decision == ApprovalDecision::AllowFullAccess {
            self.set_active_thread_work_mode_only(WorkMode::FullAccess);
        }
        let next_status = match decision {
            ApprovalDecision::Deny => SessionStatus::Idle,
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowSessionAll
            | ApprovalDecision::AllowFullAccess => SessionStatus::Completed,
        };
        if let Some(bridge) = &self.active_harness_bridge {
            let approved = !matches!(decision, ApprovalDecision::Deny);
            let _ = bridge.resolve_hitl(card_id, approved, Some(decision.label().to_owned()));
        }
        self.set_active_status(next_status);
    }

    pub fn resolve_active_approval_key(&mut self, key: &str) -> bool {
        let visible_approval = if self.pending_dock_collapsed {
            None
        } else {
            let pending: Vec<&TimelineItem> = self
                .active_timeline()
                .iter()
                .filter(|item| {
                    matches!(
                        item,
                        TimelineItem::ApprovalCard {
                            resolution: None,
                            ..
                        } | TimelineItem::AskUserCard {
                            submitted: false,
                            ..
                        }
                    )
                })
                .collect();
            let selected = self
                .pending_dock_selected_id
                .as_deref()
                .and_then(|sel| pending.iter().find(|it| it.id() == sel))
                .copied()
                .or_else(|| pending.first().copied());
            match selected {
                Some(TimelineItem::ApprovalCard {
                    id,
                    tier,
                    resolution: None,
                    ..
                }) => Some((id.clone(), *tier)),
                _ => None,
            }
        };
        let Some((id, tier)) = visible_approval else {
            // Repeated Enter immediately after a high-risk denial is absorbed once so it cannot
            // accidentally submit a draft that was waiting underneath.
            if key == "enter" && self.high_risk_denial_enter_guard {
                self.high_risk_denial_enter_guard = false;
                return true;
            }
            self.high_risk_denial_enter_guard = false;
            return false;
        };
        let decision = match (tier, key) {
            (_, "escape" | "n") | (ApprovalTier::HighRisk, "enter") => ApprovalDecision::Deny,
            (ApprovalTier::Standard, "enter" | "y") => ApprovalDecision::AllowOnce,
            (ApprovalTier::Standard, "a") if self.supports_session_approval(&id) => ApprovalDecision::AllowSession,
            _ => return false,
        };
        self.high_risk_denial_enter_guard =
            tier == ApprovalTier::HighRisk && decision == ApprovalDecision::Deny;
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
        self.submit_ask_user_with_note(card_id, None);
    }

    pub fn submit_ask_user_with_note(&mut self, card_id: &str, custom_note: Option<String>) {
        let clean_note = custom_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if self.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.submit_local_answer(card_id, clean_note.as_deref());
            return;
        }
        // Daemon-attached ask-user cards (request ids `hitl-*`) must forward the chosen
        // option text / free reply back over the harness bridge, mirroring how local
        // sessions resolve `resolve_with_answer`.
        let mut daemon_answer: Option<String> = None;
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id,
                    options,
                    selected_ids,
                    custom_note: note_slot,
                    submitted,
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
                    daemon_answer = match (selected_labels.is_empty(), note_slot.trim().is_empty())
                    {
                        (false, false) => {
                            Some(format!("{} — {}", selected_labels.join(", "), note_slot.trim()))
                        }
                        (false, true) => Some(selected_labels.join(", ")),
                        (true, false) => Some(note_slot.trim().to_owned()),
                        (true, true) => None,
                    };
                    *submitted = true;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
        if card_id.starts_with("hitl-")
            && let Some(bridge) = &self.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, true, daemon_answer);
        }
        self.set_active_status(SessionStatus::Completed);
    }

    /// Skips an unresolved `AskUserCard` without selecting a preset option, instructing the agent
    /// to proceed using its recommended default / best judgment.
    pub fn skip_ask_user(&mut self, card_id: &str) {
        let locale = self.active_locale();
        let display_note = tr(
            locale,
            "Skipped (use recommended default)",
            "已跳过（采用默认建议继续）",
        )
        .to_owned();
        let wire_answer = tr(
            locale,
            "User skipped this question. Proceed using your recommended default / best judgment without re-asking.",
            "用户跳过了该问题，请直接采用你的推荐默认值继续，无需重复追问。",
        )
        .to_owned();
        self.clear_ask_user_selection(card_id);
        self.submit_ask_user_custom_directive(card_id, &display_note, &wire_answer);
    }

    /// Asks the agent to briefly explain each option's trade-offs in plain language and re-ask.
    pub fn explain_ask_user_options(&mut self, card_id: &str) {
        let locale = self.active_locale();
        let display_note = tr(
            locale,
            "Requested explanation of options",
            "请求先解释各选项",
        )
        .to_owned();
        let wire_answer = tr(
            locale,
            "Before I choose, please briefly explain each option's meaning, pros/cons, and when to pick it in plain language, then re-ask this question.",
            "在我选择之前，请先用通俗简洁的语言解释上述各个选项的含义、优缺点和适用场景，解释完后再重新向我提问确认。",
        )
        .to_owned();
        self.clear_ask_user_selection(card_id);
        self.submit_ask_user_custom_directive(card_id, &display_note, &wire_answer);
    }

    /// Interrupts the active turn and settles the pending `AskUserCard` immediately so the
    /// normal Composer and idle sidebar status restore cleanly.
    pub fn interrupt_ask_user(&mut self, card_id: &str) {
        let locale = self.active_locale();
        let interrupted_label = tr(locale, "Interrupted", "已中断").to_owned();
        let removed_approval = self.local_approvals.remove(card_id);
        let mut owner_member_id = removed_approval
            .as_ref()
            .and_then(|(_, appr)| appr.member_id.clone());
        let owner_tid = removed_approval
            .map(|(tid, _)| tid)
            .or_else(|| self.active_thread_id.clone());
        if let Some(ref tid) = owner_tid
            && let Some(handle) = self.local_sessions.get(tid)
        {
            let _ = handle.resolve_with_answer(card_id, None, None);
        }
        if let Some(ref tid) = owner_tid
            && let Some(items) = self.timelines.get_mut(tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id,
                    selected_ids,
                    custom_note,
                    submitted,
                    participant,
                    ..
                } = item
                    && id == card_id
                {
                    if owner_member_id.is_none() {
                        owner_member_id = participant.as_ref().map(|tag| tag.member_id.clone());
                    }
                    selected_ids.clear();
                    *custom_note = interrupted_label.clone();
                    *submitted = true;
                }
            }
            let _ = self.db.replace_thread_timeline(tid, items);
        }
        // Daemon-attached ask-user cards must resolve fail-closed (unanswered) so the
        // waiting HITL future never hangs; M18's refusal card then falls back to Skip.
        if card_id.starts_with("hitl-")
            && let Some(bridge) = &self.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, false, None);
        }
        self.pending_dock_collapsed = false;
        self.pending_dock_selected_id = None;
        if let Some(tid) = owner_tid {
            if self.is_room_thread(&tid)
                && let Some(mid) = owner_member_id
            {
                let _ = self.cancel_room_member(&tid, &mid);
            } else {
                self.stop_thread(&tid);
            }
        } else {
            self.stop_active_stream();
        }
    }

    fn clear_ask_user_selection(&mut self, card_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id, selected_ids, ..
                } = item
                    && id == card_id
                {
                    selected_ids.clear();
                }
            }
        }
    }

    fn submit_ask_user_custom_directive(
        &mut self,
        card_id: &str,
        display_note: &str,
        wire_answer: &str,
    ) {
        if self.local_approvals.contains_key(card_id)
            || card_id.starts_with("local-hitl-")
            || card_id.starts_with("room-hitl-")
        {
            self.submit_local_answer_directive(card_id, display_note, wire_answer);
            return;
        }
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::AskUserCard {
                    id,
                    custom_note,
                    submitted,
                    ..
                } = item
                    && id == card_id
                {
                    *custom_note = display_note.to_owned();
                    *submitted = true;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
        if card_id.starts_with("hitl-")
            && let Some(bridge) = &self.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, true, Some(wire_answer.to_owned()));
        }
        self.set_active_status(SessionStatus::Completed);
    }

    /// Returns the currently active unresolved `AskUserCard` ID when the active thread has a
    /// pending interactive question that is not collapsed.
    #[must_use]
    pub fn active_pending_ask_user_id(&self) -> Option<String> {
        if self.pending_dock_collapsed {
            return None;
        }
        let pending: Vec<&TimelineItem> = self
            .active_timeline()
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    TimelineItem::ApprovalCard {
                        resolution: None,
                        ..
                    } | TimelineItem::AskUserCard {
                        submitted: false,
                        ..
                    }
                )
            })
            .collect();
        if pending.is_empty() {
            return None;
        }
        let selected = self
            .pending_dock_selected_id
            .as_deref()
            .and_then(|sel| pending.iter().find(|it| it.id() == sel))
            .copied()
            .unwrap_or(pending[0]);
        match selected {
            TimelineItem::AskUserCard {
                id,
                submitted: false,
                ..
            } => Some(id.clone()),
            _ => None,
        }
    }

    #[must_use]
    pub fn ask_user_has_selection(&self, card_id: &str) -> bool {
        self.active_timeline().iter().any(|item| {
            matches!(
                item,
                TimelineItem::AskUserCard {
                    id,
                    selected_ids,
                    submitted: false,
                    ..
                } if id == card_id && !selected_ids.is_empty()
            )
        })
    }

    #[must_use]
    pub fn active_pending_ask_has_options(&self) -> Option<bool> {
        let ask_id = self.active_pending_ask_user_id()?;
        self.active_timeline().iter().find_map(|item| match item {
            TimelineItem::AskUserCard {
                id,
                options,
                submitted: false,
                ..
            } if *id == ask_id => Some(!options.is_empty()),
            _ => None,
        })
    }

    pub fn resolve_plan(&mut self, card_id: &str, approve: bool) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::ProposedPlanCard { id, status, .. } = item
                    && id == card_id
                {
                    *status = if approve {
                        PlanStatus::Approved
                    } else {
                        PlanStatus::Rejected
                    };
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
        if card_id.starts_with("hitl-")
            && let Some(bridge) = &self.active_harness_bridge
        {
            let _ = bridge.resolve_hitl(card_id, approve, None);
        }
        if approve {
            self.set_active_thread_work_mode_only(WorkMode::Act);
            self.set_active_status(SessionStatus::Completed);
        } else {
            self.set_active_status(SessionStatus::Idle);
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
        forked.synced_event_head_id = None;
        forked.pending_compaction_request_id = None;
        forked.resume_pending = false;
        forked.updated_at = local_hhmm_now();
        let now_ms = Utc::now().timestamp_millis();
        forked.created_at_ms = now_ms;
        forked.last_activity_ms = now_ms;

        let parent_backend = self.thread_agent_backend(&src_tid);
        forked.agent_backend = parent_backend;
        if let Some(cfg) = forked.room_config.as_mut() {
            // Never alias live task worktrees from the parent room into the fork.
            cfg.task_worktrees.clear();
        }
        let is_forked_room = forked.is_multi_agent_room();
        let _ = self.db.commit_thread_and_timeline(&forked, &forked_items);
        if is_forked_room {
            self.clone_and_truncate_forked_room_session(&src_tid, &new_tid, &src_items, cut_idx);
        }
        self.threads.insert(0, forked);
        self.timelines.insert(new_tid.clone(), forked_items);
        self.thread_backends.insert(new_tid.clone(), parent_backend);
        self.select_thread(&new_tid);
        Some(new_tid)
    }

    fn clone_and_truncate_forked_room_session(
        &self,
        src_tid: &str,
        new_tid: &str,
        src_items: &[TimelineItem],
        cut_idx: usize,
    ) {
        let src_dir = self.thread_session_dir(src_tid);
        let src_feed = src_dir.join("room_feed.jsonl");
        if !src_feed.is_file() {
            return;
        }
        let dst_dir = self.thread_session_dir(new_tid);
        if std::fs::create_dir_all(&dst_dir).is_err() {
            return;
        }
        let _ = std::fs::copy(&src_feed, dst_dir.join("room_feed.jsonl"));
        let src_members = src_dir.join("members");
        if src_members.is_dir()
            && let Ok(entries) = std::fs::read_dir(&src_members)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let dst_member = dst_dir.join("members").join(entry.file_name());
                let _ = std::fs::create_dir_all(&dst_member);
                for fname in ["events.jsonl", "events.jsonl.head"] {
                    let src_f = path.join(fname);
                    if src_f.is_file() {
                        let _ = std::fs::copy(&src_f, dst_member.join(fname));
                    }
                }
            }
        }
        // If there are user messages after `cut_idx`, rewind the forked copy before the first one.
        let next_user = src_items[cut_idx + 1..].iter().find_map(|item| match item {
            TimelineItem::UserMessage { id, text, .. } => Some((id.as_str(), text.as_str())),
            _ => None,
        });
        if let Some((next_msg_id, next_prompt)) = next_user {
            let user_ordinal = src_items[..=cut_idx]
                .iter()
                .filter(|it| matches!(it, TimelineItem::UserMessage { .. }))
                .count();
            let dst_feed = dst_dir.join("room_feed.jsonl");
            if let Some(target_seq) = qioqio_daemon::room_rewind::resolve_room_feed_target_seq(
                &dst_feed,
                None,
                Some(next_msg_id),
                user_ordinal,
                next_prompt,
            ) {
                let rt = self.runtime.clone();
                let _ = rt.block_on(qioqio_daemon::room_rewind::rewind_room_session_offline(
                    &dst_dir,
                    target_seq,
                ));
            }
        }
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
            if self.config.default_agent_backend != target {
                self.config.default_agent_backend = target;
                let _ = self.config.save(&self.config_path);
            }
            if let Some(tid) = self.active_thread_id.clone() {
                self.set_thread_agent_backend(&tid, target);
                let resolved_model = self.preferred_model_for_backend(target);
                let resolved_limit = self.known_model_context_limit(&resolved_model);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && (t.model_id != resolved_model || t.context_limit_tokens != resolved_limit)
                {
                    t.model_id = resolved_model;
                    t.context_limit_tokens = resolved_limit;
                    let _ = self.db.upsert_thread(t);
                }
            }
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            }
            self.reconcile_active_reasoning_effort();
            self.pending_agent_switch = None;
            return true;
        }

        let Some(src_tid) = self.active_thread_id.clone() else {
            self.active_agent_backend = target;
            if self.config.default_agent_backend != target {
                self.config.default_agent_backend = target;
                let _ = self.config.save(&self.config_path);
            }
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
