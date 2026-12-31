//! Viewport-windowed virtualization for `messages-timeline-scroll`.
//!
//! Keeps `ScrollHandle` 1:1 child indices, scrollbar metrics, dot-rail anchors, smooth-scroll
//! trajectories, `SummaryPanel` heading bounds, and `Ctrl+F` search reveals intact while avoiding
//! cloning, parsing, laying out, and painting off-screen turns on long conversations.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use gpui_kit::{ScrollHandle, Window, point, px};

use crate::domain::{TimelineItem, TurnSegment};
use crate::i18n::{Locale, tr};

use super::{TimelineDot, cards, collect_anchored_interaction_ids, is_timeline_visible_item, message_time, timeline_dot_preview};
use crate::ui::summary_panel::{ReplyOutline, extract_latest_reply_outline_from_refs};

/// Conversations with at most this many visible timeline items mount every item directly so short
/// and medium threads incur zero virtualization indirection.
pub(super) const VIRTUALIZE_MIN_ITEMS: usize = 20;

/// Extra vertical buffer (in logical pixels) mounted above and below the visible scroll viewport.
const OVERSCAN_PX: f32 = 900.0;

/// Margin outside the viewport that triggers an immediate `window.refresh()` during scrolling so
/// approaching off-screen placeholders materialize before entering the visible frame.
const REFILL_MARGIN_PX: f32 = 420.0;

/// Number of trailing items mounted on the first unmeasured frame of a long conversation.
const INITIAL_TAIL_WINDOW: usize = 12;

/// Keyed per-window virtualization state for `messages-timeline-scroll`.
#[derive(Default)]
pub(super) struct TimelineVirtualState {
    thread_id: Option<String>,
    last_width_px: f32,
    measured_heights: HashMap<String, f32>,
    prev_mounted: HashSet<usize>,
    prev_item_ids: Vec<String>,
    scroll_anchor: Option<(usize, String, f32)>,
    last_recorded_offset_y: f32,
    first_unmeasured_materialized: Option<usize>,
}

/// Zero-clone metadata scan over `store.active_timeline()` used to compute dots, outline, date
/// dividers, and virtualization pins before cloning only the mounted subset.
pub(super) struct TimelineMetadataScan {
    pub visible_raw_indices: Vec<usize>,
    pub item_ids: Vec<String>,
    pub estimated_heights: Vec<f32>,
    pub dots: Vec<TimelineDot>,
    pub reply_outline: Option<ReplyOutline>,
    pub pinned_single: Vec<usize>,
    pub pinned_neighborhoods: Vec<usize>,
    pub date_dividers: HashMap<usize, (String, String)>,
    pub final_completed_assistant_id: Option<String>,
    pub report_cta_turn_id: Option<String>,
}

