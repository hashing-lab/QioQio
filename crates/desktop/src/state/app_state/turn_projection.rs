use super::*;

/// Number of subsequent content items emitted after a completed thinking block before it
/// auto-collapses, giving the user time to read reasoning before it folds away.
pub const THINKING_AUTO_COLLAPSE_AFTER_ITEMS: usize = 5;

#[derive(Clone, Debug)]
pub(crate) struct ActiveTurnTiming {
    pub started_at: std::time::Instant,
    pub thinking_started_at: Option<std::time::Instant>,
    pub thinking_ended_at: Option<std::time::Instant>,
    pub raw_thinking_buf: String,
}

impl ActiveTurnTiming {
    pub(crate) fn start_now() -> Self {
        Self {
            started_at: std::time::Instant::now(),
            thinking_started_at: None,
            thinking_ended_at: None,
            raw_thinking_buf: String::new(),
        }
    }

    pub(crate) fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub(crate) fn mark_thinking_started(&mut self) {
        if self.thinking_started_at.is_none() {
            self.thinking_started_at = Some(std::time::Instant::now());
        }
    }

    pub(crate) fn finish_thinking_ms(&mut self) -> u64 {
        let end = *self
            .thinking_ended_at
            .get_or_insert_with(std::time::Instant::now);
        self.thinking_started_at
            .map_or(0, |start| end.saturating_duration_since(start).as_millis() as u64)
    }

    /// Finalizes the current thinking burst's wall-clock duration and resets the raw thinking
    /// buffer so any subsequent thinking burst later in the same turn is timed independently.
    pub(crate) fn finish_and_reset_thinking_ms(&mut self) -> u64 {
        let ms = self.finish_thinking_ms();
        self.thinking_started_at = None;
        self.thinking_ended_at = None;
        self.raw_thinking_buf.clear();
        ms
    }
}

/// Merges an incoming `WorkLogEntry` update (`tool_call_delta` -> `tool_call` -> `tool_result`)
/// into an existing entry with the same `call_id` without losing previously captured arguments,
/// targets, diff stats, or user expand state.
pub(crate) fn merge_work_log_entry(existing: &mut WorkLogEntry, incoming: WorkLogEntry) {
    // Upgrade generic/default kind when incoming carries a richer target or specific kind.
    if !incoming.target.trim().is_empty() {
        existing.target = incoming.target;
        existing.kind = incoming.kind;
    } else if existing.target.trim().is_empty() && incoming.kind != ToolKind::Mcp {
        existing.kind = incoming.kind;
    }
    let incoming_title_trimmed = incoming.title.trim();
    let incoming_title_unquoted = incoming_title_trimmed.trim_matches('"').trim();
    let incoming_is_placeholder = incoming_title_unquoted.is_empty()
        || incoming_title_unquoted.eq_ignore_ascii_case("undefined")
        || incoming_title_unquoted.eq_ignore_ascii_case("null");
    if !incoming_is_placeholder
        && (existing.title.trim().is_empty()
            || incoming.status == ToolStatus::Running
            || existing.title.eq_ignore_ascii_case("acp_tool")
            || existing.title.eq_ignore_ascii_case("tool")
            || existing
                .title
                .trim()
                .trim_matches('"')
                .eq_ignore_ascii_case("undefined"))
    {
        existing.title = incoming.title;
    }
    existing.status = incoming.status;
    if incoming.duration_ms > 0 {
        existing.duration_ms = incoming.duration_ms;
    }
    if !incoming.summary.trim().is_empty() {
        existing.summary = incoming.summary;
    }
    if !incoming.detail_output.trim().is_empty() {
        existing.detail_output = incoming.detail_output;
    }
    if incoming.diff_stats.is_some() {
        existing.diff_stats = incoming.diff_stats;
    }
    if incoming.delegated_agent.is_some() {
        existing.delegated_agent = incoming.delegated_agent;
    }
}

pub(crate) fn upsert_thinking_segment(
    segments: &mut Vec<TurnSegment>,
    cleaned_text: String,
    duration_ms: u64,
) -> bool {
    if let Some(TurnSegment::Thinking(tb)) = segments.last_mut()
        && tb.is_active
    {
        tb.text = cleaned_text;
        tb.duration_ms = duration_ms;
        return false;
    }
    segments.push(TurnSegment::Thinking(ThinkingBlock {
        text: cleaned_text,
        duration_ms,
        expanded: true,
        is_active: true,
    }));
    true
}

