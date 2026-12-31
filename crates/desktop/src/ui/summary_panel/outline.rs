//! Latest-reply Markdown Table of Contents (Outline) card positioned directly beneath the
//! floating Summary Card, with exact heading-level click-to-jump and scrollspy highlighting.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{SummaryPanelMode, SummarySectionVisibility, TimelineItem, TurnSegment};
use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownOutlineNode, split_markdown_outline};
use crate::state::app_state::markdown_visible_text;
use crate::state::{AppState, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::open_context_menu;
use crate::ui::controls::{inline_label, style_workspace_floating_panel};
use crate::ui::messages_timeline::process_fold::{
    SegmentDisplayItem, plan_turn_segment_display,
};

use super::{SUMMARY_CARD_WIDTH_PX, build_summary_context_menu};

/// Maximum ATX heading level included in the floating reply outline (`#`..`####`).
const MAX_OUTLINE_HEADING_LEVEL: u8 = 4;
/// Minimum number of headings required before surfacing the Outline Card (a single heading
/// has no sibling section to jump between).
const MIN_OUTLINE_HEADINGS: usize = 2;

/// Shared per-window registry storing scroll-invariant content-space Y coordinates (`bounds.top - offset.y`)
/// measured during GPUI prepaint for each heading of the latest assistant reply.
#[derive(Default)]
pub struct HeadingBoundsStore {
    pub owner_turn_id: Option<String>,
    pub tops: HashMap<String, f32>,
}

impl HeadingBoundsStore {
    pub fn sync_owner(&mut self, turn_id: Option<&str>) {
        if self.owner_turn_id.as_deref() != turn_id {
            self.owner_turn_id = turn_id.map(str::to_owned);
            self.tops.clear();
        }
    }
}

pub type HeadingBoundsMap = Rc<RefCell<HeadingBoundsStore>>;

/// A single extracted Markdown heading entry inside the latest assistant reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineHeading {
    /// Stable anchor key matching the rendered heading wrapper in `messages_timeline::turns`.
    pub anchor_key: String,
    /// Original ATX heading level (`1..=4`).
    pub level: u8,
    /// Normalized display indent depth (`0..=3`) relative to the top-most heading level in this reply.
    pub depth: u8,
    /// Plain-text display label with Markdown formatting markers stripped.
    pub title: String,
    /// 0-based visible child index of the owning `AssistantTurn` in `messages-timeline-scroll`.
    pub visible_scroll_idx: usize,
}

/// Extracted Markdown heading outline for the latest assistant reply in the active thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyOutline {
    pub turn_id: String,
    pub headings: Vec<OutlineHeading>,
}

/// Builds the canonical anchor key shared by `outline.rs` and `messages_timeline::turns`.
#[must_use]
pub(crate) fn outline_heading_anchor_key(
    turn_id: &str,
    seg_id: Option<&str>,
    chunk_idx: usize,
) -> String {
    match seg_id {
        Some(sid) => format!("{turn_id}:{sid}:{chunk_idx}"),
        None => format!("{turn_id}:flat:{chunk_idx}"),
    }
}