/// Scans `all_items` by reference without cloning any `TimelineItem`.
pub(super) fn scan_visible_timeline_metadata(
    all_items: &[TimelineItem],
    expanded_process_folds: &HashSet<String>,
    focused_id: Option<&str>,
    active_search_scroll_idx: Option<usize>,
    has_deep_research_report: bool,
    locale: Locale,
) -> TimelineMetadataScan {
    let anchored_ids = collect_anchored_interaction_ids(all_items);
    let anchored_visible_ids: HashSet<&str> = all_items
        .iter()
        .filter(|item| {
            !cards::is_pending_dock_item(item)
                && matches!(
                    item,
                    TimelineItem::ApprovalCard { .. } | TimelineItem::AskUserCard { .. }
                )
                && anchored_ids.contains(item.id())
        })
        .map(TimelineItem::id)
        .collect();
    let mut visible_raw_indices = Vec::with_capacity(all_items.len());
    let mut visible_refs: Vec<&TimelineItem> = Vec::with_capacity(all_items.len());
    for (raw_idx, item) in all_items.iter().enumerate() {
        if is_timeline_visible_item(item)
            && !(matches!(
                item,
                TimelineItem::ApprovalCard { .. } | TimelineItem::AskUserCard { .. }
            ) && anchored_ids.contains(item.id()))
        {
            visible_raw_indices.push(raw_idx);
            visible_refs.push(item);
        }
    }

    let reply_outline = extract_latest_reply_outline_from_refs(
        &visible_refs,
        &anchored_visible_ids,
        expanded_process_folds,
        locale,
    );

    let mut item_ids = Vec::with_capacity(visible_refs.len());
    let mut estimated_heights = Vec::with_capacity(visible_refs.len());
    let mut pinned_single = Vec::new();
    let mut pinned_neighborhoods = Vec::new();
    let mut date_dividers = HashMap::new();
    let mut timestamps = message_time::MessageTimelineClock::default();
    let now = chrono::Local::now();
    let mut prompt_num = 0usize;
    let mut dots = Vec::new();
    let mut has_active_stream = false;
    let outline_turn_id = reply_outline.as_ref().map(|o| o.turn_id.as_str());

    for (idx, item) in visible_refs.iter().copied().enumerate() {
        item_ids.push(item.id().to_owned());
        estimated_heights.push(estimate_item_height(item));
        if focused_id == Some(item.id()) {
            pinned_neighborhoods.push(idx);
        }
        if outline_turn_id == Some(item.id()) {
            pinned_single.push(idx);
        }
        if let TimelineItem::AssistantTurn {
            is_streaming: true, ..
        } = item
        {
            has_active_stream = true;
            pinned_single.push(idx);
            if idx > 0 {
                pinned_single.push(idx - 1);
            }
        }
        if let TimelineItem::UserMessage { id, timestamp, .. } = item
            && let Some(when) = timestamps.observe(timestamp)
        {
            date_dividers.insert(
                idx,
                (id.clone(), message_time::divider_label(when, now, locale)),
            );
        }
        let dot_fields = match item {
            TimelineItem::UserMessage {
                id,
                text,
                timestamp,
                ..
            } => {
                prompt_num += 1;
                let heading = match locale {
                    Locale::EnUs => format!("Prompt #{prompt_num}"),
                    Locale::ZhCn => format!("提问 #{prompt_num}"),
                };
                Some((id, heading, Cow::Borrowed(text.as_str()), Some(timestamp)))
            }
            TimelineItem::SessionHandoff {
                id,
                from_backend,
                to_backend,
                timestamp,
                ..
            } => Some((
                id,
                tr(locale, "Session Handoff", "会话交接").to_owned(),
                Cow::Owned(format!(
                    "{} → {}",
                    from_backend.display_name(),
                    to_backend.display_name()
                )),
                Some(timestamp),
            )),
            TimelineItem::CheckpointMarker {
                id,
                turn_index,
                summary,
                ..
            } => Some((
                id,
                match locale {
                    Locale::EnUs => format!("Checkpoint #{turn_index}"),
                    Locale::ZhCn => format!("检查点 #{turn_index}"),
                },
                Cow::Borrowed(summary.as_str()),
                None,
            )),
            TimelineItem::ApprovalCard { id, tool_name, .. } => Some((
                id,
                tr(locale, "Approval", "审批").to_owned(),
                Cow::Borrowed(tool_name.as_str()),
                None,
            )),
            TimelineItem::AskUserCard { id, question, .. } => Some((
                id,
                tr(locale, "Question", "提问").to_owned(),
                Cow::Borrowed(question.as_str()),
                None,
            )),
            TimelineItem::ProposedPlanCard { id, title, .. } => Some((
                id,
                tr(locale, "Plan", "方案").to_owned(),
                Cow::Borrowed(title.as_str()),
                None,
            )),
            TimelineItem::ScheduleProposalCard { id, draft, .. } => Some((
                id,
                tr(locale, "Schedule", "定时计划").to_owned(),
                Cow::Borrowed(draft.title.as_str()),
                None,
            )),
            TimelineItem::ContextCompaction {
                id,
                before_messages,
                after_messages,
                timestamp,
                ..
            } => Some((
                id,
                tr(locale, "Context Compaction", "上下文压缩").to_owned(),
                Cow::Owned(format!("{before_messages} → {after_messages}")),
                Some(timestamp),
            )),
            TimelineItem::ErrorBanner {
                id,
                title,
                dismissed: false,
                ..
            } => Some((
                id,
                tr(locale, "Error", "错误").to_owned(),
                Cow::Borrowed(title.as_str()),
                None,
            )),
            TimelineItem::AssistantTurn { .. } | TimelineItem::ErrorBanner { .. } => None,
        };
        if let Some((id, heading, detail, timestamp)) = dot_fields {
            dots.push(TimelineDot {
                scroll_idx: idx,
                item_id: id.clone(),
                heading,
                preview: timeline_dot_preview(&detail),
                time: timestamp.and_then(|value| message_time::marker_label(value)),
            });
        }
    }

    if let Some(search_idx) = active_search_scroll_idx {
        pinned_neighborhoods.push(search_idx);
    }

    let final_completed_assistant_id = (!has_active_stream)
        .then(|| {
            visible_refs.iter().copied().rev().find_map(|item| match item {
                TimelineItem::AssistantTurn {
                    id,
                    is_streaming: false,
                    ..
                } => Some(id.clone()),
                _ => None,
            })
        })
        .flatten();
    let report_cta_turn_id = has_deep_research_report
        .then(|| final_completed_assistant_id.clone())
        .flatten();

    TimelineMetadataScan {
        visible_raw_indices,
        item_ids,
        estimated_heights,
        dots,
        reply_outline,
        pinned_single,
        pinned_neighborhoods,
        date_dividers,
        final_completed_assistant_id,
        report_cta_turn_id,
    }
}