/// Appends a streaming thinking delta directly onto the active thinking segment in amortized
/// `O(|delta|)` time once initial heartbeat prefixes have already been stripped.
pub(crate) fn append_thinking_segment_delta(
    segments: &mut Vec<TurnSegment>,
    delta: &str,
    duration_ms: u64,
) -> bool {
    if let Some(TurnSegment::Thinking(tb)) = segments.last_mut()
        && tb.is_active
    {
        tb.text.push_str(delta);
        tb.duration_ms = duration_ms;
        return false;
    }
    segments.push(TurnSegment::Thinking(ThinkingBlock {
        text: delta.to_owned(),
        duration_ms,
        expanded: true,
        is_active: true,
    }));
    true
}

/// Marks any currently streaming thinking block as finished (`is_active = false`) and stamps
/// its wall-clock duration while keeping it expanded so the user can finish reading it.
/// Automatic folding is handled by [`auto_collapse_aged_thinking`] once
/// [`THINKING_AUTO_COLLAPSE_AFTER_ITEMS`] subsequent content items have been emitted.
pub(crate) fn collapse_active_thinking(
    thinking: &mut Option<ThinkingBlock>,
    segments: &mut [TurnSegment],
    duration_override_ms: Option<u64>,
) {
    if let Some(tb) = thinking.as_mut()
        && tb.is_active
    {
        tb.is_active = false;
        if let Some(ms) = duration_override_ms.filter(|&m| m > 0) {
            tb.duration_ms = ms;
        }
    }
    for seg in segments.iter_mut() {
        if let TurnSegment::Thinking(tb) = seg
            && tb.is_active
        {
            tb.is_active = false;
            if let Some(ms) = duration_override_ms.filter(|&m| m > 0) {
                tb.duration_ms = ms;
            }
        }
    }
}

/// Auto-collapses finished, non-user-toggled thinking blocks in `segments` once at least
/// `after_items` subsequent content segments have been emitted after them.
pub(crate) fn auto_collapse_aged_thinking_segments(
    turn_id: &str,
    segments: &mut [TurnSegment],
    user_toggled: &HashSet<(String, Option<usize>)>,
    after_items: usize,
) -> Option<bool> {
    let mut following = 0usize;
    let mut last_thinking_expanded = None;
    for (seg_idx, seg) in segments.iter_mut().enumerate().rev() {
        match seg {
            TurnSegment::Thinking(tb) => {
                if !tb.is_active
                    && tb.expanded
                    && following >= after_items
                    && !user_toggled.contains(&(turn_id.to_owned(), Some(seg_idx)))
                    && !user_toggled.contains(&(turn_id.to_owned(), None))
                {
                    tb.expanded = false;
                }
                if last_thinking_expanded.is_none() {
                    last_thinking_expanded = Some(tb.expanded);
                }
                if !sanitize_thinking_text(&tb.text).is_empty() {
                    following += 1;
                }
            }
            TurnSegment::Markdown { text, .. } => {
                if !text.trim().is_empty() {
                    following += 1;
                }
            }
            TurnSegment::ToolGroup { entry_ids, .. } => {
                if !entry_ids.is_empty() {
                    following += 1;
                }
            }
            TurnSegment::Interaction { item_id } => {
                if !item_id.is_empty() {
                    following += 1;
                }
            }
        }
    }
    last_thinking_expanded
}