fn clean_heading_title(heading_md: &str) -> String {
    let visible = markdown_visible_text(heading_md);
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collect_markdown_headings(
    turn_id: &str,
    seg_id: Option<&str>,
    markdown: &str,
    visible_scroll_idx: usize,
    out: &mut Vec<OutlineHeading>,
) {
    let mut chunk_idx = 0usize;
    for node in split_markdown_outline(markdown) {
        match node {
            MarkdownOutlineNode::Heading {
                level,
                markdown: heading_md,
            } => {
                let idx = chunk_idx;
                chunk_idx += 1;
                if (1..=MAX_OUTLINE_HEADING_LEVEL).contains(&level) {
                    let title = clean_heading_title(&heading_md);
                    if !title.is_empty() {
                        out.push(OutlineHeading {
                            anchor_key: outline_heading_anchor_key(turn_id, seg_id, idx),
                            level,
                            depth: 0,
                            title,
                            visible_scroll_idx,
                        });
                    }
                }
            }
            MarkdownOutlineNode::HorizontalRule => {}
            MarkdownOutlineNode::SectionBody { segments, .. } => {
                chunk_idx += segments.len();
            }
        }
    }
}

/// Extracts the Markdown heading outline (`H1`–`H4`) from the latest assistant reply only.
///
/// Mirrors `messages_timeline::turns` and `process_fold::plan_turn_segment_display` 1:1 so
/// folded reasoning/tool/intermediate segments are excluded and `chunk_idx` matches rendered
/// heading elements exactly.
#[cfg(test)]
#[must_use]
pub(crate) fn extract_latest_reply_outline(
    visible_items: &[TimelineItem],
    anchored_interactions: &HashMap<String, TimelineItem>,
    expanded_folds: &HashSet<String>,
    locale: Locale,
) -> Option<ReplyOutline> {
    let refs: Vec<&TimelineItem> = visible_items.iter().collect();
    let anchored_ids: HashSet<&str> = anchored_interactions.keys().map(String::as_str).collect();
    extract_latest_reply_outline_from_refs(&refs, &anchored_ids, expanded_folds, locale)
}

/// Zero-clone variant of [`extract_latest_reply_outline`] operating directly on borrowed timeline
/// item references so long histories never clone off-screen turns just to compute the tail outline.
#[must_use]
pub(crate) fn extract_latest_reply_outline_from_refs(
    visible_items: &[&TimelineItem],
    anchored_interaction_ids: &HashSet<&str>,
    expanded_folds: &HashSet<String>,
    locale: Locale,
) -> Option<ReplyOutline> {
    for (visible_scroll_idx, item) in visible_items.iter().copied().enumerate().rev() {
        match item {
            TimelineItem::UserMessage { .. } => break,
            TimelineItem::AssistantTurn {
                id,
                work_log,
                markdown,
                segments,
                is_streaming,
                ..
            } => {
                let mut headings = Vec::new();
                let mut has_result_markdown = false;

                if !segments.is_empty() {
                    let work_log_ids: HashSet<&str> =
                        work_log.iter().map(|e| e.id.as_str()).collect();
                    let visible_segments: Vec<(usize, &TurnSegment)> = segments
                        .iter()
                        .enumerate()
                        .filter(|(_, seg)| match seg {
                            TurnSegment::Thinking(tb) => {
                                !crate::state::sanitize_thinking_text(&tb.text).is_empty()
                            }
                            TurnSegment::ToolGroup { entry_ids, .. } => entry_ids
                                .iter()
                                .any(|eid| work_log_ids.contains(eid.as_str())),
                            TurnSegment::Markdown { text, .. } => !text.trim().is_empty(),
                            TurnSegment::Interaction { item_id } => {
                                anchored_interaction_ids.contains(item_id.as_str())
                            }
                        })
                        .collect();

                    let display_plan = plan_turn_segment_display(
                        id,
                        &visible_segments,
                        work_log,
                        *is_streaming,
                        expanded_folds,
                        locale,
                    );
                    for block in display_plan {
                        if let SegmentDisplayItem::Single(vi) = block
                            && let Some((_, TurnSegment::Markdown { id: seg_id, text })) =
                                visible_segments.get(vi)
                            && !text.trim().is_empty()
                        {
                            has_result_markdown = true;
                            collect_markdown_headings(
                                id,
                                Some(seg_id.as_str()),
                                text,
                                visible_scroll_idx,
                                &mut headings,
                            );
                        }
                    }
                } else if !markdown.trim().is_empty() {
                    has_result_markdown = true;
                    collect_markdown_headings(id, None, markdown, visible_scroll_idx, &mut headings);
                }

                if has_result_markdown || *is_streaming {
                    if headings.len() < MIN_OUTLINE_HEADINGS {
                        return None;
                    }
                    let min_level = headings.iter().map(|h| h.level).min().unwrap_or(1);
                    for h in &mut headings {
                        h.depth = h.level.saturating_sub(min_level).min(3);
                    }
                    return Some(ReplyOutline {
                        turn_id: id.clone(),
                        headings,
                    });
                }
            }
            _ => {}
        }
    }
    None
}

/// Computes `(summary_body_max_h, outline_body_max_h)` so the Summary Card and Outline Card
/// share the right-side column cleanly without clipping or overlapping the composer.
#[must_use]
pub(crate) fn compute_outline_height_budgets(
    viewport_h: f32,
    outline_visible: bool,
    outline_collapsed: bool,
    heading_count: usize,
) -> (f32, f32) {
    let base_body_max = (viewport_h - 140.0).max(200.0);
    if !outline_visible {
        return (base_body_max, 0.0);
    }
    // Account for Outline Card header (~34px) + vertical gap between cards (8px).
    let avail_bodies = (base_body_max - 42.0).max(160.0);
    if outline_collapsed {
        return (avail_bodies, 0.0);
    }
    let outline_cap = (avail_bodies * 0.45).clamp(100.0, 320.0);
    let desired_outline = (heading_count as f32) * 26.0 + 8.0;
    let reserved_outline = desired_outline.min(outline_cap);
    let summary_max = (avail_bodies - reserved_outline).max(120.0);
    (summary_max, outline_cap)
}

/// Pure scrollspy selector: returns the index of the heading currently aligned at or above
/// the top reading probe line (or the last heading when pinned at the bottom of a scrollable reply).
#[must_use]
pub(crate) fn compute_active_outline_index_from_tops(
    visual_tops: &[f32],
    probe_rel_y: f32,
    at_bottom: bool,
) -> Option<usize> {
    if visual_tops.is_empty() {
        return None;
    }
    if at_bottom {
        return Some(visual_tops.len() - 1);
    }
    let mut active = 0usize;
    for (idx, &top_rel) in visual_tops.iter().enumerate() {
        if top_rel <= probe_rel_y {
            active = idx;
        } else {
            break;
        }
    }
    Some(active)
}

/// Computes the currently active outline heading index from measured prepaint bounds and live scroll.
#[must_use]
pub(crate) fn compute_active_outline_index(
    outline: &ReplyOutline,
    bounds: &HeadingBoundsMap,
    scroll_handle: &ScrollHandle,
    top_inset_px: f32,
) -> Option<usize> {
    if outline.headings.is_empty() {
        return None;
    }
    let viewport = scroll_handle.bounds();
    if f32::from(viewport.size.height) <= 1.0 {
        return Some(0);
    }
    let guard = bounds.borrow();
    if guard.owner_turn_id.as_deref() != Some(outline.turn_id.as_str()) {
        return Some(0);
    }
    let max_y = f32::from(scroll_handle.max_offset().y);
    let offset_y = f32::from(scroll_handle.offset().y);
    let viewport_top = f32::from(viewport.top());
    let probe_rel_y = top_inset_px + 56.0;
    let at_bottom = max_y > 1.0 && (max_y + offset_y) <= 2.0;

    let mut tops = Vec::with_capacity(outline.headings.len());
    for h in &outline.headings {
        let content_top = guard.tops.get(&h.anchor_key)?;
        tops.push(*content_top + offset_y - viewport_top);
    }
    compute_active_outline_index_from_tops(&tops, probe_rel_y, at_bottom)
}

fn jump_to_outline_heading(
    app_state: &Entity<AppState>,
    scroll: &ScrollHandle,
    bounds: &HeadingBoundsMap,
    heading: &OutlineHeading,
    heading_idx: usize,
    top_inset_px: f32,
    cx: &mut App,
) {
    let reading_inset = top_inset_px + 8.0;
    let measured_top = bounds.borrow().tops.get(&heading.anchor_key).copied();
    let viewport = scroll.bounds();
    let (smooth_y, next_scrolled_up) =
        if let Some(content_top) = measured_top
            && f32::from(viewport.size.height) > 1.0
        {
            let max_y = f32::from(scroll.max_offset().y);
            let target_y = crate::ui::messages_timeline::compute_anchor_target_offset_y(
                f32::from(viewport.top()),
                content_top,
                reading_inset,
                max_y,
            );
            let next_up = max_y > 40.0 && (max_y + target_y) > 48.0;
            (Some(target_y), next_up)
        } else {
            match crate::ui::messages_timeline::compute_timeline_anchor_target(
                scroll,
                heading.visible_scroll_idx,
                reading_inset,
            ) {
                Some((y, up)) => (Some(y), up),
                None => (
                    None,
                    crate::ui::messages_timeline::scroll_timeline_to_anchor(
                        scroll,
                        heading.visible_scroll_idx,
                        reading_inset,
                    ),
                ),
            }
        };

    let anchor_key = heading.anchor_key.clone();
    app_state.update(cx, |s, cx| {
        s.store.focused_outline_anchor_key = Some(anchor_key);
        s.store.active_outline_heading_idx = Some(heading_idx);
        s.store.focused_timeline_item_id = None;
        s.store.pending_scroll_to_bottom = false;
        s.store.pending_smooth_scroll_to_bottom = false;
        s.store.pending_smooth_scroll_target_y = smooth_y;
        s.store.timeline_scrolled_up = next_scrolled_up;
        s.store.summary_expand.narrow_overlay_expanded = false;
        cx.notify();
    });
    cx.refresh_windows();
}

/// Renders the standalone floating Outline Card directly beneath `thread-summary-card`.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_reply_outline_card(
    app_state: &Entity<AppState>,
    outline: &ReplyOutline,
    heading_bounds: &HeadingBoundsMap,
    scroll: &ScrollHandle,
    configured_mode: SummaryPanelMode,
    sections: SummarySectionVisibility,
    top_inset_px: f32,
    outline_body_max_h: f32,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let collapsed = store.summary_expand.outline_collapsed;
    let focused_anchor = store.focused_outline_anchor_key.as_deref();
    let active_idx = focused_anchor
        .and_then(|key| outline.headings.iter().position(|h| h.anchor_key == key))
        .or_else(|| compute_active_outline_index(outline, heading_bounds, scroll, top_inset_px))
        .or(store.active_outline_heading_idx)
        .unwrap_or(0)
        .min(outline.headings.len().saturating_sub(1));

    let st_toggle = app_state.clone();
    let st_ctx = app_state.clone();
    let toggle_tip = if collapsed {
        tr(locale, "Expand outline", "展开目录")
    } else {
        tr(locale, "Collapse outline", "收起目录")
    };

    let header = h_flex()
        .id("outline-collapse-toggle")
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .items_center()
        .justify_between()
        .gap_2()
        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.6)))
        .tooltip(move |window, cx| Tooltip::new(toggle_tip).build(window, cx))
        .on_click(move |_, _, cx| {
            st_toggle.update(cx, |s, cx| {
                s.store
                    .summary_expand
                    .toggle_section_collapsed(SummarySectionKind::Outline);
                cx.notify();
            });
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(LucideIcon::List)
                        .size(palette.icon(12.5))
                        .text_color(palette.text_muted),
                )
                .child(
                    inline_label(tr(locale, "Outline", "目录"), palette.fonts.xs, palette)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_muted),
                )
                .child(
                    inline_label(outline.headings.len().to_string(), palette.fonts.micro, palette)
                        .text_color(palette.text_muted.opacity(0.8)),
                ),
        )
        .child(
            Icon::new(if collapsed {
                LucideIcon::ChevronRight
            } else {
                LucideIcon::ChevronDown
            })
            .size(palette.icon(12.0))
            .text_color(palette.text_muted),
        )
        .test_support();

    let mut card = style_workspace_floating_panel(
        v_flex()
            .id("thread-outline-card")
            .w(px(SUMMARY_CARD_WIDTH_PX))
            .min_w_0()
            .min_h_0()
            .overflow_hidden(),
        palette,
    )
    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
        let menu = build_summary_context_menu(&st_ctx, configured_mode, sections, locale);
        open_context_menu(&st_ctx, ev.position, menu, window, cx);
        cx.stop_propagation();
    })
    .child(header);

    if !collapsed {
        let mut list = v_flex()
            .id("thread-outline-scroll")
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_h(px(outline_body_max_h))
            .overflow_y_scrollbar()
            .px_2()
            .pb_2()
            .gap_0p5();

        for (idx, heading) in outline.headings.iter().enumerate() {
            let is_active = idx == active_idx;
            let st_jump = app_state.clone();
            let scroll_jump = scroll.clone();
            let bounds_jump = heading_bounds.clone();
            let heading_owned = heading.clone();
            let tip_title = heading.title.clone();
            let left_pad = 8.0 + f32::from(heading.depth) * 12.0;

            list = list.child(
                h_flex()
                    .id(ElementId::Name(format!("outline-item-{idx}").into()))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .pl(px(left_pad))
                    .pr_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .when(is_active, |row| row.bg(palette.bg_row_active))
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .tooltip(move |window, cx| Tooltip::new(tip_title.clone()).build(window, cx))
                    .on_click(move |_, _, cx| {
                        jump_to_outline_heading(
                            &st_jump,
                            &scroll_jump,
                            &bounds_jump,
                            &heading_owned,
                            idx,
                            top_inset_px,
                            cx,
                        );
                    })
                    .child(
                        inline_label(heading.title.clone(), palette.fonts.xs, palette)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(if is_active {
                                gpui_kit::FontWeight::MEDIUM
                            } else {
                                gpui_kit::FontWeight::NORMAL
                            })
                            .text_color(if is_active {
                                palette.text_primary
                            } else if heading.depth == 0 {
                                palette.text_secondary
                            } else {
                                palette.text_muted
                            }),
                    )
                    .test_support(),
            );
        }

        card = card.child(
            div()
                .id("thread-outline-body")
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(list)
                .test_support(),
        );
    }

    card.test_support().into_any_element()
}

#[cfg(test)]
#[path = "outline_tests.rs"]
mod tests;