/// Clones only the mounted visible items and the resolved interaction cards they directly anchor.
pub(super) fn clone_mounted_timeline_slice(
    all_items: &[TimelineItem],
    visible_raw_indices: &[usize],
    mounted_indices: &HashSet<usize>,
) -> (HashMap<usize, TimelineItem>, HashMap<String, TimelineItem>) {
    let mut mounted_items = HashMap::with_capacity(mounted_indices.len());
    let mut needed_interaction_ids: HashSet<&str> = HashSet::new();
    for &vis_idx in mounted_indices {
        if let Some(&raw_idx) = visible_raw_indices.get(vis_idx)
            && let Some(item) = all_items.get(raw_idx)
        {
            if let TimelineItem::AssistantTurn { segments, .. } = item {
                for seg in segments {
                    if let TurnSegment::Interaction { item_id } = seg {
                        needed_interaction_ids.insert(item_id.as_str());
                    }
                }
            }
            mounted_items.insert(vis_idx, item.clone());
        }
    }
    let anchored_interactions: HashMap<String, TimelineItem> = if needed_interaction_ids.is_empty()
    {
        HashMap::new()
    } else {
        all_items
            .iter()
            .filter(|item| {
                !cards::is_pending_dock_item(item)
                    && matches!(
                        item,
                        TimelineItem::ApprovalCard { .. } | TimelineItem::AskUserCard { .. }
                    )
                    && needed_interaction_ids.contains(item.id())
            })
            .map(|item| (item.id().to_owned(), item.clone()))
            .collect()
    };
    (mounted_items, anchored_interactions)
}

/// Inputs describing the current visible timeline slice and pinned indices that must remain
/// mounted regardless of viewport bounds.
pub(super) struct VirtualWindowInput<'a> {
    pub thread_id: Option<&'a str>,
    pub item_ids: &'a [String],
    pub estimated_heights: &'a [f32],
    pub pinned_single: &'a [usize],
    pub pinned_neighborhoods: &'a [usize],
    pub scrolling_to_bottom: bool,
    pub timeline_scrolled_up: bool,
    pub smooth_scroll_active: bool,
}