/// Auto-collapses finished, non-user-toggled thinking blocks across a thread's entire timeline
/// once at least `after_items` subsequent content items (segments or later timeline entries)
/// have been emitted after them. Returns the timeline indices whose collapse state changed.
pub(crate) fn auto_collapse_aged_thinking(
    items: &mut [TimelineItem],
    user_toggled: &HashSet<(String, Option<usize>)>,
    after_items: usize,
) -> Vec<usize> {
    let has_interaction_cards = items.iter().any(|item| {
        matches!(
            item,
            TimelineItem::ApprovalCard { .. } | TimelineItem::AskUserCard { .. }
        )
    });
    let mut anchored_ids: HashSet<String> = HashSet::new();
    if has_interaction_cards {
        for item in items.iter() {
            if let TimelineItem::AssistantTurn { segments, .. } = item {
                for seg in segments {
                    if let TurnSegment::Interaction { item_id } = seg {
                        anchored_ids.insert(item_id.clone());
                    }
                }
            }
        }
    }

    let mut changed_indices = Vec::new();
    let mut following = 0usize;
    for (item_idx, item) in items.iter_mut().enumerate().rev() {
        let mut item_changed = false;
        match item {
            TimelineItem::AssistantTurn {
                id,
                thinking,
                work_log,
                markdown,
                segments,
                ..
            } => {
                if !segments.is_empty() {
                    let mut latest_tb_expanded = None;
                    for (seg_idx, seg) in segments.iter_mut().enumerate().rev() {
                        match seg {
                            TurnSegment::Thinking(tb) => {
                                if !tb.is_active
                                    && tb.expanded
                                    && following >= after_items
                                    && !user_toggled.contains(&(id.clone(), Some(seg_idx)))
                                    && !user_toggled.contains(&(id.clone(), None))
                                {
                                    tb.expanded = false;
                                    item_changed = true;
                                }
                                if latest_tb_expanded.is_none() {
                                    latest_tb_expanded = Some(tb.expanded);
                                }
                                if !sanitize_thinking_text(&tb.text).is_empty() {
                                    following += 1;
                                }
                            }
                            TurnSegment::Markdown { text, .. } => {
                                if !text.trim().is_empty() {
                                    following += 1;
                                }
                            }
                            TurnSegment::ToolGroup { entry_ids, .. } => {
                                if !entry_ids.is_empty() {
                                    following += 1;
                                }
                            }
                            TurnSegment::Interaction { item_id } => {
                                if !item_id.is_empty() {
                                    following += 1;
                                }
                            }
                        }
                    }
                    if let Some(top) = thinking.as_mut() {
                        if let Some(exp) = latest_tb_expanded {
                            if top.expanded != exp {
                                top.expanded = exp;
                                item_changed = true;
                            }
                        } else if !top.is_active
                            && top.expanded
                            && following >= after_items
                            && !user_toggled.contains(&(id.clone(), None))
                        {
                            top.expanded = false;
                            item_changed = true;
                        }
                    }
                } else {
                    if !markdown.trim().is_empty() {
                        following += 1;
                    }
                    if !work_log.is_empty() {
                        following += 1;
                    }
                    if let Some(tb) = thinking.as_mut() {
                        if !tb.is_active
                            && tb.expanded
                            && following >= after_items
                            && !user_toggled.contains(&(id.clone(), None))
                        {
                            tb.expanded = false;
                            item_changed = true;
                        }
                        if !sanitize_thinking_text(&tb.text).is_empty() {
                            following += 1;
                        }
                    }
                }
            }
            TimelineItem::UserMessage { .. }
            | TimelineItem::SessionHandoff { .. }
            | TimelineItem::ContextCompaction { .. }
            | TimelineItem::ProposedPlanCard { .. }
            | TimelineItem::ScheduleProposalCard { .. }
            | TimelineItem::CheckpointMarker { .. }
            | TimelineItem::ErrorBanner { .. } => {
                following += 1;
            }
            TimelineItem::ApprovalCard { id, .. } | TimelineItem::AskUserCard { id, .. } => {
                if !anchored_ids.contains(id) {
                    following += 1;
                }
            }
        }
        if item_changed {
            changed_indices.push(item_idx);
        }
    }
    changed_indices
}

pub(crate) fn upsert_work_log_and_segment(
    work_log: &mut Vec<WorkLogEntry>,
    segments: &mut Vec<TurnSegment>,
    entry: WorkLogEntry,
) {
    let entry_id = entry.id.clone();
    if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry_id) {
        merge_work_log_entry(existing, entry);
    } else {
        work_log.push(entry);
    }
    let already_grouped = segments.iter().any(|seg| {
        matches!(seg, TurnSegment::ToolGroup { entry_ids, .. } if entry_ids.iter().any(|id| id == &entry_id))
    });
    if !already_grouped {
        if let Some(TurnSegment::ToolGroup { entry_ids, .. }) = segments.last_mut() {
            entry_ids.push(entry_id);
        } else {
            let group_id = format!("grp-{}", segments.len());
            segments.push(TurnSegment::ToolGroup {
                id: group_id,
                entry_ids: vec![entry_id],
                collapsed: false,
            });
        }
    }
}

pub(crate) fn append_markdown_segment(segments: &mut Vec<TurnSegment>, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if let Some(TurnSegment::Markdown { text, .. }) = segments.last_mut() {
        text.push_str(chunk);
    } else {
        let seg_id = format!("md-{}", segments.len());
        segments.push(TurnSegment::Markdown {
            id: seg_id,
            text: chunk.to_owned(),
        });
    }
}

pub(crate) fn collapse_finished_tool_groups(
    work_log: &[WorkLogEntry],
    work_log_collapsed: &mut bool,
    segments: &mut [TurnSegment],
) {
    if !work_log.is_empty() && work_log.iter().all(|e| e.status != ToolStatus::Running) {
        *work_log_collapsed = true;
    }
    for seg in segments.iter_mut() {
        if let TurnSegment::ToolGroup {
            entry_ids,
            collapsed,
            ..
        } = seg
        {
            let all_done = entry_ids.iter().all(|eid| {
                work_log
                    .iter()
                    .find(|e| e.id == *eid)
                    .is_none_or(|e| e.status != ToolStatus::Running)
            });
            if all_done {
                *collapsed = true;
            }
        }
    }
}

pub(crate) fn append_interaction_segment(segments: &mut Vec<TurnSegment>, item_id: String) {
    if segments.iter().any(
        |seg| matches!(seg, TurnSegment::Interaction { item_id: existing } if existing == &item_id),
    ) {
        return;
    }
    segments.push(TurnSegment::Interaction { item_id });
}