/// Conservative height estimate (in px) for a never-measured timeline item so the scrollbar range
/// and initial jump targets stay proportionate before the user scrolls past that item.
#[must_use]
pub(super) fn estimate_item_height(item: &TimelineItem) -> f32 {
    match item {
        TimelineItem::UserMessage { text, chips, .. } => {
            let lines = text.lines().count().max(1);
            let wrapped = (text.len() / 56).max(lines);
            let chip_h = if chips.is_empty() { 0.0 } else { 54.0 };
            (48.0 + (wrapped as f32) * 21.0 + chip_h).clamp(58.0, 520.0)
        }
        TimelineItem::AssistantTurn {
            markdown,
            segments,
            work_log,
            is_streaming,
            ..
        } => {
            let visible_md_len = if !segments.is_empty()
                && !*is_streaming
                && segments.len() >= 3
                && matches!(segments.last(), Some(TurnSegment::Markdown { .. }))
            {
                match segments.last() {
                    Some(TurnSegment::Markdown { text, .. }) => text.len(),
                    _ => markdown.len(),
                }
            } else {
                markdown.len()
            };
            let fold_header = if !segments.is_empty() || !work_log.is_empty() {
                36.0
            } else {
                0.0
            };
            let lines = (visible_md_len / 68).max(1);
            (56.0 + fold_header + (lines as f32) * 22.0).clamp(72.0, 1800.0)
        }
        TimelineItem::ContextCompaction { .. } | TimelineItem::CheckpointMarker { .. } => 44.0,
        TimelineItem::SessionHandoff { .. }
        | TimelineItem::ErrorBanner { .. }
        | TimelineItem::ApprovalCard { .. }
        | TimelineItem::AskUserCard { .. }
        | TimelineItem::ProposedPlanCard { .. }
        | TimelineItem::ScheduleProposalCard { .. } => 96.0,
    }
}

impl TimelineVirtualState {
    /// Returns the best known height for `item_id` (measured real height when previously mounted,
    /// falling back to `estimated`).
    #[must_use]
    pub(super) fn placeholder_height(&self, item_id: &str, estimated: f32) -> f32 {
        self.measured_heights
            .get(item_id)
            .copied()
            .unwrap_or(estimated)
            .max(24.0)
    }

    /// Harvests real laid-out heights from the previous frame, applies zero-jump scroll anchor
    /// compensation when an unmeasured placeholder above the viewport just materialized, and
    /// returns the exact set of visible indices to mount as full GPUI elements on this frame.
    pub(super) fn sync_and_plan(
        &mut self,
        input: &VirtualWindowInput<'_>,
        scroll_handle: &ScrollHandle,
        window: &Window,
    ) -> HashSet<usize> {
        let count = input.item_ids.len();
        let viewport_w = f32::from(window.viewport_size().width);
        let thread_switched = self.thread_id.as_deref() != input.thread_id;
        let width_changed =
            self.last_width_px > 1.0 && (viewport_w - self.last_width_px).abs() > 4.0;

        if thread_switched {
            self.thread_id = input.thread_id.map(str::to_owned);
            self.measured_heights.clear();
            self.prev_mounted.clear();
            self.prev_item_ids.clear();
            self.scroll_anchor = None;
            self.first_unmeasured_materialized = None;
            self.last_recorded_offset_y = 0.0;
        } else if width_changed {
            self.measured_heights.clear();
            self.scroll_anchor = None;
            self.first_unmeasured_materialized = None;
        }
        self.last_width_px = viewport_w;

        // Harvest exact heights for items that were genuinely mounted on the previous frame.
        if !thread_switched && !width_changed {
            for &idx in &self.prev_mounted {
                if let Some(prev_id) = self.prev_item_ids.get(idx)
                    && let Some(b) = scroll_handle.bounds_for_item(idx)
                {
                    let h = f32::from(b.size.height);
                    if h > 1.0 {
                        self.measured_heights.insert(prev_id.clone(), h);
                    }
                }
            }
        }

        let viewport = scroll_handle.bounds();
        let vp_top = f32::from(viewport.top());
        let vp_bottom = f32::from(viewport.bottom());
        let vp_h = f32::from(viewport.size.height);
        let mut cur_off_y = f32::from(scroll_handle.offset().y);
        let max_y = f32::from(scroll_handle.max_offset().y).max(0.0);

        // Compensate scroll offset if an unmeasured item above the reader's anchor just expanded
        // or shrank upon materializing, keeping the visible top turn pixel-locked.
        if !thread_switched
            && !width_changed
            && !input.scrolling_to_bottom
            && !input.smooth_scroll_active
            && input.timeline_scrolled_up
            && vp_h > 1.0
            && max_y > 1.0
            && let Some(unmeasured_idx) = self.first_unmeasured_materialized
            && let Some((anchor_idx, ref anchor_id, prev_vis_top)) = self.scroll_anchor
            && unmeasured_idx < anchor_idx
            && input.item_ids.get(anchor_idx).map(String::as_str) == Some(anchor_id.as_str())
            && let Some(b) = scroll_handle.bounds_for_item(anchor_idx)
        {
            let user_delta = cur_off_y - self.last_recorded_offset_y;
            let expected_vis_top = prev_vis_top + user_delta;
            let actual_vis_top = f32::from(b.top()) + cur_off_y - vp_top;
            let drift = actual_vis_top - expected_vis_top;
            if drift.abs() > 1.5 && drift.abs() < 4000.0 {
                let compensated = (cur_off_y - drift).clamp(-max_y, 0.0);
                scroll_handle.set_offset(point(px(0.0), px(compensated)));
                cur_off_y = compensated;
            }
        }

        let mut mounted = HashSet::new();
        if count <= VIRTUALIZE_MIN_ITEMS {
            mounted.extend(0..count);
        } else {
            let can_use_bounds = !thread_switched
                && vp_h > 1.0
                && !self.prev_item_ids.is_empty()
                && scroll_handle.bounds_for_item(0).is_some();

            if can_use_bounds {
                let vis_top = vp_top - OVERSCAN_PX;
                let vis_bottom = vp_bottom + OVERSCAN_PX;
                for idx in 0..count {
                    if let Some(b) = scroll_handle.bounds_for_item(idx) {
                        let top = f32::from(b.top()) + cur_off_y;
                        let bot = f32::from(b.bottom()) + cur_off_y;
                        if bot >= vis_top && top <= vis_bottom {
                            mounted.insert(idx);
                        }
                    }
                }
            }

            if mounted.is_empty() {
                if input.timeline_scrolled_up && cur_off_y < -1.0 {
                    let target_scroll = -cur_off_y;
                    let mut acc = 0.0_f32;
                    let mut center = 0usize;
                    for idx in 0..count {
                        let h = self.placeholder_height(
                            &input.item_ids[idx],
                            input.estimated_heights.get(idx).copied().unwrap_or(96.0),
                        ) + 20.0;
                        if acc + h >= target_scroll {
                            center = idx;
                            break;
                        }
                        acc += h;
                        center = idx;
                    }
                    let lo = center.saturating_sub(4);
                    let hi = (center + INITIAL_TAIL_WINDOW).min(count);
                    mounted.extend(lo..hi);
                } else {
                    let lo = count.saturating_sub(INITIAL_TAIL_WINDOW);
                    mounted.extend(lo..count);
                }
            }

            if input.scrolling_to_bottom {
                let lo = count.saturating_sub(INITIAL_TAIL_WINDOW);
                mounted.extend(lo..count);
            } else if !input.timeline_scrolled_up && count > 0 {
                // Keep newly appended tail items mounted while auto-following bottom.
                let lo = count.saturating_sub(4);
                mounted.extend(lo..count);
            }

            for &idx in input.pinned_single {
                if idx < count {
                    mounted.insert(idx);
                }
            }
            for &idx in input.pinned_neighborhoods {
                if idx < count {
                    let lo = idx.saturating_sub(2);
                    let hi = (idx + 3).min(count);
                    mounted.extend(lo..hi);
                }
            }
        }

        self.first_unmeasured_materialized = mounted
            .iter()
            .copied()
            .filter(|idx| {
                !self.prev_mounted.contains(idx)
                    && input
                        .item_ids
                        .get(*idx)
                        .is_some_and(|id| !self.measured_heights.contains_key(id))
            })
            .min();

        self.scroll_anchor = if count > VIRTUALIZE_MIN_ITEMS && vp_h > 1.0 && !thread_switched {
            (0..count)
                .filter(|idx| mounted.contains(idx))
                .find_map(|idx| {
                    let b = scroll_handle.bounds_for_item(idx)?;
                    let top = f32::from(b.top()) + cur_off_y;
                    let bot = f32::from(b.bottom()) + cur_off_y;
                    (bot > vp_top && top < vp_bottom).then(|| {
                        (idx, input.item_ids[idx].clone(), top - vp_top)
                    })
                })
        } else {
            None
        };
        self.last_recorded_offset_y = cur_off_y;
        self.prev_mounted = mounted.clone();
        self.prev_item_ids.clear();
        self.prev_item_ids.extend(input.item_ids.iter().cloned());

        mounted
    }