/// Inserts a non-streaming timeline card (such as a manual `CheckpointMarker` or sibling
/// `ErrorBanner`) before any trailing actively-streaming `AssistantTurn`, so auto-scrolling
/// during live output never pins the card underneath the streaming cursor above the composer.
pub(crate) fn insert_before_trailing_streaming_turn(
    items: &mut Vec<TimelineItem>,
    card: TimelineItem,
) {
    if let Some(pos) = items
        .iter()
        .rposition(|it| matches!(it, TimelineItem::AssistantTurn { is_streaming: true, .. }))
    {
        items.insert(pos, card);
    } else {
        items.push(card);
    }
}

/// Anchors an interaction card (`ApprovalCard` / `AskUserCard`) at the current chronological
/// point inside the active streaming `AssistantTurn` (matching `member_id` for Room threads).
pub(crate) fn anchor_interaction_in_active_turn(
    items: &mut [TimelineItem],
    member_id: Option<&str>,
    item_id: &str,
) {
    let target = items.iter_mut().rev().find(|item| {
        if let TimelineItem::AssistantTurn {
            is_streaming: true,
            participant,
            ..
        } = item
        {
            match member_id {
                Some(mid) => participant
                    .as_ref()
                    .is_some_and(|tag| tag.member_id == mid),
                None => true,
            }
        } else {
            false
        }
    });
    if let Some(TimelineItem::AssistantTurn {
        thinking,
        work_log,
        work_log_collapsed,
        markdown,
        segments,
        ..
    }) = target
    {
        if segments.is_empty() {
            if let Some(tb) = thinking.clone()
                && !sanitize_thinking_text(&tb.text).is_empty()
            {
                segments.push(TurnSegment::Thinking(tb));
            }
            if !work_log.is_empty() {
                segments.push(TurnSegment::ToolGroup {
                    id: "tg-pre-interaction".to_owned(),
                    entry_ids: work_log.iter().map(|e| e.id.clone()).collect(),
                    collapsed: *work_log_collapsed,
                });
            }
            if !markdown.trim().is_empty() {
                segments.push(TurnSegment::Markdown {
                    id: "md-pre-interaction".to_owned(),
                    text: markdown.clone(),
                });
            }
        }
        collapse_active_thinking(thinking, segments, None);
        append_interaction_segment(segments, item_id.to_owned());
    }
}

pub(crate) fn finalize_turn_segments(
    thinking: &mut Option<ThinkingBlock>,
    work_log: &mut [WorkLogEntry],
    work_log_collapsed: &mut bool,
    segments: &mut Vec<TurnSegment>,
    unfinished_status: ToolStatus,
) {
    if let Some(tb) = thinking.as_mut() {
        let cleaned = sanitize_thinking_text(&tb.text).to_owned();
        if cleaned.is_empty() {
            *thinking = None;
        } else {
            tb.text = cleaned;
            tb.is_active = false;
        }
    }
    for entry in work_log.iter_mut() {
        if entry.status == ToolStatus::Running {
            entry.status = unfinished_status;
        }
    }
    if !work_log.is_empty() {
        *work_log_collapsed = true;
    }
    segments.retain_mut(|seg| match seg {
        TurnSegment::Thinking(tb) => {
            let cleaned = sanitize_thinking_text(&tb.text).to_owned();
            if cleaned.is_empty() {
                false
            } else {
                tb.text = cleaned;
                tb.is_active = false;
                true
            }
        }
        TurnSegment::ToolGroup { collapsed, .. } => {
            *collapsed = true;
            true
        }
        TurnSegment::Markdown { text, .. } => !text.is_empty(),
        TurnSegment::Interaction { item_id } => !item_id.is_empty(),
    });
}

const THINKING_HEARTBEAT_PREFIXES: &[&str] = &[
    "正在思考...",
    "正在思考…",
    "思考中...",
    "思考中…",
    "Thinking...",
    "Thinking…",
];

/// Strips transient status-heartbeat prefixes emitted by ACP adapters (such as ZCode's
/// `"正在思考..."`) from reasoning text while preserving genuine reasoning content verbatim.
#[must_use]
pub fn sanitize_thinking_text(raw: &str) -> &str {
    let mut cur = raw.trim_start();
    loop {
        let mut stripped = false;
        for prefix in THINKING_HEARTBEAT_PREFIXES {
            if let Some(rest) = cur.strip_prefix(prefix) {
                cur = rest.trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    cur
}

pub(crate) fn is_partial_thinking_heartbeat(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && THINKING_HEARTBEAT_PREFIXES
            .iter()
            .any(|prefix| prefix.starts_with(trimmed))
}

pub(crate) fn local_hhmm_now() -> String {
    Local::now().format("%H:%M").to_string()
}