    /// Returns `true` when scrolling has brought any unmounted placeholder within the refill
    /// margin around the viewport so `on_scroll` can trigger an immediate refresh.
    #[must_use]
    pub(super) fn needs_refill(&self, scroll_handle: &ScrollHandle) -> bool {
        let count = self.prev_item_ids.len();
        if count <= VIRTUALIZE_MIN_ITEMS {
            return false;
        }
        let viewport = scroll_handle.bounds();
        let vp_h = f32::from(viewport.size.height);
        if vp_h <= 1.0 {
            return false;
        }
        let off_y = f32::from(scroll_handle.offset().y);
        let top_bound = f32::from(viewport.top()) - REFILL_MARGIN_PX;
        let bot_bound = f32::from(viewport.bottom()) + REFILL_MARGIN_PX;
        for idx in 0..count {
            if self.prev_mounted.contains(&idx) {
                continue;
            }
            if let Some(b) = scroll_handle.bounds_for_item(idx) {
                let top = f32::from(b.top()) + off_y;
                let bot = f32::from(b.bottom()) + off_y;
                if bot >= top_bound && top <= bot_bound {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ThinkingBlock, WorkLogEntry};

    fn dummy_turn(id: &str, md_len: usize, think_len: usize) -> TimelineItem {
        TimelineItem::AssistantTurn {
            id: id.to_owned(),
            model_id: "glm-5.3-flash".to_owned(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: Some(ThinkingBlock {
                text: "t".repeat(think_len),
                duration_ms: 100,
                expanded: false,
                is_active: false,
            }),
            work_log: Vec::<WorkLogEntry>::new(),
            work_log_collapsed: true,
            markdown: "m".repeat(md_len),
            segments: vec![
                TurnSegment::Thinking(ThinkingBlock {
                    text: "t".repeat(think_len),
                    duration_ms: 100,
                    expanded: false,
                    is_active: false,
                }),
                TurnSegment::Markdown {
                    id: "md-1".to_owned(),
                    text: "intermediate".to_owned(),
                },
                TurnSegment::Markdown {
                    id: "md-2".to_owned(),
                    text: "a".repeat(md_len),
                },
            ],
            is_streaming: false,
            duration_ms: 100,
            tokens_in: 10,
            tokens_out: 10,
            cached_tokens: 0,
            cost_usd: 0.0,
        }
    }

    #[test]
    fn estimate_item_height_stays_bounded_for_large_folded_turns() {
        let huge = dummy_turn("turn-huge", 600, 600_000);
        let h = estimate_item_height(&huge);
        assert!(
            (72.0..=600.0).contains(&h),
            "folded turn height should reflect final reply, got {h}"
        );

        let user = TimelineItem::UserMessage {
            id: "u-1".to_owned(),
            text: "hello world".to_owned(),
            chips: Vec::new(),
            target_member_handles: Vec::new(),
            timestamp: "2026-12-31T07:00:00Z".to_owned(),
        };
        let uh = estimate_item_height(&user);
        assert!(
            (58.0..=120.0).contains(&uh),
            "short user bubble height got {uh}"
        );
    }
}
